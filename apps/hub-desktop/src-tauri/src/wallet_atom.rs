//! 端末ウォレットの Cosmos Hub（ATOM の送受信）。
//! 仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段3。鍵は BIP-44 の m/44'/118'/0'/0/0（secp256k1）、住所は bech32「cosmos」。
//! 取引は protobuf を自前で組み、署名は SIGN_MODE_DIRECT（amino は使わない）。メッセージは bank の MsgSend だけ。
//! 読み取りは公開の REST 2 系統（publicnode・Polkachu）で照合し、ガスは両方の試算の大きいほうを使う。

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv};
use bitcoin::bech32;
use bitcoin::hashes::{hash160, Hash};
use bitcoin::secp256k1::Secp256k1;
use k256::ecdsa::signature::Signer;
use k256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, Net};
use crate::wallet_seed::{seed_bytes, SeedStore};

const BASES: [&str; 2] = ["https://cosmos-rest.publicnode.com", "https://cosmos-api.polkachu.com"];
const CHAIN_ID: &str = "cosmoshub-4";
const HRP: &str = "cosmos";
const DENOM: &str = "uatom";
const DECIMALS: u32 = 6;
const MAX_MEMO_BYTES: usize = 256;
/// ガスの単価（uatom）。分子/分母で持つ。ハブの検証人の多くが求める下限より上。
const GAS_PRICE_NUM: u128 = 5;
const GAS_PRICE_DEN: u128 = 1000;
const MAX_GAS: u64 = 500_000;
/// 手数料の上限（uatom）。これを超える見積もりは送らない。
const MAX_FEE: u128 = 50_000;

// ------------------------------------------------------------------ 鍵とアドレス

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secp = Secp256k1::new();
    let fail = || "wallet_derive_failed".to_owned();
    let mut master = Xpriv::new_master(bitcoin::Network::Bitcoin, seed).map_err(|_| fail())?;
    let path: DerivationPath = [44, 118, 0].iter().map(|n| ChildNumber::from_hardened_idx(*n).map_err(|_| fail()))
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

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

fn public_bytes(key: &SigningKey) -> Vec<u8> { key.verifying_key().to_encoded_point(true).as_bytes().to_vec() }

fn address_of(public: &[u8]) -> String {
    let hash = hash160::Hash::hash(public).to_byte_array();
    let hrp = bech32::Hrp::parse_unchecked(HRP);
    bech32::encode::<bech32::Bech32>(hrp, &hash).unwrap_or_default()
}

/// Cosmos Hub の住所だけを受ける（bech32、接頭辞 cosmos、20バイト）。ほかの接頭辞（osmo…、他のチェーン）は断る。
fn parse_address(text: &str) -> Result<String, String> {
    let bad = || "wallet_address_invalid".to_owned();
    // 大文字と小文字が混ざった表記は断る。
    if text != text.to_lowercase() { return Err(bad()); }
    let (hrp, data) = bech32::decode(text).map_err(|_| bad())?;
    if hrp.as_str() != HRP || data.len() != 20 { return Err(bad()); }
    // Cosmos SDK は Bech32 だけ。Bech32m の検査和は断る。
    if bech32::encode::<bech32::Bech32>(hrp, &data).map_err(|_| bad())? != text { return Err(bad()); }
    Ok(text.to_owned())
}

// ------------------------------------------------------------------ protobuf

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 { out.push((value as u8) | 0x80); value >>= 7; }
    out.push(value as u8);
}
fn field_varint(number: u32, value: u64, out: &mut Vec<u8>) { varint(u64::from(number) << 3, out); varint(value, out); }
fn field_bytes(number: u32, bytes: &[u8], out: &mut Vec<u8>) { varint(u64::from(number) << 3 | 2, out); varint(bytes.len() as u64, out); out.extend(bytes); }

fn coin(amount: u128) -> Vec<u8> {
    let mut out = Vec::new();
    field_bytes(1, DENOM.as_bytes(), &mut out);
    field_bytes(2, amount.to_string().as_bytes(), &mut out);
    out
}

