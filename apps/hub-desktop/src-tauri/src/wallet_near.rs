//! 端末ウォレットの NEAR（NEAR と Circle の USDC（NEP-141）の送受信）。
//! 仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段3。口座は ed25519 の公開鍵から作る暗黙の口座（64桁の16進）。
//! 鍵は BIP-39 の種から SLIP-0010（ed25519）で m/44'/397'/0'。取引は Borsh で自前で組む。
//! 読み取りは公開の JSON-RPC 2 系統（fastnear・drpc）で照合する。コントラクトの呼び出しは USDC の ft_transfer と
//! storage_deposit だけ。受け取り側が USDC の登録をしていないときの保管料（storage_deposit）は、窓に出して送り主が払う。

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, Net};
use crate::wallet_seed::{seed_bytes, slip10_ed25519, SeedStore};

const BASES: [&str; 2] = ["https://rpc.mainnet.fastnear.com", "https://near.drpc.org"];
const DECIMALS: u32 = 24;
const USDC_DECIMALS: u32 = 6;
/// Circle のネイティブ USDC（circle.com の対応一覧にある NEAR の住所）。ft_metadata が USDC・小数 6 桁と答えたときだけ使う。
pub const USDC_CONTRACT: &str = "17208628f84f5d6ad33f0da3bbbeb27ffcb398eac501a31bd6ad2011e36133a1";
/// 1 バイトの保管に必要な量（yoctoNEAR）。
const STORAGE_PER_BYTE: u128 = 10_000_000_000_000_000_000;
const NATIVE_GAS: u64 = 10_000_000_000_000;
const FT_GAS: u64 = 30_000_000_000_000;
const STORAGE_GAS: u64 = 10_000_000_000_000;
/// 手数料の上限（yoctoNEAR）。これを超える gas 価格のときは送らない。
const MAX_FEE: u128 = 50_000_000_000_000_000_000_000;

// ------------------------------------------------------------------ 鍵と口座

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secret = slip10_ed25519(seed, &[44, 397, 0])?;
    let bytes: [u8; 32] = secret.0.as_slice().try_into().map_err(|_| "wallet_derive_failed".to_owned())?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn implicit_id(public: &[u8; 32]) -> String { hex(public) }

/// 宛先。64桁の16進（暗黙の口座）か、`.near` で終わる名前。0x… など他の網の形は断る。
fn parse_account(text: &str) -> Result<String, String> {
    let bad = || "wallet_address_invalid".to_owned();
    if text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) { return Ok(text.to_owned()); }
    if text.len() < 7 || text.len() > 64 || !text.ends_with(".near") { return Err(bad()); }
    let valid_part = |part: &str| !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !part.starts_with(['-', '_']) && !part.ends_with(['-', '_'])
        && !["--", "__", "-_", "_-"].iter().any(|pair| part.contains(pair));
    if text.split('.').all(valid_part) { Ok(text.to_owned()) } else { Err(bad()) }
}

// ------------------------------------------------------------------ Borsh の取引

fn borsh_string(text: &str, out: &mut Vec<u8>) {
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text.as_bytes());
}

#[derive(Debug, Clone, PartialEq)]
enum Action {
    Transfer { deposit: u128 },
    FunctionCall { method: String, args: Vec<u8>, gas: u64, deposit: u128 },
}

struct Transaction { signer: String, public: [u8; 32], nonce: u64, receiver: String, block_hash: [u8; 32], actions: Vec<Action> }

