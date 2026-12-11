//! 端末ウォレットの XRP Ledger（XRP の送受信だけ）。仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段2。
//! 鍵は24語から BIP-44（m/44'/144'/0'/0/0、secp256k1）で端末の中で導く。取引（バイナリ形式）は自前で組む。
//! 読み取りは公開の窓口2つ（XRPL Cluster・XRPL Labs）で照合し、食い違えば送らない。
//! 宛先の口座が RequireDest を立てているのにタグが無いときは送らない。DEX・オファー・経路付きの支払い・発行通貨は扱わない。

use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv};
use bitcoin::hashes::{hash160, Hash};
use bitcoin::secp256k1::Secp256k1;
use k256::ecdsa::SigningKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, json_rpc, parse_u64, Net};
use crate::wallet_seed::{seed_bytes, SeedStore};

const BASES: [&str; 2] = ["https://xrplcluster.com", "https://xrpl.ws"];
const DECIMALS: u32 = 6;
const MAX_DROPS: u64 = 100_000_000_000_000_000;
const MAX_FEE_DROPS: u64 = 100_000;
const LEDGER_WINDOW: u32 = 20;
const FULLY_CANONICAL: u32 = 0x8000_0000;
const LSF_REQUIRE_DEST_TAG: u64 = 0x0002_0000;
const LSF_DEPOSIT_AUTH: u64 = 0x0100_0000;
const RIPPLE_ALPHABET: &[u8; 58] = b"rpshnaf39wBUDNEGHJKLM4PQRST7VWXYZ2bcdeCg65jkm8oFqi1tuvAxyz";
const STD_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

// ------------------------------------------------------------------ 鍵とアドレス

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secp = Secp256k1::new();
    let fail = || "wallet_derive_failed".to_owned();
    let mut master = Xpriv::new_master(bitcoin::Network::Bitcoin, seed).map_err(|_| fail())?;
    let path: DerivationPath = [44, 144, 0].iter().map(|n| ChildNumber::from_hardened_idx(*n).map_err(|_| fail()))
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

fn public_key(key: &SigningKey) -> Vec<u8> { key.verifying_key().to_encoded_point(true).as_bytes().to_vec() }

fn account_id(public: &[u8]) -> [u8; 20] { hash160::Hash::hash(public).to_byte_array() }

fn translate(text: &str, from: &[u8; 58], to: &[u8; 58]) -> Option<String> {
    text.bytes().map(|b| from.iter().position(|x| *x == b).map(|i| to[i] as char)).collect()
}

fn encode_address(id: &[u8; 20]) -> String {
    let mut payload = vec![0u8];
    payload.extend_from_slice(id);
    translate(&bitcoin::base58::encode_check(&payload), STD_ALPHABET, RIPPLE_ALPHABET).unwrap_or_default()
}

/// XRP Ledger の普通のアドレス（r…）だけを受ける。X-address・ほかのチェーンのアドレスは断る。
fn parse_address(text: &str) -> Result<[u8; 20], String> {
    let bad = || "wallet_params_invalid".to_owned();
    let text = text.trim();
    if !text.starts_with('r') || !(25..=35).contains(&text.len()) { return Err(bad()); }
    let standard = translate(text, RIPPLE_ALPHABET, STD_ALPHABET).ok_or_else(bad)?;
    let bytes = bitcoin::base58::decode_check(&standard).map_err(|_| bad())?;
    if bytes.len() != 21 || bytes[0] != 0 { return Err(bad()); }
    bytes[1..].try_into().map_err(|_| bad())
}

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

// ------------------------------------------------------------------ 取引（バイナリ形式）

struct Payment {
    account: [u8; 20],
    destination: [u8; 20],
    drops: u64,
    fee: u64,
    sequence: u32,
    flags: Option<u32>,
    destination_tag: Option<u32>,
    last_ledger: Option<u32>,
    public: Vec<u8>,
    signature: Option<Vec<u8>>,
}

fn blob(bytes: &[u8], out: &mut Vec<u8>) {
    // 長さの前置き。192 以下は1バイト（鍵・署名の長さはこの範囲）。
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
}