fn tx_body(from: &str, to: &str, amount: u128, memo: &str) -> Vec<u8> {
    let mut send = Vec::new();
    field_bytes(1, from.as_bytes(), &mut send);
    field_bytes(2, to.as_bytes(), &mut send);
    field_bytes(3, &coin(amount), &mut send);
    let mut any = Vec::new();
    field_bytes(1, b"/cosmos.bank.v1beta1.MsgSend", &mut any);
    field_bytes(2, &send, &mut any);
    let mut body = Vec::new();
    field_bytes(1, &any, &mut body);
    if !memo.is_empty() { field_bytes(2, memo.as_bytes(), &mut body); }
    body
}

fn auth_info(public: &[u8], sequence: u64, gas_limit: u64, fee: u128) -> Vec<u8> {
    let mut pubkey = Vec::new();
    field_bytes(1, public, &mut pubkey);
    let mut any = Vec::new();
    field_bytes(1, b"/cosmos.crypto.secp256k1.PubKey", &mut any);
    field_bytes(2, &pubkey, &mut any);
    let mut single = Vec::new();
    field_varint(1, 1, &mut single); // SIGN_MODE_DIRECT
    let mut mode = Vec::new();
    field_bytes(1, &single, &mut mode);
    let mut signer = Vec::new();
    field_bytes(1, &any, &mut signer);
    field_bytes(2, &mode, &mut signer);
    if sequence > 0 { field_varint(3, sequence, &mut signer); }
    let mut fee_msg = Vec::new();
    if fee > 0 { field_bytes(1, &coin(fee), &mut fee_msg); }
    field_varint(2, gas_limit, &mut fee_msg);
    let mut out = Vec::new();
    field_bytes(1, &signer, &mut out);
    field_bytes(2, &fee_msg, &mut out);
    out
}

fn sign_doc(body: &[u8], auth: &[u8], account_number: u64) -> Vec<u8> {
    let mut out = Vec::new();
    field_bytes(1, body, &mut out);
    field_bytes(2, auth, &mut out);
    field_bytes(3, CHAIN_ID.as_bytes(), &mut out);
    if account_number > 0 { field_varint(4, account_number, &mut out); }
    out
}

fn tx_raw(body: &[u8], auth: &[u8], signature: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    field_bytes(1, body, &mut out);
    field_bytes(2, auth, &mut out);
    field_bytes(3, signature, &mut out);
    out
}

/// 署名は SignDoc の SHA-256 に対する secp256k1（低い S、64バイトの r||s）。
fn sign_tx(key: &SigningKey, body: &[u8], auth: &[u8], account_number: u64) -> Vec<u8> {
    let signature: Signature = key.sign(&sign_doc(body, auth, account_number));
    signature.normalize_s().unwrap_or(signature).to_bytes().to_vec()
}

fn tx_hash(raw: &[u8]) -> String { Sha256::digest(raw).iter().map(|b| format!("{:02X}", b)).collect() }

// ------------------------------------------------------------------ 読み取り

#[derive(Debug, PartialEq, Clone)]
struct AccountInfo { number: u64, sequence: u64 }

fn u64_of(value: &Value) -> Result<u64, String> {
    value.as_str().and_then(|s| s.parse().ok()).or_else(|| value.as_u64()).ok_or_else(|| "rpc_bad_response".to_owned())
}

async fn account_info<N: Net>(net: &N, base: &str, address: &str) -> Result<Option<AccountInfo>, String> {
    match net.get_json(&format!("{base}/cosmos/auth/v1beta1/accounts/{address}")).await {
        Err(e) if e.starts_with("rpc_status_404") || e.starts_with("rpc_status_400") && e.contains("not found") => Ok(None),
        Err(e) => Err(e),
        Ok(reply) => {
            let account = &reply["account"];
            // 通常の口座だけ。ベスティング口座などは、使える額の計算が違うので断る。
            if account["@type"] != json!("/cosmos.auth.v1beta1.BaseAccount") { return Err("wallet_atom_account_unsupported".into()); }
            Ok(Some(AccountInfo { number: u64_of(&account["account_number"])?, sequence: u64_of(&account["sequence"])? }))
        }
    }
}