impl Transaction {
    fn borsh(&self) -> Vec<u8> {
        let mut out = Vec::new();
        borsh_string(&self.signer, &mut out);
        out.push(0); // ed25519
        out.extend(self.public);
        out.extend(self.nonce.to_le_bytes());
        borsh_string(&self.receiver, &mut out);
        out.extend(self.block_hash);
        out.extend((self.actions.len() as u32).to_le_bytes());
        for action in &self.actions {
            match action {
                Action::Transfer { deposit } => { out.push(3); out.extend(deposit.to_le_bytes()); }
                Action::FunctionCall { method, args, gas, deposit } => {
                    out.push(2);
                    borsh_string(method, &mut out);
                    out.extend((args.len() as u32).to_le_bytes());
                    out.extend(args);
                    out.extend(gas.to_le_bytes());
                    out.extend(deposit.to_le_bytes());
                }
            }
        }
        out
    }
    fn hash(&self) -> [u8; 32] { Sha256::digest(self.borsh()).into() }
    /// 署名つきの取引（Base64）と、取引のハッシュ（Base58）。
    fn signed(&self, key: &SigningKey) -> (String, String) {
        let hash = self.hash();
        let mut out = self.borsh();
        out.push(0);
        out.extend(key.sign(&hash).to_bytes());
        (B64.encode(out), bitcoin::base58::encode(&hash))
    }
}

// ------------------------------------------------------------------ 読み取り（2 系統）

async fn rpc<N: Net>(net: &N, base: &str, method: &str, params: Value) -> Result<Value, String> {
    let reply = net.post_json(base, &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).await?;
    if let Some(error) = reply.get("error") {
        let text = error.to_string();
        if text.contains("UNKNOWN_ACCOUNT") || text.contains("UNKNOWN_ACCESS_KEY") || text.contains("does not exist") { return Ok(Value::Null); }
        if error.get("code").and_then(Value::as_i64).is_some_and(|c| matches!(c, 429 | -32005)) { return Err("rpc_rate_limited".into()); }
        return Err(format!("rpc:{}", text.chars().take(200).collect::<String>()));
    }
    let result = reply.get("result").cloned().ok_or("rpc_bad_response")?;
    if result.get("error").and_then(Value::as_str).is_some_and(|e| e.contains("does not exist")) { return Ok(Value::Null); }
    if result.get("error").is_some() { return Err("rpc_bad_response".into()); }
    Ok(result)
}

fn u128_of(value: &Value) -> Result<u128, String> {
    value.as_str().and_then(|s| s.parse().ok()).ok_or_else(|| "rpc_bad_response".to_owned())
}

#[derive(Debug, PartialEq, Clone)]
struct Account { amount: u128, locked: u128, storage_usage: u64 }

async fn account_state<N: Net>(net: &N, base: &str, id: &str) -> Result<Option<Account>, String> {
    let r = rpc(net, base, "query", json!({"request_type": "view_account", "finality": "final", "account_id": id})).await?;
    if r.is_null() { return Ok(None); }
    Ok(Some(Account { amount: u128_of(&r["amount"])?, locked: u128_of(&r["locked"])?, storage_usage: r["storage_usage"].as_u64().ok_or("rpc_bad_response")? }))
}

async fn read_account<N: Net>(net: &N, id: &str) -> Result<Option<Account>, String> {
    let [first, second] = BASES;
    let a = account_state(net, first, id).await;
    let b = account_state(net, second, id).await;
    agree(a, b)
}

/// 全権の鍵の nonce。鍵が無い・全権でない口座では None。
async fn nonce_of<N: Net>(net: &N, base: &str, id: &str, public: &[u8; 32]) -> Result<Option<u64>, String> {
    let r = rpc(net, base, "query", json!({"request_type": "view_access_key", "finality": "final", "account_id": id, "public_key": format!("ed25519:{}", bitcoin::base58::encode(public))})).await?;
    if r.is_null() || r["permission"] != json!("FullAccess") { return Ok(None); }
    Ok(Some(r["nonce"].as_u64().ok_or("rpc_bad_response")?))
}

