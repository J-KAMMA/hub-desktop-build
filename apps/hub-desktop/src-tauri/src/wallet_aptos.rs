//! 端末ウォレットの Aptos（APT と Circle の USDC の送受信）。
//! 仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段3。鍵は BIP-39 の種から SLIP-0010（ed25519）で m/44'/637'/0'/0'/0'。
//! 住所は sha3-256(公開鍵 || 0x00)。取引は BCS で自前で組み、署名は "APTOS::RawTransaction" の接頭辞つき。
//! APT は 0x1::aptos_account::transfer（宛先の口座が無ければ作られる）、USDC は fungible asset として
//! 0x1::primary_fungible_store::transfer で送る。読み取りは公開のフルノード 2 系統で照合し、ガスは試算で決める。
//! 2 系統は同じ運営（Aptos Labs）の別ホスト。独立した無料の公開 API が他に見つからなかった。

use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha3::{Digest, Sha3_256};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, Net};
use crate::wallet_seed::{seed_bytes, slip10_ed25519, SeedStore};

const BASES: [&str; 2] = ["https://fullnode.mainnet.aptoslabs.com/v1", "https://api.mainnet.aptoslabs.com/v1"];
const CHAIN_ID: u8 = 1;
const APT_DECIMALS: u32 = 8;
const USDC_DECIMALS: u32 = 6;
/// Circle の USDC の fungible asset（circle.com の対応一覧の Aptos の住所）。小数 6 桁・記号 USDC と、2 つの API が答えたときだけ使う。
pub const USDC_METADATA: &str = "0xbae207659db88bea0cbead6da0ed00aac12edcdda169e591cd41c94180b46f3b";
const EXPIRY_SECS: u64 = 120;
const MIN_GAS: u64 = 2_000;
const MAX_GAS: u64 = 200_000;
/// 試算のときの上限。小さい残高でも試算が通るように低くしておく。
const SIM_GAS: u64 = 10_000;
/// 手数料の上限（octa）。これを超える見積もりは送らない（0.05 APT）。
const MAX_FEE: u128 = 5_000_000;

// ------------------------------------------------------------------ 鍵と住所

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secret = slip10_ed25519(seed, &[44, 637, 0, 0, 0])?;
    let bytes: [u8; 32] = secret.0.as_slice().try_into().map_err(|_| "wallet_derive_failed".to_owned())?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn address_of(public: &[u8; 32]) -> [u8; 32] {
    let mut input = public.to_vec();
    input.push(0x00);
    Sha3_256::digest(&input).into()
}

fn address_text(address: &[u8; 32]) -> String { format!("0x{}", hex(address)) }

/// Aptos の住所だけを受ける。0x と 64 桁の 16 進（長い形）に限る。0x と 40 桁（イーサリアムの形）や短い形は断る。
fn parse_address(text: &str) -> Result<[u8; 32], String> {
    let bad = || "wallet_address_invalid".to_owned();
    let digits = text.strip_prefix("0x").ok_or_else(bad)?;
    if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(bad()); }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() { *byte = u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).map_err(|_| bad())?; }
    Ok(out)
}

// ------------------------------------------------------------------ BCS の取引

fn uleb(mut value: usize, out: &mut Vec<u8>) {
    while value >= 0x80 { out.push((value as u8) | 0x80); value >>= 7; }
    out.push(value as u8);
}
fn bcs_string(text: &str, out: &mut Vec<u8>) { uleb(text.len(), out); out.extend(text.as_bytes()); }
fn bcs_bytes(bytes: &[u8], out: &mut Vec<u8>) { uleb(bytes.len(), out); out.extend(bytes); }

enum Payload {
    /// 0x1::aptos_account::transfer(to, amount)
    Apt { to: [u8; 32], amount: u64 },
    /// 0x1::primary_fungible_store::transfer<0x1::fungible_asset::Metadata>(metadata, to, amount)
    Fungible { metadata: [u8; 32], to: [u8; 32], amount: u64 },
}

struct RawTransaction { sender: [u8; 32], sequence: u64, payload: Payload, max_gas: u64, gas_price: u64, expiration: u64 }

fn address_one() -> [u8; 32] { let mut a = [0u8; 32]; a[31] = 1; a }