impl Payment {
    /// フィールドの番号順（型の番号、次に欄の番号）。
    fn serialize(&self) -> Vec<u8> {
        let mut out = vec![0x12, 0x00, 0x00];
        if let Some(flags) = self.flags { out.push(0x22); out.extend(flags.to_be_bytes()); }
        out.push(0x24); out.extend(self.sequence.to_be_bytes());
        if let Some(tag) = self.destination_tag { out.push(0x2e); out.extend(tag.to_be_bytes()); }
        if let Some(ledger) = self.last_ledger { out.extend([0x20, 0x1b]); out.extend(ledger.to_be_bytes()); }
        out.push(0x61); out.extend((0x4000_0000_0000_0000u64 | self.drops).to_be_bytes());
        out.push(0x68); out.extend((0x4000_0000_0000_0000u64 | self.fee).to_be_bytes());
        out.push(0x73); blob(&self.public, &mut out);
        if let Some(signature) = &self.signature { out.push(0x74); blob(signature, &mut out); }
        out.extend([0x81, 0x14]); out.extend(self.account);
        out.extend([0x83, 0x14]); out.extend(self.destination);
        out
    }
}

fn sha512_half(prefix: [u8; 4], data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha512::new();
    hasher.update(prefix);
    hasher.update(data);
    hasher.finalize()[..32].try_into().unwrap_or([0; 32])
}

fn signing_hash(tx: &Payment) -> [u8; 32] { sha512_half([0x53, 0x54, 0x58, 0x00], &tx.serialize()) }
fn transaction_hash(blob: &[u8]) -> [u8; 32] { sha512_half([0x54, 0x58, 0x4e, 0x00], blob) }

fn hex_upper(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02X}")).collect() }

fn sign_payment(mut tx: Payment, key: &SigningKey) -> Result<(String, Vec<u8>), String> {
    let (signature, _) = key.sign_prehash_recoverable(&signing_hash(&tx)).map_err(|_| "wallet_sign_failed".to_owned())?;
    let signature = signature.normalize_s().unwrap_or(signature);
    tx.signature = Some(signature.to_der().as_bytes().to_vec());
    let bytes = tx.serialize();
    Ok((hex_upper(&transaction_hash(&bytes)), bytes))
}

// ------------------------------------------------------------------ 読み取り

async fn call<N: Net>(net: &N, base: &str, method: &str, params: Value) -> Result<Value, String> {
    json_rpc(net, base, method, json!([params])).await
}

#[derive(Debug, PartialEq, Clone)]
struct AccountState { drops: u64, sequence: u32, flags: u64, owners: u64 }

/// 口座が無い（まだ作られていない）ときは None。
async fn account_state<N: Net>(net: &N, base: &str, address: &str) -> Result<Option<AccountState>, String> {
    let bad = || "rpc_bad_response".to_owned();
    let result = call(net, base, "account_info", json!({"account": address, "ledger_index": "validated"})).await?;
    if result.get("error").and_then(Value::as_str) == Some("actNotFound") { return Ok(None); }
    if result.get("status").and_then(Value::as_str) != Some("success") { return Err(bad()); }
    let data = result.get("account_data").ok_or_else(bad)?;
    Ok(Some(AccountState {
        drops: parse_u64(data.get("Balance").and_then(Value::as_str).ok_or_else(bad)?)?,
        sequence: data.get("Sequence").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(bad)?,
        flags: data.get("Flags").and_then(Value::as_u64).ok_or_else(bad)?,
        owners: data.get("OwnerCount").and_then(Value::as_u64).ok_or_else(bad)?,
    }))
}

#[derive(Debug, PartialEq, Clone, Copy)]
struct Ledger { reserve_base: u64, reserve_inc: u64, seq: u32 }

async fn ledger_state<N: Net>(net: &N, base: &str) -> Result<Ledger, String> {
    let bad = || "rpc_bad_response".to_owned();
    let result = call(net, base, "server_state", json!({})).await?;
    let v = result.get("state").and_then(|s| s.get("validated_ledger")).ok_or_else(bad)?;
    let field = |key: &str| v.get(key).and_then(Value::as_u64).ok_or_else(bad);
    Ok(Ledger { reserve_base: field("reserve_base")?, reserve_inc: field("reserve_inc")?, seq: u32::try_from(field("seq")?).map_err(|_| bad())? })
}

async fn open_ledger_fee<N: Net>(net: &N, base: &str) -> Result<u64, String> {
    let result = call(net, base, "fee", json!({})).await?;
    parse_u64(result.get("drops").and_then(|d| d.get("open_ledger_fee")).and_then(Value::as_str).ok_or_else(|| "rpc_bad_response".to_owned())?)
}

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    with_key(store, |key| Ok(json!({ "address": encode_address(&account_id(&public_key(key))) })))
}

