//! 端末ウォレットの Tron（TRX と TRC-20 の USDT）。仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段2。
//! 鍵は24語から BIP-44（m/44'/195'/0'/0/0、secp256k1）で端末の中で導く。取引（protobuf）は自前で組み、窓口には作らせない。
//! 読み取りは公開の窓口2つ（TronGrid・PublicNode）で照合し、食い違えば送らない。送る前に、燃える TRX（帯域・エネルギー）を見せる。
//! 台帳内の交換・ステーキング・投票・凍結は扱わない。

use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv};
use bitcoin::secp256k1::Secp256k1;
use k256::ecdsa::SigningKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sha3::Keccak256;

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, parse_u64, Net};
use crate::wallet_seed::{seed_bytes, SeedStore};

pub const USDT_CONTRACT: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";
const BASES: [&str; 2] = ["https://api.trongrid.io", "https://tron-rpc.publicnode.com"];
const TRX_DECIMALS: u32 = 6;
const TOKEN_DECIMALS: u32 = 6;
const EXPIRY_MS: u64 = 60_000;
/// 署名つき取引の大きさに足される、帯域の見積もり用の上乗せ（Tron の MAX_RESULT_SIZE_IN_TX）。
const RESULT_PAD: u64 = 64;
/// 1回の送金で燃やしてよい TRX の上限（sun）。これを超える見積もりは送らない。
const MAX_BURN_SUN: u64 = 100_000_000;

// ------------------------------------------------------------------ 鍵とアドレス

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secp = Secp256k1::new();
    let fail = || "wallet_derive_failed".to_owned();
    let mut master = Xpriv::new_master(bitcoin::Network::Bitcoin, seed).map_err(|_| fail())?;
    let path: DerivationPath = [44, 195, 0].iter().map(|n| ChildNumber::from_hardened_idx(*n).map_err(|_| fail()))
        .chain([0, 0].iter().map(|n| ChildNumber::from_normal_idx(*n).map_err(|_| fail())))
        .collect::<Result<Vec<_>, _>>()?.into();
    let child = master.derive_priv(&secp, &path).map_err(|_| fail());
    master.private_key.non_secure_erase();
    let mut child = child?;
    let mut bytes = child.private_key.secret_bytes();
    child.private_key.non_secure_erase();
    let key = SigningKey::from_slice(&bytes).map_err(|_| fail());
    bytes.fill(0);
    key
}

fn keccak(data: &[u8]) -> [u8; 32] { Keccak256::digest(data).into() }

/// 21バイト（0x41 + 20バイト）。
fn address_bytes(key: &SigningKey) -> [u8; 21] {
    let point = key.verifying_key().to_encoded_point(false);
    let hash = keccak(&point.as_bytes()[1..]);
    let mut out = [0x41u8; 21];
    out[1..].copy_from_slice(&hash[12..]);
    out
}

fn encode_address(bytes: &[u8; 21]) -> String { bitcoin::base58::encode_check(bytes) }

/// Tron のアドレスだけを受ける（base58check、21バイト、先頭 0x41）。ほかのチェーンのアドレスは断る。
fn parse_address(text: &str) -> Result<[u8; 21], String> {
    let bytes = bitcoin::base58::decode_check(text.trim()).map_err(|_| "wallet_params_invalid".to_owned())?;
    let bytes: [u8; 21] = bytes.try_into().map_err(|_| "wallet_params_invalid".to_owned())?;
    if bytes[0] != 0x41 { return Err("wallet_params_invalid".into()); }
    Ok(bytes)
}

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

// ------------------------------------------------------------------ protobuf

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 { out.push(byte); return; }
        out.push(byte | 0x80);
    }
}
fn field_varint(number: u32, value: u64, out: &mut Vec<u8>) { varint(u64::from(number) << 3, out); varint(value, out); }
fn field_bytes(number: u32, value: &[u8], out: &mut Vec<u8>) { varint(u64::from(number) << 3 | 2, out); varint(value.len() as u64, out); out.extend_from_slice(value); }

fn contract_message(kind: u64, type_url: &str, value: &[u8]) -> Vec<u8> {
    let mut any = Vec::new();
    field_bytes(1, type_url.as_bytes(), &mut any);
    field_bytes(2, value, &mut any);
    let mut contract = Vec::new();
    field_varint(1, kind, &mut contract);
    field_bytes(2, &any, &mut contract);
    contract
}