impl RawTransaction {
    fn bcs(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.sender);
        out.extend(self.sequence.to_le_bytes());
        out.push(2); // TransactionPayload::EntryFunction
        out.extend(address_one());
        match &self.payload {
            Payload::Apt { to, amount } => {
                bcs_string("aptos_account", &mut out);
                bcs_string("transfer", &mut out);
                uleb(0, &mut out);
                uleb(2, &mut out);
                bcs_bytes(to, &mut out);
                bcs_bytes(&amount.to_le_bytes(), &mut out);
            }
            Payload::Fungible { metadata, to, amount } => {
                bcs_string("primary_fungible_store", &mut out);
                bcs_string("transfer", &mut out);
                uleb(1, &mut out);
                out.push(7); // TypeTag::Struct
                out.extend(address_one());
                bcs_string("fungible_asset", &mut out);
                bcs_string("Metadata", &mut out);
                uleb(0, &mut out);
                uleb(3, &mut out);
                bcs_bytes(metadata, &mut out);
                bcs_bytes(to, &mut out);
                bcs_bytes(&amount.to_le_bytes(), &mut out);
            }
        }
        out.extend(self.max_gas.to_le_bytes());
        out.extend(self.gas_price.to_le_bytes());
        out.extend(self.expiration.to_le_bytes());
        out.push(CHAIN_ID);
        out
    }
    /// 署名する中身: sha3-256("APTOS::RawTransaction") と BCS。
    fn signing_message(&self) -> Vec<u8> {
        let mut out = Sha3_256::digest(b"APTOS::RawTransaction").to_vec();
        out.extend(self.bcs());
        out
    }
    /// ノードに送る JSON（署名はノードが BCS を作り直して検証する）。
    fn json(&self, public: &[u8; 32], signature: &[u8; 64]) -> Value {
        let (function, type_arguments, arguments) = match &self.payload {
            Payload::Apt { to, amount } => ("0x1::aptos_account::transfer", json!([]), json!([address_text(to), amount.to_string()])),
            Payload::Fungible { metadata, to, amount } => ("0x1::primary_fungible_store::transfer", json!(["0x1::fungible_asset::Metadata"]), json!([address_text(metadata), address_text(to), amount.to_string()])),
        };
        json!({
            "sender": address_text(&self.sender), "sequence_number": self.sequence.to_string(), "max_gas_amount": self.max_gas.to_string(),
            "gas_unit_price": self.gas_price.to_string(), "expiration_timestamp_secs": self.expiration.to_string(),
            "payload": {"type": "entry_function_payload", "function": function, "type_arguments": type_arguments, "arguments": arguments},
            "signature": {"type": "ed25519_signature", "public_key": format!("0x{}", hex(public)), "signature": format!("0x{}", hex(signature))},
        })
    }
    /// 取引のハッシュ: sha3-256(sha3-256("APTOS::Transaction") || 0x00 || 署名つき取引の BCS)。
    fn hash(&self, public: &[u8; 32], signature: &[u8; 64]) -> String {
        let mut signed = self.bcs();
        signed.push(0); // TransactionAuthenticator::Ed25519
        bcs_bytes(public, &mut signed);
        bcs_bytes(signature, &mut signed);
        let mut input = Sha3_256::digest(b"APTOS::Transaction").to_vec();
        input.push(0); // Transaction::UserTransaction
        input.extend(signed);
        format!("0x{}", hex(&Sha3_256::digest(&input)))
    }
}

// ------------------------------------------------------------------ 読み取り

fn u64_of(value: &Value) -> Result<u64, String> {
    value.as_str().and_then(|s| s.parse().ok()).or_else(|| value.as_u64()).ok_or_else(|| "rpc_bad_response".to_owned())
}

#[derive(Debug, PartialEq, Clone)]
struct AccountState { sequence: u64, auth_key: String }

async fn account_state<N: Net>(net: &N, base: &str, address: &str) -> Result<Option<AccountState>, String> {
    match net.get_json(&format!("{base}/accounts/{address}")).await {
        Err(e) if e.starts_with("rpc_status_404") => Ok(None),
        Err(e) => Err(e),
        Ok(v) => Ok(Some(AccountState { sequence: u64_of(&v["sequence_number"])?, auth_key: v["authentication_key"].as_str().ok_or("rpc_bad_response")?.to_lowercase() })),
    }
}