async fn amount_of<N: Net>(net: &N, base: &str, address: &str) -> Result<u128, String> {
    let reply = net.get_json(&format!("{base}/cosmos/bank/v1beta1/balances/{address}/by_denom?denom={DENOM}")).await?;
    reply["balance"]["amount"].as_str().and_then(|s| s.parse().ok()).ok_or_else(|| "rpc_bad_response".to_owned())
}

async fn network_of<N: Net>(net: &N, base: &str) -> Result<String, String> {
    let reply = net.get_json(&format!("{base}/cosmos/base/tendermint/v1beta1/node_info")).await?;
    reply["default_node_info"]["network"].as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
}

async fn simulate<N: Net>(net: &N, base: &str, raw: &[u8]) -> Result<u64, String> {
    let reply = net.post_json(&format!("{base}/cosmos/tx/v1beta1/simulate"), &json!({"tx_bytes": B64.encode(raw)})).await?;
    u64_of(&reply["gas_info"]["gas_used"])
}

async fn broadcast<N: Net>(net: &N, raw: &[u8], expected: &str) -> Result<(), String> {
    let mut accepted = false;
    let mut last = "rpc_unreachable".to_owned();
    for base in BASES {
        match net.post_json(&format!("{base}/cosmos/tx/v1beta1/txs"), &json!({"tx_bytes": B64.encode(raw), "mode": "BROADCAST_MODE_SYNC"})).await {
            Ok(v) => {
                let response = &v["tx_response"];
                if response["code"].as_u64() == Some(0) && response["txhash"].as_str().map(str::to_uppercase).as_deref() == Some(expected) { accepted = true; }
                else { last = format!("rpc:code {}", response["code"]); }
            }
            Err(e) => last = e,
        }
    }
    if accepted { Ok(()) } else { Err(last) }
}

// ------------------------------------------------------------------ 公開の入口

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    with_key(store, |key| Ok(json!({ "address": address_of(&public_bytes(key)) })))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let address = with_key(store, |key| Ok(address_of(&public_bytes(key))))?;
    let [first, second] = BASES;
    let a = amount_of(net, first, &address).await;
    let b = amount_of(net, second, &address).await;
    Ok(json!({ "atom": agree(a, b)?.to_string() }))
}

fn parse_memo(text: Option<&str>) -> Result<String, String> {
    match text.map(str::trim) {
        None | Some("") => Ok(String::new()),
        Some(t) if t.len() <= MAX_MEMO_BYTES && !t.chars().any(|c| c.is_control() || crate::wallet_confirm::is_format_char(c)) => Ok(t.to_owned()),
        _ => Err("wallet_params_invalid".into()),
    }
}

/// 送金。`amount` は uatom（1e-6 ATOM）の整数。`memo` は 256 バイトまで（取引所への入金で要ることがある）。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, amount: &str, memo: Option<&str>) -> Result<Value, String> {
    let to = parse_address(to)?;
    let amount = amount.parse::<u128>().ok().filter(|v| *v > 0 && v.to_string() == amount && *v < (1u128 << 100)).ok_or("wallet_params_invalid")?;
    let memo = parse_memo(memo)?;
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let public = public_bytes(&key);
    let from = address_of(&public);
    if from == to { return Err("wallet_params_invalid".into()); }
    let [first, second] = BASES;
    if network_of(net, first).await? != CHAIN_ID || network_of(net, second).await? != CHAIN_ID { return Err("wallet_network_mismatch".into()); }
    let info = agree(account_info(net, first, &from).await, account_info(net, second, &from).await)?.ok_or("wallet_atom_insufficient_funds")?;
    let have = agree(amount_of(net, first, &from).await, amount_of(net, second, &from).await)?;

    let body = tx_body(&from, &to, amount, &memo);
    // 試算（署名は 0 で埋める）。ガスは両方の大きいほうに 4 割の余裕。
    let trial = tx_raw(&body, &auth_info(&public, info.sequence, MAX_GAS, 0), &[0u8; 64]);
    let used = simulate(net, first, &trial).await?.max(simulate(net, second, &trial).await?);
    // 試算が上限を超える（または桁あふれする）ときは、切り詰めずに断る。ガスが足りない取引は手数料だけ失う。
    let gas_limit = used.checked_mul(14).map(|v| v / 10).filter(|v| (1..=MAX_GAS).contains(v)).ok_or("wallet_atom_gas_too_high")?;
    let fee = (u128::from(gas_limit) * GAS_PRICE_NUM).div_ceil(GAS_PRICE_DEN);
    if fee > MAX_FEE { return Err("wallet_atom_fee_too_high".into()); }
    if have < amount.saturating_add(fee) { return Err("wallet_atom_insufficient_funds".into()); }

    let mut extra = Vec::new();
    if !memo.is_empty() { extra.push(format!("メモ: {memo}")); }
    let (summary, detail) = dialog_text("ATOMを送ります", "Cosmos Hub", true, &to, &format!("{} ATOM", format_units(amount, DECIMALS)), &format!("{} ATOM（ガス上限 {gas_limit}）", format_units(fee, DECIMALS)), &extra);
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    // 確認のあいだに順番号が進んでいないか、もう一度読む。
    let again = agree(account_info(net, first, &from).await, account_info(net, second, &from).await)?.ok_or("wallet_atom_insufficient_funds")?;
    let auth = auth_info(&public, again.sequence, gas_limit, fee);
    let signature = sign_tx(&key, &body, &auth, again.number);
    let raw = tx_raw(&body, &auth, &signature);
    let hash = tx_hash(&raw);
    broadcast(net, &raw, &hash).await?;
    Ok(json!({ "txid": hash }))
}