fn transfer_contract(from: &[u8; 21], to: &[u8; 21], sun: u64) -> Vec<u8> {
    let mut value = Vec::new();
    field_bytes(1, from, &mut value);
    field_bytes(2, to, &mut value);
    field_varint(3, sun, &mut value);
    contract_message(1, "type.googleapis.com/protocol.TransferContract", &value)
}

fn trigger_contract(from: &[u8; 21], contract: &[u8; 21], data: &[u8]) -> Vec<u8> {
    let mut value = Vec::new();
    field_bytes(1, from, &mut value);
    field_bytes(2, contract, &mut value);
    field_bytes(4, data, &mut value);
    contract_message(31, "type.googleapis.com/protocol.TriggerSmartContract", &value)
}

/// `Transaction.raw_data`。フィールドは番号順（1, 4, 8, 11, 14, 18）。
fn raw_data(ref_number: u64, ref_hash: &[u8; 32], timestamp_ms: u64, expiration_ms: u64, contract: &[u8], fee_limit: Option<u64>) -> Vec<u8> {
    let mut out = Vec::new();
    field_bytes(1, &ref_number.to_be_bytes()[6..8], &mut out);
    field_bytes(4, &ref_hash[8..16], &mut out);
    field_varint(8, expiration_ms, &mut out);
    field_bytes(11, contract, &mut out);
    field_varint(14, timestamp_ms, &mut out);
    if let Some(limit) = fee_limit { field_varint(18, limit, &mut out); }
    out
}

fn transfer_data(to: &[u8; 21], amount: u64) -> Vec<u8> {
    let mut data = vec![0xa9, 0x05, 0x9c, 0xbb];
    data.extend([0u8; 12]);
    data.extend(&to[1..]);
    data.extend([0u8; 24]);
    data.extend(amount.to_be_bytes());
    data
}

fn signed_transaction(raw: &[u8], key: &SigningKey) -> Result<(String, Vec<u8>), String> {
    let txid: [u8; 32] = Sha256::digest(raw).into();
    let (signature, recovery) = key.sign_prehash_recoverable(&txid).map_err(|_| "wallet_sign_failed".to_owned())?;
    let mut sig = signature.to_bytes().to_vec();
    sig.push(recovery.to_byte());
    let mut tx = Vec::new();
    field_bytes(1, raw, &mut tx);
    field_bytes(2, &sig, &mut tx);
    Ok((hex(&txid), tx))
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

// ------------------------------------------------------------------ 読み取り

async fn post<N: Net>(net: &N, base: &str, path: &str, body: Value) -> Result<Value, String> {
    let value = net.post_json(&format!("{base}/wallet/{path}"), &body).await?;
    if value.get("Error").is_some() || value.get("code").is_some_and(|c| c.is_string()) { return Err("rpc_bad_response".into()); }
    Ok(value)
}

/// (残高 sun, 口座があるか, 契約か)。未使用のアドレスは `{}` が返る。
async fn account_state<N: Net>(net: &N, base: &str, address: &str) -> Result<(u64, bool, bool), String> {
    let value = post(net, base, "getaccount", json!({"address": address, "visible": true})).await?;
    let exists = value.get("address").is_some();
    let balance = value.get("balance").map_or(Ok(0), |v| v.as_u64().ok_or_else(|| "rpc_bad_response".to_owned()))?;
    // 契約のアドレスは、口座の種類が "Contract" と返る。
    let is_contract = value.get("type").and_then(Value::as_str) == Some("Contract");
    Ok((balance, exists, is_contract))
}

async fn constant_call<N: Net>(net: &N, base: &str, owner: &str, function: &str, parameter: &str) -> Result<Value, String> {
    let value = post(net, base, "triggerconstantcontract", json!({
        "owner_address": owner, "contract_address": USDT_CONTRACT, "function_selector": function, "parameter": parameter, "visible": true,
    })).await?;
    if value.get("result").and_then(|r| r.get("result")).and_then(Value::as_bool) != Some(true) { return Err("rpc_bad_response".into()); }
    Ok(value)
}

fn pad_address(bytes: &[u8; 21]) -> String { format!("{}{}", "0".repeat(24), hex(&bytes[1..])) }

fn constant_u128(value: &Value) -> Result<u128, String> {
    let bad = || "rpc_bad_response".to_owned();
    let text = value.get("constant_result").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).ok_or_else(bad)?;
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) || text[..32].bytes().any(|b| b != b'0') { return Err(bad()); }
    u128::from_str_radix(&text[32..], 16).map_err(|_| bad())
}

async fn token_balance<N: Net>(net: &N, base: &str, owner: &[u8; 21]) -> Result<u128, String> {
    constant_u128(&constant_call(net, base, &encode_address(owner), "balanceOf(address)", &pad_address(owner)).await?)
}