async fn read_account<N: Net>(net: &N, address: &str) -> Result<Option<AccountState>, String> {
    let [first, second] = BASES;
    let a = account_state(net, first, address).await;
    let b = account_state(net, second, address).await;
    agree(a, b)
}

async fn view<N: Net>(net: &N, base: &str, function: &str, type_arguments: Value, arguments: Value) -> Result<Value, String> {
    let reply = net.post_json(&format!("{base}/view"), &json!({"function": function, "type_arguments": type_arguments, "arguments": arguments})).await?;
    reply.as_array().and_then(|a| a.first()).cloned().ok_or_else(|| "rpc_bad_response".to_owned())
}

async fn balance_on<N: Net>(net: &N, base: &str, owner: &str, usdc: bool) -> Result<u64, String> {
    let value = if usdc {
        view(net, base, "0x1::primary_fungible_store::balance", json!(["0x1::fungible_asset::Metadata"]), json!([owner, USDC_METADATA])).await
    } else {
        view(net, base, "0x1::coin::balance", json!(["0x1::aptos_coin::AptosCoin"]), json!([owner])).await
    };
    match value {
        Ok(v) => u64_of(&v),
        // まだ口座が無い・ストアが無いときは 0。
        Err(e) if e.contains("rpc_status_400") || e.contains("rpc_status_404") => Ok(0),
        Err(e) => Err(e),
    }
}

async fn read_balance<N: Net>(net: &N, owner: &str, usdc: bool) -> Result<u64, String> {
    let [first, second] = BASES;
    let a = balance_on(net, first, owner, usdc).await;
    let b = balance_on(net, second, owner, usdc).await;
    agree(a, b)
}

async fn verify_usdc<N: Net>(net: &N) -> Result<(), String> {
    for base in BASES {
        let symbol = view(net, base, "0x1::fungible_asset::symbol", json!(["0x1::fungible_asset::Metadata"]), json!([USDC_METADATA])).await?;
        let decimals = view(net, base, "0x1::fungible_asset::decimals", json!(["0x1::fungible_asset::Metadata"]), json!([USDC_METADATA])).await?;
        if symbol != json!("USDC") || decimals.as_u64() != Some(u64::from(USDC_DECIMALS)) { return Err("wallet_aptos_token_unverified".into()); }
    }
    Ok(())
}

async fn gas_price<N: Net>(net: &N) -> Result<u64, String> {
    let mut best = 0;
    for base in BASES {
        let reply = net.get_json(&format!("{base}/estimate_gas_price")).await?;
        best = best.max(u64_of(&reply["gas_estimate"])?);
    }
    if best == 0 { return Err("rpc_bad_response".into()); }
    Ok(best)
}

async fn simulate<N: Net>(net: &N, base: &str, tx: &RawTransaction, public: &[u8; 32]) -> Result<u64, String> {
    let reply = net.post_json(&format!("{base}/transactions/simulate"), &tx.json(public, &[0u8; 64])).await?;
    let first = reply.as_array().and_then(|a| a.first()).ok_or("rpc_bad_response")?;
    if first["success"] != json!(true) { return Err("wallet_aptos_simulation_failed".into()); }
    u64_of(&first["gas_used"])
}

async fn submit<N: Net>(net: &N, body: &Value, expected: &str) -> Result<String, String> {
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted: Option<String> = None;
    for base in BASES {
        match net.post_json(&format!("{base}/transactions"), body).await {
            // 返ってきたハッシュが、手元で組んだものと同じときだけ受け付けられたと数える。
            Ok(v) if v["hash"] == json!(expected) => accepted = Some(expected.to_owned()),
            Ok(v) if v["hash"].is_string() => last = "wallet_aptos_hash_mismatch".to_owned(),
            Ok(_) => last = "rpc_bad_response".to_owned(),
            // 2 つ目は「もう知っている」と断られることがある。1 つ受け付けられていれば足りる。
            Err(e) => last = e,
        }
    }
    accepted.ok_or(last)
}