/// 残高（drops）と、使えない予約額（drops）。口座がまだ無いときは両方 0。
pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let address = with_key(store, |key| Ok(encode_address(&account_id(&public_key(key)))))?;
    let [first, second] = BASES;
    let state = agree(account_state(net, first, &address).await, account_state(net, second, &address).await)?;
    let ledger = agree(ledger_state(net, first).await.map(|l| (l.reserve_base, l.reserve_inc)), ledger_state(net, second).await.map(|l| (l.reserve_base, l.reserve_inc)))?;
    Ok(match state {
        None => json!({ "drops": "0", "reserve": "0", "exists": false }),
        Some(s) => json!({ "drops": s.drops.to_string(), "reserve": (ledger.0 + ledger.1 * s.owners).to_string(), "exists": true }),
    })
}

async fn submit<N: Net>(net: &N, tx: &[u8], expected: &str) -> Result<(), String> {
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted = false;
    for base in BASES {
        match call(net, base, "submit", json!({"tx_blob": hex_upper(tx)})).await {
            Ok(result) => {
                let code = result.get("engine_result").and_then(Value::as_str).unwrap_or("");
                let hash = result.get("tx_json").and_then(|t| t.get("hash")).and_then(Value::as_str);
                if matches!(code, "tesSUCCESS" | "terQUEUED") && hash.is_none_or(|h| h.eq_ignore_ascii_case(expected)) { accepted = true; } else { last = format!("rpc:{code}"); }
            }
            Err(error) => last = error,
        }
    }
    if accepted { Ok(()) } else { Err(last) }
}