/// USDT の契約が本当に USDT（6桁）かを、2つの窓口の答えで確かめる。
async fn verify_token<N: Net>(net: &N, owner: &str) -> Result<(), String> {
    for base in BASES {
        let decimals = constant_u128(&constant_call(net, base, owner, "decimals()", "").await?)?;
        let symbol = constant_call(net, base, owner, "symbol()", "").await?;
        let text = symbol.get("constant_result").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).unwrap_or_default();
        // ABI の string: 32バイトの位置、32バイトの長さ、本体。
        let ok = text.len() >= 192 && &text[128..136] == "55534454" && u128::from_str_radix(&text[64..128], 16) == Ok(4);
        if decimals != u128::from(TOKEN_DECIMALS) || !ok { return Err("wallet_tron_token_unknown".into()); }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Clone, Copy)]
struct Resources { free_left: u64, staked_left: u64, energy_left: u64 }

async fn resources<N: Net>(net: &N, base: &str, address: &str) -> Result<Resources, String> {
    let value = post(net, base, "getaccountresource", json!({"address": address, "visible": true})).await?;
    let field = |key: &str| value.get(key).map_or(Ok(0u64), |v| v.as_u64().ok_or_else(|| "rpc_bad_response".to_owned()));
    let free = field("freeNetLimit")?.saturating_sub(field("freeNetUsed")?);
    let staked = field("NetLimit")?.saturating_sub(field("NetUsed")?);
    let energy = field("EnergyLimit")?.saturating_sub(field("EnergyUsed")?);
    Ok(Resources { free_left: free, staked_left: staked, energy_left: energy })
}

#[derive(Debug, PartialEq, Clone, Copy)]
struct Prices { bandwidth: u64, energy: u64, new_account: u64, create_account: u64 }

async fn prices<N: Net>(net: &N, base: &str) -> Result<Prices, String> {
    let bad = || "rpc_bad_response".to_owned();
    let value = net.get_json(&format!("{base}/wallet/getchainparameters")).await?;
    let list = value.get("chainParameter").and_then(Value::as_array).ok_or_else(bad)?;
    let find = |key: &str| list.iter().find(|p| p.get("key").and_then(Value::as_str) == Some(key)).and_then(|p| p.get("value")).and_then(Value::as_u64).ok_or_else(bad);
    Ok(Prices { bandwidth: find("getTransactionFee")?, energy: find("getEnergyFee")?, new_account: find("getCreateNewAccountFeeInSystemContract")?, create_account: find("getCreateAccountFee")? })
}

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    with_key(store, |key| Ok(json!({ "address": encode_address(&address_bytes(key)) })))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let owner = with_key(store, |key| Ok(address_bytes(key)))?;
    let text = encode_address(&owner);
    let [first, second] = BASES;
    let trx = agree(account_state(net, first, &text).await, account_state(net, second, &text).await)?.0;
    let usdt = agree(token_balance(net, first, &owner).await, token_balance(net, second, &owner).await)?;
    Ok(json!({ "trx": trx.to_string(), "usdt": usdt.to_string() }))
}

// ------------------------------------------------------------------ 送金

/// 参照ブロック。2つの窓口の「いま」のうち低いほうを選び、もう片方にも同じブロックIDがあることを確かめる。
async fn reference_block<N: Net>(net: &N) -> Result<(u64, [u8; 32]), String> {
    let bad = || "rpc_bad_response".to_owned();
    let parse = |value: &Value| -> Result<(u64, [u8; 32]), String> {
        let number = value.get("block_header").and_then(|h| h.get("raw_data")).and_then(|r| r.get("number")).and_then(Value::as_u64).ok_or_else(bad)?;
        let id = value.get("blockID").and_then(Value::as_str).ok_or_else(bad)?;
        let bytes: [u8; 32] = decode_hex(id)?.try_into().map_err(|_| bad())?;
        Ok((number, bytes))
    };
    let [first, second] = BASES;
    let a = parse(&post(net, first, "getnowblock", json!({})).await?)?;
    let b = parse(&post(net, second, "getnowblock", json!({})).await?)?;
    let (low, other) = if a.0 <= b.0 { (a, second) } else { (b, first) };
    let check = parse(&post(net, other, "getblockbynum", json!({"num": low.0})).await?)?;
    if check != low { return Err("wallet_providers_disagree".into()); }
    Ok(low)
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 || !text.bytes().all(|b| b.is_ascii_hexdigit()) { return Err("rpc_bad_response".into()); }
    Ok((0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap_or(0)).collect())
}