// ------------------------------------------------------------------ 公開の入口

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    with_key(store, |key| Ok(json!({ "address": address_text(&address_of(&key.verifying_key().to_bytes())) })))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let owner = with_key(store, |key| Ok(address_text(&address_of(&key.verifying_key().to_bytes()))))?;
    let apt = read_balance(net, &owner, false).await?;
    let usdc = read_balance(net, &owner, true).await?;
    Ok(json!({ "apt": apt.to_string(), "usdc": usdc.to_string() }))
}

/// 送金。`token` は `None`（APT）か `Some("USDC")`。`amount` は最小単位（APT は 1e-8、USDC は 1e-6）の整数。
/// 公開の窓口が、運営の違う2系統にならない（どちらも Aptos Labs）。段3の「独立した2系統」の決まりに合わないので、送金の命令は断る。
pub const INDEPENDENT_PROVIDERS: bool = false;

pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, token: Option<&str>, amount: &str, now_secs: u64) -> Result<Value, String> {
    let to = parse_address(to)?;
    let amount = amount.parse::<u64>().ok().filter(|v| *v > 0 && v.to_string() == amount).ok_or("wallet_params_invalid")?;
    let usdc = match token { None => false, Some("USDC") => true, _ => return Err("wallet_aptos_token_unknown".into()) };
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let public = key.verifying_key().to_bytes();
    let sender = address_of(&public);
    if sender == to { return Err("wallet_params_invalid".into()); }
    let started = std::time::Instant::now();
    let (sender_text, to_text) = (address_text(&sender), address_text(&to));
    let state = read_account(net, &sender_text).await?.ok_or("wallet_aptos_insufficient_funds")?;
    // 鍵を入れ替えた口座は、この鍵では署名できない。
    if state.auth_key != sender_text { return Err("wallet_aptos_key_rotated".into()); }
    let recipient_exists = read_account(net, &to_text).await?.is_some();
    let apt = read_balance(net, &sender_text, false).await?;
    if usdc {
        verify_usdc(net).await?;
        if amount > read_balance(net, &sender_text, true).await? { return Err("wallet_aptos_insufficient_funds".into()); }
    }
    let price = gas_price(net).await?;
    let payload = if usdc {
        let metadata = parse_address(USDC_METADATA)?;
        Payload::Fungible { metadata, to, amount }
    } else { Payload::Apt { to, amount } };
    let expiration = now_secs + EXPIRY_SECS;
    let mut tx = RawTransaction { sender, sequence: state.sequence, payload, max_gas: SIM_GAS, gas_price: price, expiration };
    let [first, second] = BASES;
    let used = simulate(net, first, &tx, &public).await?.max(simulate(net, second, &tx, &public).await?);
    // 試算が上限を超える（または桁あふれする）ときは、切り詰めずに断る。
    let doubled = used.checked_mul(2).filter(|g| *g <= MAX_GAS).ok_or("wallet_aptos_fee_too_high")?;
    tx.max_gas = doubled.max(MIN_GAS);
    let max_fee = u128::from(tx.max_gas) * u128::from(price);
    if max_fee > MAX_FEE { return Err("wallet_aptos_fee_too_high".into()); }
    let spend = if usdc { 0 } else { u128::from(amount) };
    if u128::from(apt) < spend + max_fee { return Err("wallet_aptos_insufficient_funds".into()); }

    let mut extra = Vec::new();
    if !recipient_exists && !usdc { extra.push("宛先は未使用の口座です。この送金で作られます".to_owned()); }
    if usdc && !recipient_exists { extra.push("宛先は未使用の口座です。USDC を受け取るための保管先が作られます".to_owned()); }
    let (symbol, shown) = if usdc { ("USDC", format_units(u128::from(amount), USDC_DECIMALS)) } else { ("APT", format_units(u128::from(amount), APT_DECIMALS)) };
    let (summary, detail) = dialog_text(
        &format!("{symbol}を送ります"), "Aptos", true, &to_text, &format!("{shown} {symbol}"),
        &format!("最大 {} APT（ふつうはもっと少なく済みます）", format_units(max_fee, APT_DECIMALS)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    // 確認のあいだに順番号が進んでいないか、もう一度読む。
    let again = read_account(net, &sender_text).await?.ok_or("wallet_aptos_insufficient_funds")?;
    tx.sequence = again.sequence;
    // 承認のあとの時計で期限を決める（窓を開いていた分だけ進める）。
    tx.expiration = now_secs.saturating_add(started.elapsed().as_secs()) + EXPIRY_SECS;
    let signature = key.sign(&tx.signing_message()).to_bytes();
    let expected = tx.hash(&public, &signature);
    let hash = submit(net, &tx.json(&public, &signature), &expected).await?;
    Ok(json!({ "txid": hash }))
}

/// 試験の窓口が返す「本物のハッシュ」。送られた JSON から、同じ取引を組み直して求める。
#[cfg(test)]
fn echo_hash(posted: &Value) -> String {
    let n = |v: &Value| v.as_str().unwrap().parse::<u64>().unwrap();
    let bytes = |v: &Value| { let t = v.as_str().unwrap().trim_start_matches("0x"); (0..t.len() / 2).map(|i| u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<u8>>() };
    let args = posted["payload"]["arguments"].as_array().unwrap();
    let payload = if posted["payload"]["function"] == "0x1::aptos_account::transfer" {
        Payload::Apt { to: parse_address(args[0].as_str().unwrap()).unwrap(), amount: n(&args[1]) }
    } else {
        Payload::Fungible { metadata: parse_address(args[0].as_str().unwrap()).unwrap(), to: parse_address(args[1].as_str().unwrap()).unwrap(), amount: n(&args[2]) }
    };
    let tx = RawTransaction { sender: parse_address(posted["sender"].as_str().unwrap()).unwrap(), sequence: n(&posted["sequence_number"]), payload, max_gas: n(&posted["max_gas_amount"]), gas_price: n(&posted["gas_unit_price"]), expiration: n(&posted["expiration_timestamp_secs"]) };
    let public: [u8; 32] = bytes(&posted["signature"]["public_key"]).try_into().unwrap();
    let signature: [u8; 64] = bytes(&posted["signature"]["signature"]).try_into().unwrap();
    tx.hash(&public, &signature)
}

#[cfg(test)]
mod wallet_aptos_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }
    fn short(n: u16) -> [u8; 32] { let mut a = [0u8; 32]; a[30..].copy_from_slice(&n.to_be_bytes()); a }
    const SENDER: &str = "0x07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f30";

    /// メインネットのノード自身が組んだ署名対象（POST /transactions/encode_submission、2026-12-07）との一致。
    #[test]
    fn wallet_aptos_signing_message_matches_the_node_encoder() {
        let sender = parse_address(SENDER).unwrap();
        let apt = RawTransaction { sender, sequence: 5, payload: Payload::Apt { to: short(0xabc), amount: 1_500_000 }, max_gas: 2000, gas_price: 100, expiration: 1_796_700_000 };
        assert_eq!(format!("0x{}", hex(&apt.signing_message())), "0xb5e97db07fa0bd0e5598aa3643a9bc6f6693bddc1a9fec9e674a461eaa00b19307968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f3005000000000000000200000000000000000000000000000000000000000000000000000000000000010d6170746f735f6163636f756e74087472616e736665720002200000000000000000000000000000000000000000000000000000000000000abc0860e3160000000000d00700000000000064000000000000006077176b0000000001");
        let usdc = RawTransaction { sender, sequence: 5, payload: Payload::Fungible { metadata: parse_address(USDC_METADATA).unwrap(), to: short(0xabc), amount: 2_500_000 }, max_gas: 2000, gas_price: 100, expiration: 1_796_700_000 };
        assert_eq!(format!("0x{}", hex(&usdc.signing_message())), "0xb5e97db07fa0bd0e5598aa3643a9bc6f6693bddc1a9fec9e674a461eaa00b19307968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f300500000000000000020000000000000000000000000000000000000000000000000000000000000001167072696d6172795f66756e6769626c655f73746f7265087472616e73666572010700000000000000000000000000000000000000000000000000000000000000010e66756e6769626c655f6173736574084d65746164617461000320bae207659db88bea0cbead6da0ed00aac12edcdda169e591cd41c94180b46f3b200000000000000000000000000000000000000000000000000000000000000abc08a025260000000000d00700000000000064000000000000006077176b0000000001");
    }

    #[test]
    fn wallet_aptos_derivation_vector_and_address_refusals() {
        // aptos-ts-sdk の試験で使われる 12 語と、その m/44'/637'/0'/0'/0' の住所。
        let store = MemStore::with("shoot island position soft burden budget tooth cruel issue economy destroy above");
        let key = derive(&seed_bytes(&store).unwrap().0).unwrap();
        assert_eq!(address_text(&address_of(&key.verifying_key().to_bytes())), SENDER);
        assert!(parse_address(SENDER).is_ok());
        for other in [
            "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", "0x1", "0x0000000000000000000000000000000000000000000000000000000000000001", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4", "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC", "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "alice.near", "",
            "07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f30", "0x07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f3", "0x07968dab936c1bad187c60ce4082f307d030d780e91e694ae03aef16aba73f3g",
        ] { assert!(parse_address(other).is_err() || other == "0x0000000000000000000000000000000000000000000000000000000000000001", "{other}"); }
    }

    struct Script { me: String, sequence: u64, apt: u64, usdc: u64, recipient_exists: bool, symbol: &'static str, auth_key: Option<String>, posted: Mutex<Vec<Value>>, simulated: Mutex<Vec<Value>> }
    impl Script {
        fn new() -> Self {
            let store = MemStore::with(TEST_WORDS_12);
            let me = with_key(&store, |k| Ok(address_text(&address_of(&k.verifying_key().to_bytes())))).unwrap();
            Script { me, sequence: 11, apt: 500_000_000, usdc: 25_000_000, recipient_exists: true, symbol: "USDC", auth_key: None, posted: Mutex::new(Vec::new()), simulated: Mutex::new(Vec::new()) }
        }
    }
    impl Net for Script {
        async fn get_json(&self, url: &str) -> Result<Value, String> {
            if url.ends_with("/estimate_gas_price") { return Ok(json!({"gas_estimate": 100})); }
            if let Some(address) = url.split("/accounts/").nth(1) {
                if address == self.me { return Ok(json!({"sequence_number": self.sequence.to_string(), "authentication_key": self.auth_key.clone().unwrap_or_else(|| self.me.clone())})); }
                return if self.recipient_exists { Ok(json!({"sequence_number": "0", "authentication_key": address})) } else { Err("rpc_status_404:{}".into()) };
            }
            Err(format!("script_no_route:{url}"))
        }
        async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { Err("unused".into()) }
        async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
            if url.ends_with("/view") {
                let function = body["function"].as_str().unwrap();
                return Ok(match function {
                    "0x1::coin::balance" => json!([self.apt.to_string()]),
                    "0x1::primary_fungible_store::balance" => json!([self.usdc.to_string()]),
                    "0x1::fungible_asset::symbol" => json!([self.symbol]),
                    "0x1::fungible_asset::decimals" => json!([6]),
                    other => panic!("{other}"),
                });
            }
            if url.ends_with("/transactions/simulate") { self.simulated.lock().unwrap().push(body.clone()); return Ok(json!([{"success": true, "gas_used": "9"}])); }
            self.posted.lock().unwrap().push(body.clone());
            Ok(json!({"hash": echo_hash(body)}))
        }
    }

    fn check_signature(posted: &Value, store: &MemStore) {
        let key = derive(&seed_bytes(store).unwrap().0).unwrap();
        let mut tx_sender = [0u8; 32];
        tx_sender.copy_from_slice(&parse_address(posted["sender"].as_str().unwrap()).unwrap());
        let function = posted["payload"]["function"].as_str().unwrap();
        let args = posted["payload"]["arguments"].as_array().unwrap();
        let n = |v: &Value| v.as_str().unwrap().parse::<u64>().unwrap();
        let payload = if function == "0x1::aptos_account::transfer" {
            Payload::Apt { to: parse_address(args[0].as_str().unwrap()).unwrap(), amount: n(&args[1]) }
        } else {
            Payload::Fungible { metadata: parse_address(args[0].as_str().unwrap()).unwrap(), to: parse_address(args[1].as_str().unwrap()).unwrap(), amount: n(&args[2]) }
        };
        let tx = RawTransaction { sender: tx_sender, sequence: n(&posted["sequence_number"]), payload, max_gas: n(&posted["max_gas_amount"]), gas_price: n(&posted["gas_unit_price"]), expiration: n(&posted["expiration_timestamp_secs"]) };
        let hex_bytes = |v: &Value| { let t = v.as_str().unwrap().trim_start_matches("0x"); (0..t.len() / 2).map(|i| u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<u8>>() };
        let signature: [u8; 64] = hex_bytes(&posted["signature"]["signature"]).try_into().unwrap();
        key.verifying_key().verify_strict(&tx.signing_message(), &ed25519_dalek::Signature::from_bytes(&signature)).unwrap();
        assert_eq!(hex_bytes(&posted["signature"]["public_key"]), key.verifying_key().to_bytes().to_vec());
    }

    #[test]
    fn wallet_aptos_apt_send_simulates_signs_and_posts_to_both() {
        let mut net = Script::new();
        net.recipient_exists = false;
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        let to = "0x0000000000000000000000000000000000000000000000000000000000000abc";
        let out = block_on(send(&net, &yes, &store, to, None, "150000000", 1_796_600_000)).unwrap();
        assert_eq!(out["txid"], echo_hash(&net.posted.lock().unwrap()[0]));
        assert_eq!(net.simulated.lock().unwrap().len(), 2);
        let posted = net.posted.lock().unwrap();
        assert_eq!(posted.len(), 2);
        assert_eq!(posted[0], posted[1]);
        assert_eq!(posted[0]["sequence_number"], "11");
        assert_eq!(posted[0]["max_gas_amount"], "2000");
        check_signature(&posted[0], &store);
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: Aptos") && detail.contains("金額: 1.5 APT") && detail.contains("この送金で作られます") && detail.contains("手数料: 最大 0.002 APT") && detail.contains("本物のお金が動きます"), "{detail}");
    }

    #[test]
    fn wallet_aptos_usdc_goes_through_the_primary_store_after_verifying_the_asset() {
        let net = Script::new();
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        let to = "0x0000000000000000000000000000000000000000000000000000000000000abc";
        block_on(send(&net, &yes, &store, to, Some("USDC"), "12500000", 1_796_600_000)).unwrap();
        let posted = net.posted.lock().unwrap();
        assert_eq!(posted[0]["payload"]["function"], "0x1::primary_fungible_store::transfer");
        assert_eq!(posted[0]["payload"]["arguments"][0], USDC_METADATA);
        check_signature(&posted[0], &store);
        assert!(yes.1.lock().unwrap()[0].1.contains("金額: 12.5 USDC"));
        let mut fake = Script::new();
        fake.symbol = "USDX";
        assert_eq!(block_on(send(&fake, &Answer::yes(), &store, to, Some("USDC"), "1", 1_796_600_000)).unwrap_err(), "wallet_aptos_token_unverified");
        assert!(fake.posted.lock().unwrap().is_empty());
    }

    #[test]
    fn wallet_aptos_refuses_bad_inputs_before_signing() {
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let ok = Script::new();
        let to = "0x0000000000000000000000000000000000000000000000000000000000000abc";
        let run = |net: &Script, to: &str, token: Option<&str>, amount: &str| block_on(send(net, &yes, &store, to, token, amount, 1_796_600_000)).unwrap_err();
        assert_eq!(run(&ok, "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", None, "1"), "wallet_address_invalid");
        assert_eq!(run(&ok, to, None, "0"), "wallet_params_invalid");
        assert_eq!(run(&ok, to, None, "1.5"), "wallet_params_invalid");
        assert_eq!(run(&ok, to, Some("DAI"), "1"), "wallet_aptos_token_unknown");
        assert_eq!(run(&ok, to, None, "499999999"), "wallet_aptos_insufficient_funds");
        assert_eq!(run(&ok, to, Some("USDC"), "25000001"), "wallet_aptos_insufficient_funds");
        let mut rotated = Script::new();
        rotated.auth_key = Some(to.to_owned());
        assert_eq!(run(&rotated, to, None, "1"), "wallet_aptos_key_rotated");
        assert_eq!(yes.asked(), 0);
        assert!(ok.posted.lock().unwrap().is_empty() && rotated.posted.lock().unwrap().is_empty());
    }
}


#[cfg(test)]
#[path = "wallet_aptos_review_tests.rs"]
mod wallet_aptos_review_tests;