#[cfg(test)]
mod wallet_atom_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use k256::ecdsa::signature::Verifier;
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }

    /// 小さな protobuf の読み手（試験用）。
    fn read_varint(b: &[u8], i: &mut usize) -> u64 { let (mut n, mut s) = (0u64, 0); loop { let x = b[*i]; *i += 1; n |= u64::from(x & 127) << s; s += 7; if x < 128 { return n; } } }
    fn fields(b: &[u8]) -> Vec<(u64, Vec<u8>, u64)> {
        let (mut i, mut out) = (0, Vec::new());
        while i < b.len() {
            let key = read_varint(b, &mut i);
            if key & 7 == 0 { let v = read_varint(b, &mut i); out.push((key >> 3, Vec::new(), v)); }
            else { let l = read_varint(b, &mut i) as usize; out.push((key >> 3, b[i..i + l].to_vec(), 0)); i += l; }
        }
        out
    }
    fn get(f: &[(u64, Vec<u8>, u64)], n: u64) -> Vec<u8> { f.iter().find(|x| x.0 == n).unwrap().1.clone() }

    /// メインネット（cosmoshub-4、高さ 34211861）の実物の MsgSend。送り主の口座番号は 1230308。
    const REAL_TX: &str = "CqkBCpQBChwvY29zbW9zLmJhbmsudjFiZXRhMS5Nc2dTZW5kEnQKLWNvc21vczEwMnBjbmpxc3B5cmZwbGhkY2Nyejh1c2c1cWh4anh2NWEwcTlkeBItY29zbW9zMW0zOTVkcXRlazV5bWpleWRmeGM1cmprN3AzbjR1YWVqN2F3M2Z6GhQKBXVhdG9tEgsyMDAwMDAwMDAwMBIQYzc2MGVlYTZlNjNkNjk2MRJoClEKRgofL2Nvc21vcy5jcnlwdG8uc2VjcDI1NmsxLlB1YktleRIjCiED68dayr5apP0z2wmagnI5fTYIymSSdx2iw41WiN/MqG8SBAoCCAEYuwsSEwoNCgV1YXRvbRIENjAwMBDAmgwaQG00hYs/MbIipcWdARe0J7v5gSdDkcPfVA2bZe7T0YBWST+M8ezECDkhUOH3yIdVE+Vu/KIEYC0E/UaiPqAJSnU=";

    #[test]
    fn wallet_atom_rebuilds_a_real_mainnet_msgsend_and_verifies_its_signature() {
        let raw = B64.decode(REAL_TX).unwrap();
        assert_eq!(tx_hash(&raw), "B85A2C4508FC999E67D38FB350C0E9CBE0F600C7184D8918A1790082EDE70052");
        let top = fields(&raw);
        let (body, auth, signature) = (get(&top, 1), get(&top, 2), get(&top, 3));
        // 本文: MsgSend の 3 つの欄とメモ。
        let body_fields = fields(&body);
        let any = fields(&get(&body_fields, 1));
        assert_eq!(get(&any, 1), b"/cosmos.bank.v1beta1.MsgSend");
        let send = fields(&get(&any, 2));
        let (from, to) = (String::from_utf8(get(&send, 1)).unwrap(), String::from_utf8(get(&send, 2)).unwrap());
        let coin_fields = fields(&get(&send, 3));
        assert_eq!(get(&coin_fields, 1), DENOM.as_bytes());
        let amount: u128 = String::from_utf8(get(&coin_fields, 2)).unwrap().parse().unwrap();
        let memo = body_fields.iter().find(|f| f.0 == 2).map(|f| String::from_utf8(f.1.clone()).unwrap()).unwrap_or_default();
        assert_eq!(from, "cosmos102pcnjqspyrfplhdccrz8usg5qhxjxv5a0q9dx");
        assert_eq!(tx_body(&from, &to, amount, &memo), body, "本文の組み直しが一致する");
        // 認証情報: 公開鍵・順番号・ガス・手数料。
        let auth_fields = fields(&auth);
        let signer = fields(&get(&auth_fields, 1));
        let public = get(&fields(&get(&signer, 1)), 2);
        let public = get(&fields(&public), 1);
        let sequence = signer.iter().find(|f| f.0 == 3).map_or(0, |f| f.2);
        let fee_fields = fields(&get(&auth_fields, 2));
        let gas = fee_fields.iter().find(|f| f.0 == 2).unwrap().2;
        let fee_coin = fields(&get(&fee_fields, 1));
        assert_eq!(get(&fee_coin, 1), DENOM.as_bytes());
        let fee: u128 = String::from_utf8(get(&fee_coin, 2)).unwrap().parse().unwrap();
        assert_eq!(address_of(&public), from, "公開鍵から住所が出る");
        assert_eq!(auth_info(&public, sequence, gas, fee), auth, "認証情報の組み直しが一致する");
        // 署名の検証（SignDoc の SHA-256）。
        let verifying = k256::ecdsa::VerifyingKey::from_sec1_bytes(&public).unwrap();
        let sig = Signature::from_slice(&signature).unwrap();
        verifying.verify(&sign_doc(&body, &auth, 1_230_308), &sig).unwrap();
        assert!(sig.normalize_s().is_none(), "低い S");
        assert_eq!(tx_raw(&body, &auth, &signature), raw);
    }

    #[test]
    fn wallet_atom_address_vector_and_refusals() {
        // BIP-39「abandon…about」の m/44'/118'/0'/0/0。
        let store = MemStore::with(TEST_WORDS_12);
        let seed = seed_bytes(&store).unwrap();
        assert_eq!(address_of(&public_bytes(&derive(&seed.0).unwrap())), "cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4");
        assert!(parse_address("cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4").is_ok());
        for other in [
            "osmo19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal4", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu", "ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z",
            "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh", "", "cosmos1",
            "COSMOS19RL4CM2HMR8AFY4KLDPXZ3FKA4JGUQ0AUQDAL4", "cosmos19rl4cm2hmr8afy4kldpxz3fka4jguq0auqdal5",
            "cosmosvaloper1sjllsnramtg3ewxqwwrwjxfgc4n4ef9u2lcnj0",
        ] { assert!(parse_address(other).is_err(), "{other}"); }
    }

    struct Script { sequence: String, number: String, balance: String, network: String, gas_a: u64, gas_b: u64, posts: Mutex<Vec<String>>, accepted: bool }
    impl Script {
        fn new() -> Self { Script { sequence: "7".into(), number: "99".into(), balance: "5000000".into(), network: CHAIN_ID.into(), gas_a: 80_000, gas_b: 82_000, posts: Mutex::new(Vec::new()), accepted: true } }
    }
    impl Net for Script {
        async fn get_json(&self, url: &str) -> Result<Value, String> {
            if url.contains("/cosmos/base/tendermint/v1beta1/node_info") { return Ok(json!({"default_node_info": {"network": self.network}})); }
            if url.contains("/cosmos/auth/v1beta1/accounts/") { return Ok(json!({"account": {"@type": "/cosmos.auth.v1beta1.BaseAccount", "account_number": self.number, "sequence": self.sequence}})); }
            if url.contains("/cosmos/bank/v1beta1/balances/") && url.ends_with("denom=uatom") { return Ok(json!({"balance": {"denom": "uatom", "amount": self.balance}})); }
            Err(format!("script_no_route:{url}"))
        }
        async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
            if url.ends_with("/simulate") { return Ok(json!({"gas_info": {"gas_used": (if url.contains("publicnode") { self.gas_a } else { self.gas_b }).to_string()}})); }
            let raw = B64.decode(body["tx_bytes"].as_str().unwrap()).unwrap();
            self.posts.lock().unwrap().push(body["tx_bytes"].as_str().unwrap().to_owned());
            Ok(json!({"tx_response": {"code": if self.accepted { 0 } else { 5 }, "txhash": tx_hash(&raw)}}))
        }
        async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { Err("unused".into()) }
    }

    #[test]
    fn wallet_atom_send_signs_direct_mode_and_broadcasts_to_both() {
        let net = Script::new();
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        let to = "cosmos1l3c3rxd6gdw2jkq7kye3rywme926ersxy5zn37";
        let out = block_on(send(&net, &yes, &store, to, "1500000", Some("tag 42"))).unwrap();
        let posts = net.posts.lock().unwrap();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0], posts[1]);
        let raw = B64.decode(&posts[0]).unwrap();
        assert_eq!(out["txid"], tx_hash(&raw));
        let top = fields(&raw);
        let (body, auth, signature) = (get(&top, 1), get(&top, 2), get(&top, 3));
        // 署名は本人の鍵で、口座番号 99 を含む SignDoc に対するもの。
        let store2 = MemStore::with(TEST_WORDS_12);
        let key = derive(&seed_bytes(&store2).unwrap().0).unwrap();
        key.verifying_key().verify(&sign_doc(&body, &auth, 99), &Signature::from_slice(&signature).unwrap()).unwrap();
        // ガスは大きいほうの試算（82,000）の 1.4 倍、手数料は 0.005 uatom/ガス。
        let fee_fields = fields(&get(&fields(&auth), 2));
        assert_eq!(fee_fields.iter().find(|f| f.0 == 2).unwrap().2, 114_800);
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: Cosmos Hub") && detail.contains("金額: 1.5 ATOM") && detail.contains("メモ: tag 42") && detail.contains("手数料: 0.000574 ATOM") && detail.contains("本物のお金が動きます"), "{detail}");
    }

    #[test]
    fn wallet_atom_refuses_bad_inputs_before_signing() {
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let ok = Script::new();
        let to = "cosmos1l3c3rxd6gdw2jkq7kye3rywme926ersxy5zn37";
        let run = |net: &Script, to: &str, amount: &str, memo: Option<&str>| block_on(send(net, &yes, &store, to, amount, memo)).unwrap_err();
        assert_eq!(run(&ok, "osmo1l3c3rxd6gdw2jkq7kye3rywme926ersxy5zn37", "1", None), "wallet_address_invalid");
        assert_eq!(run(&ok, to, "0", None), "wallet_params_invalid");
        assert_eq!(run(&ok, to, "1.5", None), "wallet_params_invalid");
        assert_eq!(run(&ok, to, "1", Some(&"x".repeat(257))), "wallet_params_invalid");
        let mut rich = Script::new();
        rich.balance = "100".into();
        assert_eq!(run(&rich, to, "100", None), "wallet_atom_insufficient_funds");
        let mut other_chain = Script::new();
        other_chain.network = "osmosis-1".into();
        assert_eq!(run(&other_chain, to, "1", None), "wallet_network_mismatch");
        assert_eq!(yes.asked(), 0);
        let mut declined = Script::new();
        declined.accepted = false;
        assert_eq!(block_on(send(&declined, &Answer::no(), &store, to, "1", None)).unwrap_err(), "wallet_declined");
        assert!(declined.posts.lock().unwrap().is_empty());
        assert!(block_on(send(&declined, &yes, &store, to, "1", None)).unwrap_err().starts_with("rpc:code"));
    }
}


#[cfg(test)]
#[path = "wallet_atom_review_tests.rs"]
mod wallet_atom_review_tests;