async fn broadcast<N: Net>(net: &N, tx: &[u8], expected: &str) -> Result<(), String> {
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted = false;
    for base in BASES {
        match net.post_json(&format!("{base}/wallet/broadcasthex"), &json!({"transaction": hex(tx)})).await {
            Ok(value) if value.get("result").and_then(Value::as_bool) == Some(true) && value.get("txid").and_then(Value::as_str) == Some(expected) => accepted = true,
            Ok(_) => last = "rpc_bad_response".to_owned(),
            Err(error) => last = error,
        }
    }
    if accepted { Ok(()) } else { Err(last) }
}

struct Plan { raw_len: u64, bandwidth_burn: u64, energy: u64, energy_burn: u64, fee_limit: Option<u64>, activation: u64 }

impl Plan {
    fn max_burn(&self) -> u64 { self.bandwidth_burn + self.energy_burn + self.activation }
}

/// 送金。`token` が `Some("USDT")` のとき TRC-20 の USDT。`amount` は最小単位（sun / USDT の最小単位）の10進文字列。
/// `now_ms` は取引の時刻（ミリ秒、Unix）。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, token: Option<&str>, amount: &str, now_ms: u64) -> Result<Value, String> {
    let to_bytes = parse_address(to)?;
    let amount = parse_u64(amount)?;
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let from = address_bytes(&key);
    if amount == 0 || to_bytes == from { return Err("wallet_params_invalid".into()); }
    if !matches!(token, None | Some("USDT")) { return Err("wallet_tron_token_unknown".into()); }
    // 契約のアドレスへの USDT は戻らない。USDT の契約そのものも同じ。
    if token.is_some() && to_bytes == parse_address(USDT_CONTRACT)? { return Err("wallet_tron_recipient_is_contract".into()); }
    let (from_text, to_text) = (encode_address(&from), encode_address(&to_bytes));
    let [first, second] = BASES;
    let (balance, _, _) = agree(account_state(net, first, &from_text).await, account_state(net, second, &from_text).await)?;
    let (_, dest_exists, dest_is_contract) = agree(account_state(net, first, &to_text).await, account_state(net, second, &to_text).await)?;
    let price = agree(prices(net, first).await, prices(net, second).await)?;
    let (ra, rb) = (resources(net, first, &from_text).await?, resources(net, second, &from_text).await?);
    // 無料の帯域とステークした帯域は別の枠。合わせては使えない（どちらか一方が取引の長さ全体を賄うときだけ燃えない）。
    let resource = Resources { free_left: ra.free_left.min(rb.free_left), staked_left: ra.staked_left.min(rb.staked_left), energy_left: ra.energy_left.min(rb.energy_left) };

    // 契約の呼び出しか、TRX の送金か。署名前の取引の長さは、時刻と参照ブロックの値によらない（固定長の欄だけ）。
    let usdt_bytes = parse_address(USDT_CONTRACT)?;
    let (contract, fee_limit, energy) = if token.is_some() {
        verify_token(net, &from_text).await?;
        let have = agree(token_balance(net, first, &from).await, token_balance(net, second, &from).await)?;
        if u128::from(amount) > have { return Err("wallet_tron_insufficient_funds".into()); }
        let parameter = format!("{}{:064x}", pad_address(&to_bytes), amount);
        let energy_of = |value: &Value| value.get("energy_used").and_then(Value::as_u64).ok_or_else(|| "rpc_bad_response".to_owned());
        let a = energy_of(&constant_call(net, first, &from_text, "transfer(address,uint256)", &parameter).await?)?;
        let b = energy_of(&constant_call(net, second, &from_text, "transfer(address,uint256)", &parameter).await?)?;
        let energy = a.max(b);
        // 見積もりより少し余裕を持たせた上限（これ以上は燃えない）。
        let limit = energy_cap(energy, price.energy)?;
        (trigger_contract(&from, &usdt_bytes, &transfer_data(&to_bytes, amount)), Some(limit), energy)
    } else {
        (transfer_contract(&from, &to_bytes, amount), None, 0)
    };
    if token.is_some() && dest_is_contract { return Err("wallet_tron_recipient_is_contract".into()); }
    let started = std::time::Instant::now();
    let sample = raw_data(0, &[0u8; 32], now_ms, now_ms + EXPIRY_MS, &contract, fee_limit);
    // 署名つき取引: raw_data の欄（印・長さ・本体）＋ 署名の欄（印・長さ・65バイト）。
    let raw_len = (sample.len() + 1 + len_of_varint(sample.len() as u64) + 2 + 65) as u64 + RESULT_PAD;
    let creates_account = token.is_none() && !dest_exists;
    // 口座を作る TRX の送金は、無料の帯域を使えない。ステーク分が賄えなければ作成手数料が燃える。
    let bandwidth_burn = if creates_account {
        if resource.staked_left >= raw_len { 0 } else { price.create_account }
    } else if resource.free_left.max(resource.staked_left) >= raw_len { 0 } else { raw_len.checked_mul(price.bandwidth).ok_or("wallet_params_invalid")? };
    let energy_burn = match fee_limit {
        Some(_) => energy.saturating_sub(resource.energy_left).checked_mul(price.energy).ok_or("wallet_params_invalid")?,
        None => 0,
    };
    let activation = if creates_account { price.new_account } else { 0 };
    let plan = Plan { raw_len, bandwidth_burn, energy, energy_burn, fee_limit, activation };
    let worst = plan.bandwidth_burn + fee_limit.unwrap_or(0) + plan.activation;
    if worst > MAX_BURN_SUN { return Err("wallet_tron_fee_too_high".into()); }
    let needed = if token.is_none() { amount.checked_add(worst).ok_or("wallet_params_invalid")? } else { worst };
    if balance < needed { return Err("wallet_tron_insufficient_funds".into()); }

    let symbol = if token.is_some() { "USDT" } else { "TRX" };
    let mut extra = vec![format!("帯域: 約 {} バイト（足りなければ燃える: {} TRX）", plan.raw_len, format_units(u128::from(plan.bandwidth_burn), TRX_DECIMALS))];
    if token.is_some() {
        extra.push(format!("エネルギー: 約 {}（足りない分で燃える最大: {} TRX）", plan.energy, format_units(u128::from(fee_limit.unwrap_or(0)), TRX_DECIMALS)));
        extra.push(format!("トークン契約: {USDT_CONTRACT}"));
    }
    if plan.activation > 0 { extra.push(format!("宛先は未使用のアドレスです。作成に {} TRX が燃えます", format_units(u128::from(plan.activation), TRX_DECIMALS))); }
    let (summary, detail) = dialog_text(
        &format!("{symbol}を送ります"), "Tron", true, &to_text,
        &format!("{} {symbol}", format_units(u128::from(amount), TOKEN_DECIMALS)),
        &format!("燃える TRX は最大 {}（帯域・エネルギーが足りない分だけ）", format_units(u128::from(worst), TRX_DECIMALS)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    // 承認のあとで、いまの参照ブロックと、窓を開いていた分だけ進めた時刻で組み直す。受取先・金額・燃える上限は、窓に出したものと
    // 1バイトも違わないことを確かめてから署名する。
    let (number, id) = reference_block(net).await?;
    let fresh_ms = now_ms.saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    let rebuilt = if token.is_some() { trigger_contract(&from, &usdt_bytes, &transfer_data(&to_bytes, amount)) } else { transfer_contract(&from, &to_bytes, amount) };
    let rebuilt_limit = if token.is_some() { Some(energy_cap(energy, price.energy)?) } else { None };
    if rebuilt != contract || rebuilt_limit != fee_limit { return Err("wallet_tron_changed_after_approval".into()); }
    let raw = raw_data(number, &id, fresh_ms, fresh_ms + EXPIRY_MS, &contract, fee_limit);
    let (txid, tx) = signed_transaction(&raw, &key)?;
    broadcast(net, &tx, &txid).await?;
    Ok(json!({ "txid": txid }))
}

fn energy_cap(energy: u64, price: u64) -> Result<u64, String> {
    energy.checked_mul(price).and_then(|v| v.checked_mul(12)).map(|v| v / 10).ok_or_else(|| "wallet_params_invalid".to_owned())
}

fn len_of_varint(value: u64) -> usize { let mut out = Vec::new(); varint(value, &mut out); out.len() }


#[cfg(test)]
mod wallet_tron_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }
    fn unhex(text: &str) -> Vec<u8> { decode_hex(text).unwrap() }

    /// 秘密鍵 1 の Tron アドレスは公開されている（EVM の 0x7E5F…5Bdf と同じ20バイト）。
    #[test]
    fn wallet_tron_address_vectors() {
        let mut one = [0u8; 32];
        one[31] = 1;
        let key = SigningKey::from_slice(&one).unwrap();
        assert_eq!(encode_address(&address_bytes(&key)), "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC");
        assert_eq!(hex(&address_bytes(&key)), "417e5f4552091a69125d5dfcb7b8c2659029395bdf");
        // USDT の契約アドレス（TronScan に公開されている16進と一致）。
        assert_eq!(hex(&parse_address(USDT_CONTRACT).unwrap()), "41a614f803b6fd780986a42c78ec9c7f77e6ded13c");
    }

    #[test]
    fn wallet_tron_refuses_every_other_chains_address() {
        for other in [
            "1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu", "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf", "DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L", "ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z",
            "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
            "GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ6", "EQDtFpEwcFAEcRe5mLVh2N6C0x-_hJEM7W61_JLnSF74p4q2",
            "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "", "T", "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC1",
            // 末尾を1文字変えるとチェックサムが合わない。
            "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HD",
        ] { assert!(parse_address(other).is_err(), "{other}"); }
        // 20バイトの長さと先頭0x41を保ち、チェックサムだけ正しい別の版（0x42）も断る。
        let mut wrong = [0x42u8; 21];
        wrong[1..].copy_from_slice(&[7u8; 20]);
        assert!(parse_address(&bitcoin::base58::encode_check(&wrong)).is_err());
    }

    #[test]
    fn wallet_tron_derivation_matches_full_path_derivation() {
        // BIP-44 m/44'/195'/0'/0/0。公開された「abandon…about」の Tron の値は見つからなかったので、別の経路（DerivationPath 一括）と突き合わせる。
        let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
        let seed = mnemonic.to_seed("");
        let secp = Secp256k1::new();
        let master = Xpriv::new_master(bitcoin::Network::Bitcoin, &seed).unwrap();
        let child = master.derive_priv(&secp, &"m/44'/195'/0'/0/0".parse::<DerivationPath>().unwrap()).unwrap();
        assert_eq!(derive(&seed).unwrap().to_bytes().as_slice(), &child.private_key.secret_bytes());
    }

    /// TronGrid の createtransaction / triggersmartcontract が返した実物の raw_data_hex（2026-12-07 に取得）を、同じ入力から再現する。
    #[test]
    fn wallet_tron_raw_data_matches_node_built_transactions() {
        let from = parse_address("TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC").unwrap();
        let to = parse_address("TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7").unwrap();
        let mut hash = [0u8; 32];
        hash[8..16].copy_from_slice(&unhex("54621c432c18f41f"));
        // ref_block_bytes 0x9830。timestamp と期限（expiration）は、ノードが返した値をそのまま使う。
        let number = 0x9830u64;
        let trx = raw_data(number, &hash, 1_796_605_468_254, 1_796_605_527_000, &transfer_contract(&from, &to, 1_234_567), None);
        let want = "0a029830220854621c432c18f41f40d887a3f0a4345a67080112630a2d747970652e676f6f676c65617069732e636f6d2f70726f746f636f6c2e5472616e73666572436f6e747261637412320a15417e5f4552091a69125d5dfcb7b8c2659029395bdf12154174472e7d35395a6b5add427eecb7f4b62ad2b0711887ad4b70debc9ff0a434";
        assert_eq!(hex(&trx), want);
        let trc = raw_data(number, &hash, 1_796_605_469_704, 1_796_605_527_000, &trigger_contract(&from, &parse_address(USDT_CONTRACT).unwrap(), &transfer_data(&to, 5_000_000)), Some(50_000_000));
        let want = "0a029830220854621c432c18f41f40d887a3f0a4345aae01081f12a9010a31747970652e676f6f676c65617069732e636f6d2f70726f746f636f6c2e54726967676572536d617274436f6e747261637412740a15417e5f4552091a69125d5dfcb7b8c2659029395bdf121541a614f803b6fd780986a42c78ec9c7f77e6ded13c2244a9059cbb00000000000000000000000074472e7d35395a6b5add427eecb7f4b62ad2b07100000000000000000000000000000000000000000000000000000000004c4b407088c89ff0a434900180e1eb17";
        assert_eq!(hex(&trc), want);
        // txID は raw_data の SHA-256（ノードが返した txID と一致）。
        assert_eq!(hex(&Sha256::digest(unhex("0a029830220854621c432c18f41f40d887a3f0a4345a67080112630a2d747970652e676f6f676c65617069732e636f6d2f70726f746f636f6c2e5472616e73666572436f6e747261637412320a15417e5f4552091a69125d5dfcb7b8c2659029395bdf12154174472e7d35395a6b5add427eecb7f4b62ad2b0711887ad4b70debc9ff0a434"))), "ccd571e979e7acf660e21d0bc33bd0d01d4aa6e77892545c4629cf4ab1aaca14");
    }

    #[test]
    fn wallet_tron_signature_recovers_to_the_signer() {
        let mut one = [0u8; 32];
        one[31] = 1;
        let key = SigningKey::from_slice(&one).unwrap();
        let raw = unhex("0a029830220854621c432c18f41f40d887a3f0a4345a67080112630a2d747970652e676f6f676c65617069732e636f6d2f70726f746f636f6c2e5472616e73666572436f6e747261637412320a15417e5f4552091a69125d5dfcb7b8c2659029395bdf12154174472e7d35395a6b5add427eecb7f4b62ad2b0711887ad4b70debc9ff0a434");
        let (txid, tx) = signed_transaction(&raw, &key).unwrap();
        assert_eq!(txid, "ccd571e979e7acf660e21d0bc33bd0d01d4aa6e77892545c4629cf4ab1aaca14");
        // tx = field1(raw) field2(sig 65)
        assert_eq!(tx[0], 0x0a);
        let sig = &tx[tx.len() - 65..];
        let signature = k256::ecdsa::Signature::from_slice(&sig[..64]).unwrap();
        let recovery = k256::ecdsa::RecoveryId::from_byte(sig[64]).unwrap();
        let recovered = k256::ecdsa::VerifyingKey::recover_from_prehash(&unhex(&txid), &signature, recovery).unwrap();
        assert_eq!(&recovered, key.verifying_key());
    }

    // --------------------------------------------- 窓口の台本（実通信なし）

    struct Script { calls: Mutex<Vec<(String, Value)>>, broadcasts: Mutex<Vec<String>>, dest_exists: bool, free_bandwidth: u64, energy_used: u64, usdt: u64, trx: u64, skew: bool }
    impl Script {
        fn new() -> Self { Script { calls: Mutex::new(Vec::new()), broadcasts: Mutex::new(Vec::new()), dest_exists: true, free_bandwidth: 600, energy_used: 64_285, usdt: 5_000_000, trx: 50_000_000, skew: false } }
    }
    impl Net for Script {
        async fn get_json(&self, url: &str) -> Result<Value, String> {
            assert!(url.ends_with("/wallet/getchainparameters"), "{url}");
            Ok(json!({"chainParameter": [{"key": "getTransactionFee", "value": 1000}, {"key": "getEnergyFee", "value": 100}, {"key": "getCreateNewAccountFeeInSystemContract", "value": 1_000_000}, {"key": "getCreateAccountFee", "value": 100_000}]}))
        }
        async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
            self.calls.lock().unwrap().push((url.to_owned(), body.clone()));
            let path = url.rsplit('/').next().unwrap();
            Ok(match path {
                "getaccount" => {
                    let owner = body["address"].as_str().unwrap();
                    // 送り主（試験語から導いた口座）と宛先を区別する。
                    if owner == me() {
                        json!({"address": owner, "balance": self.trx + u64::from(self.skew && url.contains("publicnode"))})
                    } else if self.dest_exists { json!({"address": owner, "balance": 1}) } else { json!({}) }
                }
                "getaccountresource" => json!({"freeNetLimit": 600, "freeNetUsed": 600 - self.free_bandwidth.min(600)}),
                "triggerconstantcontract" => {
                    let function = body["function_selector"].as_str().unwrap();
                    match function {
                        "balanceOf(address)" => json!({"result": {"result": true}, "constant_result": [format!("{:064x}", self.usdt)]}),
                        "decimals()" => json!({"result": {"result": true}, "constant_result": [format!("{:064x}", 6)]}),
                        "symbol()" => json!({"result": {"result": true}, "constant_result": [format!("{:064x}{:064x}5553445400000000000000000000000000000000000000000000000000000000", 32, 4)]}),
                        "transfer(address,uint256)" => json!({"result": {"result": true}, "energy_used": self.energy_used, "constant_result": [format!("{:064x}", 1)]}),
                        _ => panic!("{function}"),
                    }
                }
                "getnowblock" | "getblockbynum" => json!({"blockID": format!("{}{}", "0".repeat(48), "aabbccdd11223344"), "block_header": {"raw_data": {"number": 0x9830u64}}}),
                "broadcasthex" => {
                    let tx = body["transaction"].as_str().unwrap().to_owned();
                    self.broadcasts.lock().unwrap().push(tx.clone());
                    let raw = unhex(&tx);
                    // field1 の長さ（1〜2バイトの varint）を読む。
                    let (len, skip) = if raw[1] & 0x80 != 0 { ((usize::from(raw[1] & 0x7f)) | usize::from(raw[2]) << 7, 3) } else { (usize::from(raw[1]), 2) };
                    json!({"result": true, "txid": hex(&Sha256::digest(&raw[skip..skip + len]))})
                }
                other => panic!("unexpected {other}"),
            })
        }
        async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { unreachable!() }
    }

    fn me() -> String {
        let seed = seed_bytes(&MemStore::with(TEST_WORDS_12)).unwrap();
        encode_address(&address_bytes(&derive(&seed.0).unwrap()))
    }

    #[test]
    fn wallet_tron_trx_send_shows_burn_and_broadcasts_to_both() {
        let net = Script::new();
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        let out = block_on(send(&net, &yes, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", None, "1234567", 1_796_605_468_254)).unwrap();
        let broadcasts = net.broadcasts.lock().unwrap();
        assert_eq!(broadcasts.len(), 2);
        assert_eq!(broadcasts[0], broadcasts[1]);
        let raw = unhex(&broadcasts[0]);
        let (len, skip) = if raw[1] & 0x80 != 0 { ((usize::from(raw[1] & 0x7f)) | usize::from(raw[2]) << 7, 3) } else { (usize::from(raw[1]), 2) };
        assert_eq!(out["txid"], hex(&Sha256::digest(&raw[skip..skip + len])));
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: Tron") && detail.contains("金額: 1.234567 TRX") && detail.contains("本物のお金が動きます"), "{detail}");
        assert!(detail.contains("燃える TRX は最大 0（"), "無料の帯域で足りる: {detail}");
    }

    #[test]
    fn wallet_tron_burn_is_shown_when_bandwidth_is_short_and_the_destination_is_new() {
        let mut net = Script::new();
        net.free_bandwidth = 0;
        net.dest_exists = false;
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        // 未使用の宛先として、導出した鍵と別の実在アドレスを使う。
        let _ = block_on(send(&net, &yes, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", None, "1000000", 1_796_605_468_254));
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("宛先は未使用のアドレスです。作成に 1 TRX が燃えます"), "{detail}");
        assert!(detail.contains("帯域: 約") && !detail.contains("燃える TRX は最大 0（"), "{detail}");
    }

    #[test]
    fn wallet_tron_usdt_send_shows_energy_and_checks_the_token_balance() {
        let net = Script::new();
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        block_on(send(&net, &yes, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", Some("USDT"), "5000000", 1_796_605_468_254)).unwrap();
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("金額: 5 USDT") && detail.contains(&format!("トークン契約: {USDT_CONTRACT}")), "{detail}");
        assert!(detail.contains("エネルギー: 約 64285（足りない分で燃える最大: 7.7142 TRX）"), "{detail}");
        let tx = unhex(&net.broadcasts.lock().unwrap()[0]);
        assert!(tx.windows(4).any(|w| w == [0xa9, 0x05, 0x9c, 0xbb]), "transfer(address,uint256)");
        // 持っている USDT より多くは送れない。
        let no = Answer::yes();
        let err = block_on(send(&net, &no, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", Some("USDT"), "5000001", 1_796_605_468_254)).unwrap_err();
        assert_eq!(err, "wallet_tron_insufficient_funds");
        assert_eq!(no.asked(), 0);
        assert_eq!(block_on(send(&net, &no, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", Some("USDC"), "1", 0)).unwrap_err(), "wallet_tron_token_unknown");
    }

    #[test]
    fn wallet_tron_declined_signs_and_sends_nothing_and_providers_must_agree() {
        let net = Script::new();
        let no = Answer::no();
        let store = MemStore::with(TEST_WORDS_12);
        assert_eq!(block_on(send(&net, &no, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", None, "1234567", 1)).unwrap_err(), "wallet_declined");
        assert!(net.broadcasts.lock().unwrap().is_empty());
        let mut skewed = Script::new();
        skewed.skew = true;
        let yes = Answer::yes();
        assert_eq!(block_on(send(&skewed, &yes, &store, "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7", None, "1", 1)).unwrap_err(), "wallet_providers_disagree");
        assert_eq!(yes.asked(), 0);
        // 自分宛て・0・ほかのチェーンのアドレスは、通信の前に断る。
        for (to, amount) in [(me(), "1"), ("TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7".to_owned(), "0"), ("bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu".to_owned(), "1")] {
            let fresh = Script::new();
            assert!(block_on(send(&fresh, &Answer::yes(), &store, &to, None, amount, 1)).is_err());
            assert!(fresh.calls.lock().unwrap().is_empty() || to == me());
        }
    }
}

#[cfg(test)]
#[path = "wallet_t2_review_tests.rs"]
mod wallet_t2_review_tests;