async fn view<N: Net>(net: &N, base: &str, contract: &str, method: &str, args: &Value) -> Result<Value, String> {
    let r = rpc(net, base, "query", json!({"request_type": "call_function", "finality": "final", "account_id": contract, "method_name": method, "args_base64": B64.encode(args.to_string())})).await?;
    let bytes: Vec<u8> = r["result"].as_array().ok_or("rpc_bad_response")?.iter().map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(|| "rpc_bad_response".to_owned())).collect::<Result<_, _>>()?;
    serde_json::from_slice(&bytes).map_err(|_| "rpc_bad_response".to_owned())
}

async fn view_both<N: Net>(net: &N, method: &str, args: &Value) -> Result<Value, String> {
    let [first, second] = BASES;
    let a = view(net, first, USDC_CONTRACT, method, args).await.map(|v| v.to_string());
    let b = view(net, second, USDC_CONTRACT, method, args).await.map(|v| v.to_string());
    serde_json::from_str(&agree(a, b)?).map_err(|_| "rpc_bad_response".to_owned())
}

async fn verify_usdc<N: Net>(net: &N) -> Result<(), String> {
    let [first, second] = BASES;
    for base in [first, second] {
        let meta = view(net, base, USDC_CONTRACT, "ft_metadata", &json!({})).await?;
        if meta["symbol"] != json!("USDC") || meta["decimals"].as_u64() != Some(u64::from(USDC_DECIMALS)) { return Err("wallet_near_token_unverified".into()); }
    }
    Ok(())
}

async fn usdc_balance<N: Net>(net: &N, id: &str) -> Result<u128, String> {
    u128_of(&view_both(net, "ft_balance_of", &json!({"account_id": id})).await?)
}

async fn gas_price<N: Net>(net: &N) -> Result<u128, String> {
    let [first, second] = BASES;
    let read = |base: &'static str| async move { rpc(net, base, "gas_price", json!([null])).await.and_then(|r| u128_of(&r["gas_price"])) };
    let a = read(first).await;
    let b = read(second).await;
    // 価格はブロックごとに少し動く。大きいほうを手数料の上限に使う。
    let (a, b) = (a?, b?);
    Ok(a.max(b))
}

/// 参照ブロック。片方の最終ブロックを、もう片方も知っていること。
async fn reference_block<N: Net>(net: &N) -> Result<[u8; 32], String> {
    let [first, second] = BASES;
    let a = rpc(net, first, "block", json!({"finality": "final"})).await?;
    let hash = a["header"]["hash"].as_str().ok_or("rpc_bad_response")?.to_owned();
    let b = rpc(net, second, "block", json!({"block_id": hash})).await?;
    if b["header"]["hash"].as_str() != Some(&hash) { return Err("wallet_providers_disagree".into()); }
    bitcoin::base58::decode(&hash).ok().and_then(|v| v.try_into().ok()).ok_or_else(|| "rpc_bad_response".to_owned())
}

async fn broadcast<N: Net>(net: &N, signed: &str) -> Result<(), String> {
    let mut accepted = false;
    let mut last = "rpc_unreachable".to_owned();
    for base in BASES {
        match rpc(net, base, "send_tx", json!({"signed_tx_base64": signed, "wait_until": "NONE"})).await {
            Ok(v) if !v.is_null() => accepted = true,
            Ok(_) => last = "rpc_bad_response".to_owned(),
            Err(e) => last = e,
        }
    }
    if accepted { Ok(()) } else { Err(last) }
}

// ------------------------------------------------------------------ 公開の入口

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    with_key(store, |key| Ok(json!({ "address": implicit_id(&key.verifying_key().to_bytes()) })))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let id = with_key(store, |key| Ok(implicit_id(&key.verifying_key().to_bytes())))?;
    let state = read_account(net, &id).await?;
    let Some(state) = state else { return Ok(json!({ "near": "0", "reserve": "0", "usdc": null, "exists": false })) };
    let reserve = u128::from(state.storage_usage) * STORAGE_PER_BYTE;
    // amount はすでにロック分を除いた残高。保管料はロック分でも賄えるので、足りない分だけ引く。
    let spendable = state.amount.saturating_sub(reserve.saturating_sub(state.locked));
    let usdc = usdc_balance(net, &id).await.ok();
    Ok(json!({ "near": spendable.to_string(), "reserve": reserve.to_string(), "usdc": usdc.map(|v| v.to_string()), "exists": true }))
}