/// 送金。`amount` は drops の10進文字列。`tag` は宛先タグ。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, amount: &str, tag: Option<u32>) -> Result<Value, String> {
    let destination = parse_address(to)?;
    let drops = parse_u64(amount)?;
    if drops == 0 || drops > MAX_DROPS { return Err("wallet_params_invalid".into()); }
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let public = public_key(&key);
    let account = account_id(&public);
    if account == destination { return Err("wallet_params_invalid".into()); }
    let (from_text, to_text) = (encode_address(&account), encode_address(&destination));
    let [first, second] = BASES;

    let state = agree(account_state(net, first, &from_text).await, account_state(net, second, &from_text).await)?.ok_or("wallet_xrp_insufficient_funds")?;
    let (a, b) = (ledger_state(net, first).await?, ledger_state(net, second).await?);
    if (a.reserve_base, a.reserve_inc) != (b.reserve_base, b.reserve_inc) { return Err("wallet_providers_disagree".into()); }
    let fee = open_ledger_fee(net, first).await?.max(open_ledger_fee(net, second).await?);
    if fee == 0 || fee > MAX_FEE_DROPS { return Err("wallet_xrp_fee_too_high".into()); }
    let reserve = a.reserve_base + a.reserve_inc * state.owners;
    if state.drops < reserve.saturating_add(fee).saturating_add(drops) { return Err("wallet_xrp_insufficient_funds".into()); }

    // 宛先の口座を読む。
    let dest = agree(account_state(net, first, &to_text).await, account_state(net, second, &to_text).await)?;
    let mut extra = vec![format!("予約額: 基本 {} XRP + 持ち物 {} 件 × {} XRP（この分は使えません）", format_units(u128::from(a.reserve_base), DECIMALS), state.owners, format_units(u128::from(a.reserve_inc), DECIMALS))];
    match &dest {
        None => {
            // まだ無い口座へは、基本の予約額以上を送る支払いだけが口座を作る。
            if drops < a.reserve_base { return Err("wallet_xrp_amount_below_reserve".into()); }
            extra.push(format!("宛先は未使用の口座です。この送金で作られます（基本の予約額 {} XRP）", format_units(u128::from(a.reserve_base), DECIMALS)));
        }
        Some(d) => {
            if d.flags & LSF_DEPOSIT_AUTH != 0 { return Err("wallet_xrp_destination_deposit_auth".into()); }
            if d.flags & LSF_REQUIRE_DEST_TAG != 0 && tag.is_none() { return Err("wallet_xrp_destination_tag_required".into()); }
        }
    }
    if let Some(tag) = tag { extra.push(format!("宛先タグ: {tag}")); }
    let (summary, detail) = dialog_text(
        "XRPを送ります", "XRP Ledger", true, &to_text,
        &format!("{} XRP", format_units(u128::from(drops), DECIMALS)),
        &format!("{} XRP", format_units(u128::from(fee), DECIMALS)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    // 承認のあとで、いまの口座の番号と台帳の番号を読み直して組む。
    let again = agree(account_state(net, first, &from_text).await, account_state(net, second, &from_text).await)?.ok_or("wallet_xrp_insufficient_funds")?;
    let seq = ledger_state(net, first).await?.seq.min(ledger_state(net, second).await?.seq);
    let tx = Payment {
        account, destination, drops, fee, sequence: again.sequence, flags: Some(FULLY_CANONICAL), destination_tag: tag,
        last_ledger: Some(seq.checked_add(LEDGER_WINDOW).ok_or("wallet_params_invalid")?), public, signature: None,
    };
    let (hash, bytes) = sign_payment(tx, &key)?;
    submit(net, &bytes, &hash).await?;
    Ok(json!({ "txid": hash }))
}

#[cfg(test)]
mod wallet_xrp_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }
    fn unhex(text: &str) -> Vec<u8> { (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect() }

    #[test]
    fn wallet_xrp_address_vectors_and_refusals() {
        // 創世口座（公開）：rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh = B5F762798A53D543A014CAF8B297CFF8F2F937E8
        let id: [u8; 20] = unhex("B5F762798A53D543A014CAF8B297CFF8F2F937E8").try_into().unwrap();
        assert_eq!(encode_address(&id), "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh");
        assert_eq!(parse_address("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh").unwrap(), id);
        for other in [
            "1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu", "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
            "0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf", "DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L", "ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z",
            "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a", "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC",
            "GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ6", "EQDtFpEwcFAEcRe5mLVh2N6C0x-_hJEM7W61_JLnSF74p4q2",
            "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "", "r", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTi", "XVLhHMPHU98es4dbozjVtdWzVrDjtV5fdx1mHp98tDMoQXb",
        ] { assert!(parse_address(other).is_err(), "{other}"); }
    }

    #[test]
    fn wallet_xrp_derivation_matches_full_path_derivation() {
        let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
        let seed = mnemonic.to_seed("");
        let secp = Secp256k1::new();
        let master = Xpriv::new_master(bitcoin::Network::Bitcoin, &seed).unwrap();
        let child = master.derive_priv(&secp, &"m/44'/144'/0'/0/0".parse::<DerivationPath>().unwrap()).unwrap();
        assert_eq!(derive(&seed).unwrap().to_bytes().as_slice(), &child.private_key.secret_bytes());
    }

    /// メインネットの実際の支払い（2026-12-07、XRPL Cluster の ledger から取得）を、JSON の欄から再構成する。
    /// 署名つきバイナリのハッシュが、台帳の hash と一致する（直列化の実物の例）。署名は、組み立てた署名前のハッシュで検証できる。
    #[test]
    fn wallet_xrp_serialization_matches_real_mainnet_payments() {
        struct Case { account: &'static str, destination: &'static str, drops: u64, fee: u64, sequence: u32, flags: Option<u32>, tag: Option<u32>, last: Option<u32>, public: &'static str, signature: &'static str, hash: &'static str }
        let cases = [
            Case { account: "rUmHqhgbWVj68k87FNJbMDncVJjmKq43Yg", destination: "rwZcvD6aCMWgdeqbcj4oBGfw35FFiVE2n2", drops: 283_393_000, fee: 10, sequence: 100_656_669, flags: None, tag: Some(3_645_431_369), last: None,
                public: "0394776C4D3375F14425475B954C736AD1A7345FFABE07D1534FA1430CB2A17FDE",
                signature: "304402203DAD96EB62DB484BB31C6100044ED579DB03F58CC093BD503116AABAFB822C58022051739F4EB551900B43D53F2B34A0658E6224FDF156324E8D5F88F8689B0A3D1E",
                hash: "670146539DEC362752882190C46E350C39EC541385EC26DED336FD01FF1C833A" },
            Case { account: "rP44cV1oeuA4KhMuE9wJDdqJ2DFhyMZgJA", destination: "rvEBMEWUUcKNMvXhxzo6Db1pFdrgfi34B", drops: 273_024_163, fee: 24, sequence: 107_857_381, flags: Some(2_147_483_648), tag: Some(1_862_722_728), last: Some(108_841_009),
                public: "03C56B83CA019297674BBF433585C4FDDF7AC7A9733EEA7C0A35655DB47F55318E",
                signature: "304402205FA6DABEF6387D8A38A0FF075E4CB39B2C1D5CAF400B25E3464457CE1AB4F23702203988D63B025FD5024773C4420F33767FD2C8A863ED9C0FF7AF4FA0103CE6BDAA",
                hash: "6B0F98907ECD3EFF0F074CD0291F6E6C7F98D3E5ECCEE20996806F65D4E694EE" },
        ];
        for c in cases {
            let tx = Payment {
                account: parse_address(c.account).unwrap(), destination: parse_address(c.destination).unwrap(), drops: c.drops, fee: c.fee, sequence: c.sequence,
                flags: c.flags, destination_tag: c.tag, last_ledger: c.last, public: unhex(c.public), signature: Some(unhex(c.signature)),
            };
            assert_eq!(hex_upper(&transaction_hash(&tx.serialize())), c.hash, "{}", c.account);
            // 署名前の直列化に対して、台帳の署名が公開鍵で検証できる。
            let unsigned = Payment { signature: None, ..tx };
            let verifying = k256::ecdsa::VerifyingKey::from_sec1_bytes(&unsigned.public).unwrap();
            let signature = k256::ecdsa::Signature::from_der(&unhex(c.signature)).unwrap();
            use k256::ecdsa::signature::hazmat::PrehashVerifier;
            verifying.verify_prehash(&signing_hash(&unsigned), &signature).unwrap();
        }
    }

    #[test]
    fn wallet_xrp_own_signature_verifies_and_is_low_s() {
        let store = MemStore::with(TEST_WORDS_12);
        let seed = seed_bytes(&store).unwrap();
        let key = derive(&seed.0).unwrap();
        let public = public_key(&key);
        let tx = Payment { account: account_id(&public), destination: [7; 20], drops: 5_000_000, fee: 10, sequence: 3, flags: Some(FULLY_CANONICAL), destination_tag: Some(9), last_ledger: Some(1000), public: public.clone(), signature: None };
        let hash = signing_hash(&tx);
        let (id, bytes) = sign_payment(Payment { signature: None, ..tx }, &key).unwrap();
        assert_eq!(id, hex_upper(&transaction_hash(&bytes)));
        // 署名は決まった値（RFC 6979）。同じ入力で同じ署名が得られ、署名前のハッシュで検証でき、S が小さいほう（正規形）。
        let (signature, _) = key.sign_prehash_recoverable(&hash).unwrap();
        assert!(signature.normalize_s().is_none(), "k256 は S の小さいほうを返す（正規形）");
        use k256::ecdsa::signature::hazmat::PrehashVerifier;
        key.verifying_key().verify_prehash(&hash, &signature.normalize_s().unwrap_or(signature)).unwrap();
        let der = signature.normalize_s().unwrap_or(signature).to_der();
        assert!(bytes.windows(der.as_bytes().len()).any(|w| w == der.as_bytes()), "署名がバイナリに入っている");
    }

    // --------------------------------------------- 窓口の台本

    struct Script { me: String, dest_flags: Option<u64>, dest_exists: bool, balance: u64, owners: u64, skew: bool, submits: Mutex<Vec<String>>, calls: Mutex<Vec<String>> }
    impl Script {
        fn new() -> Self { Script { me: me(), dest_flags: Some(0), dest_exists: true, balance: 100_000_000, owners: 2, skew: false, submits: Mutex::new(Vec::new()), calls: Mutex::new(Vec::new()) } }
    }
    fn me() -> String {
        let seed = seed_bytes(&MemStore::with(TEST_WORDS_12)).unwrap();
        encode_address(&account_id(&public_key(&derive(&seed.0).unwrap())))
    }
    impl Net for Script {
        async fn get_json(&self, _url: &str) -> Result<Value, String> { unreachable!() }
        async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
            let method = body["method"].as_str().unwrap();
            self.calls.lock().unwrap().push(method.to_owned());
            let params = &body["params"][0];
            Ok(json!({"result": match method {
                "account_info" => {
                    let account = params["account"].as_str().unwrap();
                    if account == self.me {
                        json!({"status": "success", "account_data": {"Balance": (self.balance + u64::from(self.skew && url.contains("xrpl.ws"))).to_string(), "Sequence": 77, "Flags": 0, "OwnerCount": self.owners}})
                    } else if self.dest_exists {
                        json!({"status": "success", "account_data": {"Balance": "5000000", "Sequence": 1, "Flags": self.dest_flags.unwrap(), "OwnerCount": 0}})
                    } else { json!({"status": "error", "error": "actNotFound"}) }
                }
                "server_state" => json!({"state": {"validated_ledger": {"reserve_base": 1_000_000, "reserve_inc": 200_000, "seq": 108_815_304}}}),
                "fee" => json!({"drops": {"open_ledger_fee": "10"}}),
                "submit" => {
                    let blob = params["tx_blob"].as_str().unwrap().to_owned();
                    self.submits.lock().unwrap().push(blob.clone());
                    json!({"engine_result": "tesSUCCESS", "tx_json": {"hash": hex_upper(&transaction_hash(&unhex(&blob)))}})
                }
                other => panic!("{other}"),
            }}))
        }
        async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { unreachable!() }
    }

    const DEST: &str = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";

    #[test]
    fn wallet_xrp_send_shows_reserve_tag_and_submits_to_both() {
        let net = Script::new();
        let yes = Answer::yes();
        let out = block_on(send(&net, &yes, &MemStore::with(TEST_WORDS_12), DEST, "5000000", Some(12345))).unwrap();
        let submits = net.submits.lock().unwrap();
        assert_eq!(submits.len(), 2);
        assert_eq!(submits[0], submits[1]);
        assert_eq!(out["txid"], hex_upper(&transaction_hash(&unhex(&submits[0]))));
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: XRP Ledger") && detail.contains("金額: 5 XRP") && detail.contains("手数料: 0.00001 XRP") && detail.contains("本物のお金が動きます"), "{detail}");
        assert!(detail.contains("予約額: 基本 1 XRP + 持ち物 2 件 × 0.2 XRP") && detail.contains("宛先タグ: 12345"), "{detail}");
    }

    #[test]
    fn wallet_xrp_requires_a_tag_when_the_destination_asks_and_refuses_unsafe_destinations() {
        let store = MemStore::with(TEST_WORDS_12);
        let mut net = Script::new();
        net.dest_flags = Some(LSF_REQUIRE_DEST_TAG);
        let yes = Answer::yes();
        assert_eq!(block_on(send(&net, &yes, &store, DEST, "5000000", None)).unwrap_err(), "wallet_xrp_destination_tag_required");
        assert_eq!(yes.asked(), 0);
        assert!(block_on(send(&net, &yes, &store, DEST, "5000000", Some(0))).is_ok(), "タグがあれば送れる（0 も有効なタグ）");
        let mut net = Script::new();
        net.dest_flags = Some(LSF_DEPOSIT_AUTH);
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, "5000000", None)).unwrap_err(), "wallet_xrp_destination_deposit_auth");
        // まだ無い口座へは基本の予約額（1 XRP）以上でないと作られない。
        let mut net = Script::new();
        net.dest_exists = false;
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, "999999", None)).unwrap_err(), "wallet_xrp_amount_below_reserve");
        let yes = Answer::yes();
        block_on(send(&net, &yes, &store, DEST, "1000000", None)).unwrap();
        assert!(yes.1.lock().unwrap()[0].1.contains("宛先は未使用の口座です"));
    }

    #[test]
    fn wallet_xrp_keeps_the_reserve_and_stops_on_disagreement_or_decline() {
        let store = MemStore::with(TEST_WORDS_12);
        let net = Script::new();
        // 残高 100 XRP、予約 1.4 XRP、手数料 0.00001。使えるのは 98.59999 XRP まで。
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, "98600000", None)).unwrap_err(), "wallet_xrp_insufficient_funds");
        assert!(block_on(send(&net, &Answer::yes(), &store, DEST, "98599990", None)).is_ok());
        let no = Answer::no();
        let net = Script::new();
        assert_eq!(block_on(send(&net, &no, &store, DEST, "5000000", None)).unwrap_err(), "wallet_declined");
        assert!(net.submits.lock().unwrap().is_empty());
        let mut skewed = Script::new();
        skewed.skew = true;
        assert_eq!(block_on(send(&skewed, &Answer::yes(), &store, DEST, "5000000", None)).unwrap_err(), "wallet_providers_disagree");
        for (to, amount) in [(me(), "1"), (DEST.to_owned(), "0"), ("TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC".to_owned(), "1")] {
            let fresh = Script::new();
            assert!(block_on(send(&fresh, &Answer::yes(), &store, &to, amount, None)).is_err());
            assert!(fresh.calls.lock().unwrap().is_empty(), "通信の前に断る");
        }
    }
}