/// 送金。`token` は `None`（NEAR）か `Some("USDC")`。`amount` は最小単位（NEAR は 1e-24、USDC は 1e-6）の整数。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, token: Option<&str>, amount: &str) -> Result<Value, String> {
    let receiver = parse_account(to)?;
    let amount = amount.parse::<u128>().ok().filter(|v| *v > 0 && v.to_string() == amount).ok_or("wallet_params_invalid")?;
    let usdc = match token { None => false, Some("USDC") => true, _ => return Err("wallet_near_token_unknown".into()) };
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let public = key.verifying_key().to_bytes();
    let signer = implicit_id(&public);
    if signer == receiver { return Err("wallet_params_invalid".into()); }
    let mine = read_account(net, &signer).await?.ok_or("wallet_near_insufficient_funds")?;
    let reserve = u128::from(mine.storage_usage) * STORAGE_PER_BYTE;
    let spendable = mine.amount.saturating_sub(reserve.saturating_sub(mine.locked));
    let price = gas_price(net).await?;
    // 名前つきの口座は、あること（打ち間違いでないこと）を確かめる。暗黙の口座は、まだ無くてもよい（送ると作られる）。
    let receiver_account = read_account(net, &receiver).await?;
    let implicit = receiver.len() == 64 && receiver.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if receiver_account.is_none() && !implicit { return Err("wallet_near_destination_unknown".into()); }

    let mut extra = vec![format!("予約（保管料）: {} NEAR（この分は使えません）", format_units(reserve, DECIMALS))];
    let (actions, contract, symbol, shown, gas_total) = if usdc {
        verify_usdc(net).await?;
        let have = usdc_balance(net, &signer).await?;
        if amount > have { return Err("wallet_near_insufficient_funds".into()); }
        let registered = !view_both(net, "storage_balance_of", &json!({"account_id": receiver})).await?.is_null();
        let mut actions = Vec::new();
        let mut deposit = 0u128;
        let mut gas = FT_GAS;
        if !registered {
            let min = u128_of(&view_both(net, "storage_balance_bounds", &json!({})).await?["min"])?;
            deposit = min;
            gas += STORAGE_GAS;
            actions.push(Action::FunctionCall { method: "storage_deposit".into(), args: json!({"account_id": receiver, "registration_only": true}).to_string().into_bytes(), gas: STORAGE_GAS, deposit: min });
            extra.push(format!("宛先は USDC の登録がありません。保管料 {} NEAR を、あなたが払います（宛先の登録に使われます）", format_units(min, DECIMALS)));
        }
        actions.push(Action::FunctionCall { method: "ft_transfer".into(), args: json!({"receiver_id": receiver, "amount": amount.to_string()}).to_string().into_bytes(), gas: FT_GAS, deposit: 1 });
        extra.push("USDC の送金に、1 yoctoNEAR を添えます".to_owned());
        if spendable < deposit + 1 + u128::from(gas) * price { return Err("wallet_near_insufficient_funds".into()); }
        (actions, USDC_CONTRACT.to_owned(), "USDC", format_units(amount, USDC_DECIMALS), gas)
    } else {
        if spendable < amount.saturating_add(u128::from(NATIVE_GAS) * price) { return Err("wallet_near_insufficient_funds".into()); }
        if receiver_account.is_none() { extra.push("宛先は未使用の口座です。この送金で作られます".to_owned()); }
        (vec![Action::Transfer { deposit: amount }], receiver.clone(), "NEAR", format_units(amount, DECIMALS), NATIVE_GAS)
    };
    let max_fee = u128::from(gas_total) * price;
    if max_fee > MAX_FEE { return Err("wallet_near_fee_too_high".into()); }
    let (summary, detail) = dialog_text(
        &format!("{symbol}を送ります"), "NEAR", true, &receiver, &format!("{shown} {symbol}"),
        &format!("最大 {} NEAR（使わなかった分は戻ります）", format_units(max_fee, DECIMALS)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    let [first, second] = BASES;
    let nonce_a = nonce_of(net, first, &signer, &public).await?;
    let nonce_b = nonce_of(net, second, &signer, &public).await?;
    let nonce = agree(Ok(nonce_a), Ok(nonce_b))?.ok_or("wallet_near_no_access_key")?;
    let block_hash = reference_block(net).await?;
    let tx = Transaction { signer, public, nonce: nonce.checked_add(1).ok_or("wallet_params_invalid")?, receiver: contract, block_hash, actions };
    let (signed, hash) = tx.signed(&key);
    broadcast(net, &signed).await?;
    Ok(json!({ "txid": hash }))
}

#[cfg(test)]
mod wallet_near_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }
    fn b58(text: &str) -> Vec<u8> { bitcoin::base58::decode(text).unwrap() }

    /// メインネットの実物の転送（2026-12-07、tx_check_1.near）。nonce・受取人・額・参照ブロックを同じ欄から組み直し、ハッシュと署名が一致する。
    #[test]
    fn wallet_near_borsh_matches_a_real_mainnet_transfer() {
        let public: [u8; 32] = b58("2tRjk731wZqkobuiF3ktJLPuV5XC7MHqhRv9q52K55Uc").try_into().unwrap();
        let tx = Transaction {
            signer: "tx_check_1.near".into(), public, nonce: 221_840_125_007_434, receiver: "tx_check_1.near".into(),
            block_hash: b58("HwWWMxCf5sZ8J1ygv5iiWnQgcfgnyyf2GYqKGdTJVeFB").try_into().unwrap(),
            actions: vec![Action::Transfer { deposit: 10_000_000_000 }],
        };
        assert_eq!(bitcoin::base58::encode(&tx.hash()), "3NbNXPzYjVartmm4764SwDR7XebrQE9ytEAaid1vHiXW");
        let signature: [u8; 64] = b58("3jjJK4scoFPjXL4r3eLAPSHFSSq4Pq6mxHKzbGc5JL83L91Yf6urKRoSXJgbwJJrBGDW37pXjZMpmSZFG9Ls4dTU").try_into().unwrap();
        ed25519_dalek::VerifyingKey::from_bytes(&public).unwrap().verify_strict(&tx.hash(), &ed25519_dalek::Signature::from_bytes(&signature)).unwrap();
    }

    #[test]
    fn wallet_near_account_ids_and_refusals() {
        let store = MemStore::with(TEST_WORDS_12);
        let seed = seed_bytes(&store).unwrap();
        // m/44'/397'/0'。BIP-39 の「abandon…about」に対する公開された NEAR の値は見つからなかったので、SLIP-0010 の部品と突き合わせる。
        let key = derive(&seed.0).unwrap();
        assert_eq!(key.to_bytes().as_slice(), slip10_ed25519(&seed.0, &[44, 397, 0]).unwrap().0.as_slice());
        assert_eq!(implicit_id(&key.verifying_key().to_bytes()).len(), 64);
        for ok in ["alice.near", "a-b_c.d1.near", "17208628f84f5d6ad33f0da3bbbeb27ffcb398eac501a31bd6ad2011e36133a1"] { assert!(parse_account(ok).is_ok(), "{ok}"); }
        for other in [
            "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu", "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
            "cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4", "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs",
            "alice", "Alice.near", "-a.near", "a..near", ".near", "a b.near", "", "17208628F84F5D6AD33F0DA3BBBEB27FFCB398EAC501A31BD6AD2011E36133A1",
            "17208628f84f5d6ad33f0da3bbbeb27ffcb398eac501a31bd6ad2011e36133a", "alice.near.", "alice.eth",
        ] { assert!(parse_account(other).is_err(), "{other}"); }
    }

    struct Script {
        me: String, balance: u128, usdc: u128, registered: bool, known: Vec<String>, symbol: &'static str,
        sent: Mutex<Vec<String>>,
    }
    impl Script {
        fn new() -> Self {
            let store = MemStore::with(TEST_WORDS_12);
            let me = with_key(&store, |k| Ok(implicit_id(&k.verifying_key().to_bytes()))).unwrap();
            Script { me, balance: 5_000_000_000_000_000_000_000_000, usdc: 25_000_000, registered: true, known: vec!["bob.near".into()], symbol: "USDC", sent: Mutex::new(Vec::new()) }
        }
    }
    impl Net for Script {
        async fn get_json(&self, _url: &str) -> Result<Value, String> { Err("unused".into()) }
        async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { Err("unused".into()) }
        async fn post_json(&self, _url: &str, body: &Value) -> Result<Value, String> {
            let method = body["method"].as_str().unwrap();
            let params = &body["params"];
            let result = match method {
                "gas_price" => json!({"gas_price": "100000000"}),
                "block" => json!({"header": {"hash": bitcoin::base58::encode(&[7u8; 32])}}),
                "send_tx" => { self.sent.lock().unwrap().push(params["signed_tx_base64"].as_str().unwrap().to_owned()); json!({"final_execution_status": "NONE"}) }
                "query" => match params["request_type"].as_str().unwrap() {
                    "view_account" => {
                        let id = params["account_id"].as_str().unwrap();
                        if id == self.me { json!({"amount": self.balance.to_string(), "locked": "0", "storage_usage": 182}) }
                        else if self.known.iter().any(|k| k == id) { json!({"amount": "1000", "locked": "0", "storage_usage": 182}) }
                        else { return Ok(json!({"error": {"cause": {"name": "UNKNOWN_ACCOUNT"}}})); }
                    }
                    "view_access_key" => json!({"nonce": 41, "permission": "FullAccess"}),
                    "call_function" => {
                        let args: Value = serde_json::from_slice(&B64.decode(params["args_base64"].as_str().unwrap()).unwrap()).unwrap();
                        let value = match params["method_name"].as_str().unwrap() {
                            "ft_metadata" => json!({"symbol": self.symbol, "decimals": 6}),
                            "ft_balance_of" => json!(self.usdc.to_string()),
                            "storage_balance_of" => if self.registered { json!({"total": "1", "available": "0"}) } else { Value::Null },
                            "storage_balance_bounds" => json!({"min": "1250000000000000000000", "max": "1250000000000000000000"}),
                            other => panic!("{other} {args}"),
                        };
                        json!({"result": value.to_string().bytes().collect::<Vec<u8>>()})
                    }
                    other => panic!("{other}"),
                },
                other => panic!("{other}"),
            };
            Ok(json!({"result": result}))
        }
    }

    #[test]
    fn wallet_near_native_send_to_an_implicit_account_creates_it_and_broadcasts_to_both() {
        let net = Script::new();
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        let to = "17208628f84f5d6ad33f0da3bbbeb27ffcb398eac501a31bd6ad2011e36133a1";
        let out = block_on(send(&net, &yes, &store, to, None, "1500000000000000000000000")).unwrap();
        let sent = net.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
        let raw = B64.decode(&sent[0]).unwrap();
        // 末尾: 署名の型 0 と 64 バイト。その前までが Borsh の取引で、ハッシュが返り値と一致する。
        let body = &raw[..raw.len() - 65];
        assert_eq!(raw[raw.len() - 65], 0);
        assert_eq!(out["txid"], bitcoin::base58::encode(&Sha256::digest(body)));
        // 参照ブロックと nonce（41 + 1）が入っている。
        assert!(body.windows(32).any(|w| w == [7u8; 32]));
        assert!(body.windows(8).any(|w| w == 42u64.to_le_bytes()));
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: NEAR") && detail.contains("金額: 1.5 NEAR") && detail.contains("この送金で作られます") && detail.contains("手数料: 最大 0.001 NEAR") && detail.contains("本物のお金が動きます"), "{detail}");
    }

    #[test]
    fn wallet_near_usdc_pays_the_recipients_storage_deposit_only_when_unregistered() {
        let store = MemStore::with(TEST_WORDS_12);
        let mut net = Script::new();
        net.registered = false;
        let yes = Answer::yes();
        block_on(send(&net, &yes, &store, "bob.near", Some("USDC"), "12500000")).unwrap();
        let detail = yes.1.lock().unwrap()[0].1.clone();
        assert!(detail.contains("金額: 12.5 USDC") && detail.contains("保管料 0.00125 NEAR") && detail.contains("1 yoctoNEAR"), "{detail}");
        let raw = B64.decode(&net.sent.lock().unwrap()[0]).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("storage_deposit") && text.contains("ft_transfer") && text.contains("\"receiver_id\":\"bob.near\""), "storage_deposit の次に ft_transfer");
        assert!(text.find("storage_deposit").unwrap() < text.find("ft_transfer").unwrap());
        // 登録ずみなら、保管料は無い。
        let registered = Script::new();
        let yes2 = Answer::yes();
        block_on(send(&registered, &yes2, &store, "bob.near", Some("USDC"), "12500000")).unwrap();
        assert!(!yes2.1.lock().unwrap()[0].1.contains("宛先は USDC の登録がありません"));
        assert!(!String::from_utf8_lossy(&B64.decode(&registered.sent.lock().unwrap()[0]).unwrap()).contains("storage_deposit"));
    }

    #[test]
    fn wallet_near_refuses_bad_inputs_and_unverified_tokens_before_signing() {
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let ok = Script::new();
        let run = |net: &Script, to: &str, token: Option<&str>, amount: &str| block_on(send(net, &yes, &store, to, token, amount)).unwrap_err();
        assert_eq!(run(&ok, "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", None, "1"), "wallet_address_invalid");
        assert_eq!(run(&ok, "bob.near", None, "0"), "wallet_params_invalid");
        assert_eq!(run(&ok, "bob.near", None, "1.5"), "wallet_params_invalid");
        assert_eq!(run(&ok, "bob.near", Some("DAI"), "1"), "wallet_near_token_unknown");
        assert_eq!(run(&ok, "nobody.near", None, "1"), "wallet_near_destination_unknown");
        assert_eq!(run(&ok, &ok.me.clone(), None, "1"), "wallet_params_invalid");
        assert_eq!(run(&ok, "bob.near", None, "5000000000000000000000000"), "wallet_near_insufficient_funds");
        assert_eq!(run(&ok, "bob.near", Some("USDC"), "25000001"), "wallet_near_insufficient_funds");
        let mut fake = Script::new();
        fake.symbol = "USDX";
        assert_eq!(run(&fake, "bob.near", Some("USDC"), "1"), "wallet_near_token_unverified");
        assert_eq!(yes.asked(), 0);
        assert!(ok.sent.lock().unwrap().is_empty() && fake.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn wallet_near_balance_reports_spendable_after_the_storage_reserve() {
        let net = Script::new();
        let store = MemStore::with(TEST_WORDS_12);
        let out = block_on(balance(&net, &store)).unwrap();
        assert_eq!(out["near"], (5_000_000_000_000_000_000_000_000u128 - 182 * STORAGE_PER_BYTE).to_string());
        assert_eq!(out["usdc"], "25000000");
        assert_eq!(out["exists"], true);
    }
}


#[cfg(test)]
#[path = "wallet_near_review_tests.rs"]
mod wallet_near_review_tests;
