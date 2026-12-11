//! 端末ウォレットの書き出しと取り込み（docs/hub-desktop-wallet/IMPORT-EXPORT-2026-12-12.md、所有者依頼 2026-12-12）。
//!
//! 書き出し: 語（BIP-39）の表示、鍵の表示（EVM は 0x の16進、SOL は64バイトの base58）、
//! EVM の鍵ファイル（Web3 Secret Storage v3、scrypt + AES-128-CTR）、ウォレット全体の暗号化バックアップ
//! （scrypt + AES-256-GCM、版つき）。取り込み: 語（12/24語、任意のパスフレーズ）、EVM の鍵、鍵ファイル（scrypt/pbkdf2）、
//! このバックアップ。
//!
//! 守り: 表示・書き出し・置き換えの前に OS の本人確認（Windows Hello の UserConsentVerifier）。使えなければ断る。
//! 表示中は窓を画面の撮影から外す（WDA_EXCLUDEFROMCAPTURE）。秘密は Zeroizing に置き、ログ・Debug・Hub・
//! どのサーバーにも出さない。ファイルはネイティブの保存・選択の窓だけ。命令は同梱の main 窓だけが呼べる。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use crate::desktop_wallet;
use crate::wallet_seed::{self, SeedStore};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
pub const BACKUP_FORMAT: &str = "jkamma-hub-wallet-backup";
pub const BACKUP_VERSION: u64 = 1;
const MAX_FILE_BYTES: usize = 64 * 1024;
const MIN_PASSWORD_CHARS: usize = 8;
const MAX_PASSWORD_CHARS: usize = 1024;
const MAX_PASSPHRASE_CHARS: usize = 256;
/// 表示を保つ時間。窓は同じ秒数で隠し、Rust はこの時間を過ぎた秘密を写させない。
pub const SHOW_SECONDS: u64 = 60;
const CLIPBOARD_CLEAR: Duration = Duration::from_secs(60);
const IMPORT_TTL: Duration = Duration::from_secs(300);

const REASON_REVEAL: &str = "ウォレットの秘密を表示します";
const REASON_EXPORT: &str = "ウォレットを書き出します";
const REASON_IMPORT: &str = "ウォレットを取り込みます";

// ------------------------------------------------------------------ OS の本人確認

/// OS の本人確認。`Err("os_auth_unavailable")` は確かめる手段が無い（断る）、`Err("os_auth_declined")` は本人が通らなかった。
pub trait OsAuth {
    fn verify(&self, reason: &str) -> Result<(), String>;
}

/// Windows Hello（PIN・指紋・顔）。窓に結びつけて出す。Windows 以外は確かめる手段が無いので断る。
pub struct WindowsAuth {
    pub hwnd: isize,
}

impl OsAuth for WindowsAuth {
    fn verify(&self, reason: &str) -> Result<(), String> {
        #[cfg(windows)]
        { os::verify(self.hwnd, reason) }
        #[cfg(not(windows))]
        { let _ = (self.hwnd, reason); Err("os_auth_unavailable".into()) }
    }
}

// ------------------------------------------------------------------ 置き場

/// EVM の鍵と語の置き場。本番は OS の保管庫、試験はメモリ。
pub trait Vault: Sync {
    fn evm_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String>;
    fn set_evm_key(&self, key: &[u8; 32]) -> Result<(), String>;
    fn evm_backed_up(&self) -> Result<bool, String>;
    fn set_evm_backed_up(&self, value: bool) -> Result<(), String>;
    fn seeds(&self) -> &dyn SeedStore;
}

pub struct LiveVault;

impl Vault for LiveVault {
    fn evm_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> { desktop_wallet::evm_key_bytes() }
    fn set_evm_key(&self, key: &[u8; 32]) -> Result<(), String> { desktop_wallet::store_evm_key(key) }
    fn evm_backed_up(&self) -> Result<bool, String> { desktop_wallet::evm_key_backed_up() }
    fn set_evm_backed_up(&self, value: bool) -> Result<(), String> { desktop_wallet::set_evm_key_backed_up(value) }
    fn seeds(&self) -> &dyn SeedStore { &wallet_seed::KeyringStore }
}

/// 取り込む中身。Debug は伏せ、捨てるとき0で埋める。
#[derive(Default)]
pub struct Material {
    pub evm_key: Option<Zeroizing<[u8; 32]>>,
    /// evm_key が語の `m/44'/60'/0'/0/0` から導いたものか（いまの EVM の鍵を残す選択ができる）。
    pub evm_from_seed: bool,
    pub words: Option<Zeroizing<String>>,
    pub passphrase: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for Material {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Material(..)") }
}

/// 試しの置き場: 取り込む前の語から、アドレスを導くだけに使う。書けない。
struct Candidate<'a> {
    words: &'a str,
    passphrase: Option<&'a str>,
}

impl SeedStore for Candidate<'_> {
    fn get(&self) -> Result<Option<Zeroizing<String>>, String> { Ok(Some(Zeroizing::new(self.words.to_owned()))) }
    fn set(&self, _words: &str) -> Result<(), String> { Err("wallet_params_invalid".into()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(false) }
    fn set_backed_up(&self, _value: bool) -> Result<(), String> { Err("wallet_params_invalid".into()) }
    fn passphrase(&self) -> Result<Option<Zeroizing<String>>, String> { Ok(self.passphrase.map(|p| Zeroizing::new(p.to_owned()))) }
}

// ------------------------------------------------------------------ 小物

const HEX: &[u8; 16] = b"0123456789abcdef";

fn hex_secret(bytes: &[u8], prefix: bool) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(bytes.len() * 2 + 2));
    if prefix { out.push_str("0x"); }
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 15) as usize] as char);
    }
    out
}

fn hex_plain(bytes: &[u8]) -> String { hex_secret(bytes, false).to_string() }

fn unhex(text: &str) -> Option<Vec<u8>> {
    let body = text.strip_prefix("0x").unwrap_or(text);
    if body.len() % 2 != 0 || !body.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    (0..body.len() / 2).map(|i| u8::from_str_radix(&body[i * 2..i * 2 + 2], 16).ok()).collect()
}

fn unhex_fixed<const N: usize>(text: &str) -> Option<[u8; N]> { unhex(text)?.try_into().ok() }

fn keccak(data: &[u8]) -> [u8; 32] { Keccak256::digest(data).into() }

fn invalid() -> String { "wallet_file_invalid".to_owned() }
fn wrong_password() -> String { "wallet_password_wrong".to_owned() }

fn random_bytes<const N: usize>() -> [u8; N] {
    use rand::RngCore;
    let mut out = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut out);
    out
}

/// 書き出しのパスワードの長さ（文字数）。中身の強さは利用者が決める。
pub fn check_new_password(password: &str) -> Result<(), String> {
    let count = password.chars().count();
    if count < MIN_PASSWORD_CHARS { return Err("wallet_password_short".into()); }
    if count > MAX_PASSWORD_CHARS { return Err("wallet_params_invalid".into()); }
    Ok(())
}

// ------------------------------------------------------------------ 鍵導出

/// scrypt の費用。n = 2^log_n。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KdfCost { pub log_n: u8, pub r: u32, pub p: u32 }

/// 書き出しの費用（ethers の既定と同じ n=131072, r=8, p=1。約128MiB）。
pub const EXPORT_COST: KdfCost = KdfCost { log_n: 17, r: 8, p: 1 };

/// 読み込みで受ける上限（メモリ 128·r·n ≤ 1GiB、p ≤ 16）。それを超えるファイルは壊れたものとして断る。
fn cost_allowed(cost: KdfCost) -> bool {
    (1..=22).contains(&cost.log_n) && (1..=32).contains(&cost.r) && (1..=16).contains(&cost.p)
        && (cost.r as u64) << cost.log_n <= 1 << 23
}

fn scrypt_key(password: &[u8], salt: &[u8], cost: KdfCost) -> Result<Zeroizing<[u8; 32]>, String> {
    if !cost_allowed(cost) { return Err(invalid()); }
    let params = scrypt::Params::new(cost.log_n, cost.r, cost.p, 32).map_err(|_| invalid())?;
    let mut out = Zeroizing::new([0u8; 32]);
    scrypt::scrypt(password, salt, &params, out.as_mut()).map_err(|_| invalid())?;
    Ok(out)
}

fn aes128_ctr(key: &[u8], iv: &[u8; 16], data: &mut [u8]) -> Result<(), String> {
    use ctr::cipher::{KeyIvInit, StreamCipher};
    let mut cipher = ctr::Ctr128BE::<aes::Aes128>::new_from_slices(key, iv).map_err(|_| invalid())?;
    cipher.apply_keystream(data);
    Ok(())
}

// ------------------------------------------------------------------ Web3 Secret Storage v3

/// EVM の鍵を v3 の鍵ファイルにする（scrypt、AES-128-CTR、mac = keccak256(dk[16..32] ‖ 暗号文)）。
pub fn keystore_encrypt(key: &[u8; 32], password: &str, cost: KdfCost, salt: [u8; 32], iv: [u8; 16], id: uuid::Uuid) -> Result<Zeroizing<String>, String> {
    let address = desktop_wallet::evm_address_of_bytes(key)?;
    let dk = scrypt_key(password.as_bytes(), &salt, cost)?;
    let mut ciphertext = Zeroizing::new(*key);
    aes128_ctr(&dk[..16], &iv, ciphertext.as_mut())?;
    let mut mac_input = Zeroizing::new(Vec::with_capacity(48));
    mac_input.extend_from_slice(&dk[16..32]);
    mac_input.extend_from_slice(ciphertext.as_ref());
    let value = json!({
        "address": address.trim_start_matches("0x"),
        "crypto": {
            "cipher": "aes-128-ctr",
            "cipherparams": { "iv": hex_plain(&iv) },
            "ciphertext": hex_plain(ciphertext.as_ref()),
            "kdf": "scrypt",
            "kdfparams": { "dklen": 32, "n": 1u64 << cost.log_n, "p": cost.p, "r": cost.r, "salt": hex_plain(&salt) },
            "mac": hex_plain(&keccak(&mac_input)),
        },
        "id": id.to_string(),
        "version": 3,
    });
    serde_json::to_string_pretty(&value).map(Zeroizing::new).map_err(|_| invalid())
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value, String> { value.get(name).ok_or_else(invalid) }
fn text_field<'a>(value: &'a Value, name: &str) -> Result<&'a str, String> { field(value, name)?.as_str().ok_or_else(invalid) }
fn u64_field(value: &Value, name: &str) -> Result<u64, String> { field(value, name)?.as_u64().ok_or_else(invalid) }
fn u32_field(value: &Value, name: &str) -> Result<u32, String> { u32::try_from(u64_field(value, name)?).map_err(|_| invalid()) }

/// v3 の鍵ファイルを開く。scrypt と pbkdf2（hmac-sha256）を受ける。mac は定数時間で比べる。
pub fn keystore_decrypt(text: &str, password: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    if text.len() > MAX_FILE_BYTES { return Err(invalid()); }
    let value: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    if value.get("version").and_then(Value::as_u64) != Some(3) { return Err(invalid()); }
    let crypto = value.get("crypto").or_else(|| value.get("Crypto")).ok_or_else(invalid)?;
    if text_field(crypto, "cipher")? != "aes-128-ctr" { return Err(invalid()); }
    let iv: [u8; 16] = unhex_fixed(text_field(field(crypto, "cipherparams")?, "iv")?).ok_or_else(invalid)?;
    let ciphertext: [u8; 32] = unhex_fixed(text_field(crypto, "ciphertext")?).ok_or_else(invalid)?;
    let mac: [u8; 32] = unhex_fixed(text_field(crypto, "mac")?).ok_or_else(invalid)?;
    let params = field(crypto, "kdfparams")?;
    if u64_field(params, "dklen")? != 32 { return Err(invalid()); }
    let salt = unhex(text_field(params, "salt")?).filter(|s| (1..=128).contains(&s.len())).ok_or_else(invalid)?;
    let dk = match text_field(crypto, "kdf")? {
        "scrypt" => {
            let n = u64_field(params, "n")?;
            if n < 2 || !n.is_power_of_two() { return Err(invalid()); }
            let cost = KdfCost { log_n: n.trailing_zeros() as u8, r: u32_field(params, "r")?, p: u32_field(params, "p")? };
            scrypt_key(password.as_bytes(), &salt, cost)?
        }
        "pbkdf2" => {
            if text_field(params, "prf")? != "hmac-sha256" { return Err(invalid()); }
            let rounds = u32_field(params, "c")?;
            if !(1..=10_000_000).contains(&rounds) { return Err(invalid()); }
            let mut out = Zeroizing::new([0u8; 32]);
            pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), &salt, rounds, out.as_mut());
            out
        }
        _ => return Err(invalid()),
    };
    let mut mac_input = Zeroizing::new(Vec::with_capacity(48));
    mac_input.extend_from_slice(&dk[16..32]);
    mac_input.extend_from_slice(&ciphertext);
    if !bool::from(keccak(&mac_input).ct_eq(&mac)) { return Err(wrong_password()); }
    let mut key = Zeroizing::new(ciphertext);
    aes128_ctr(&dk[..16], &iv, key.as_mut())?;
    let address = desktop_wallet::evm_address_of_bytes(&key).map_err(|_| invalid())?;
    if let Some(stated) = value.get("address").and_then(Value::as_str).filter(|a| !a.is_empty()) {
        if !stated.trim_start_matches("0x").eq_ignore_ascii_case(address.trim_start_matches("0x")) { return Err(invalid()); }
    }
    Ok(key)
}

// ------------------------------------------------------------------ 暗号化バックアップ（版1）

fn backup_aad(log_n: u8, r: u32, p: u32, salt: &str, nonce: &str) -> String {
    format!("{BACKUP_FORMAT}|{BACKUP_VERSION}|scrypt|{log_n}|{r}|{p}|{salt}|{nonce}")
}

#[derive(serde::Serialize)]
struct PlainOut<'a> {
    #[serde(rename = "evmKey")]
    evm_key: Option<&'a str>,
    words: Option<&'a str>,
    passphrase: Option<&'a str>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PlainIn {
    #[serde(rename = "evmKey")]
    evm_key: Option<String>,
    words: Option<String>,
    passphrase: Option<String>,
}

impl Drop for PlainIn {
    fn drop(&mut self) {
        for slot in [&mut self.evm_key, &mut self.words, &mut self.passphrase] { if let Some(text) = slot { text.zeroize(); } }
    }
}

/// ウォレット全体（EVM の鍵・語・パスフレーズ）を、利用者のパスワードで暗号化する。見出しは AAD で結ぶ。
pub fn backup_encrypt(material: &Material, password: &str, cost: KdfCost, salt: [u8; 32], nonce: [u8; 12]) -> Result<Zeroizing<String>, String> {
    if material.evm_key.is_none() && material.words.is_none() { return Err("wallet_nothing_to_export".into()); }
    let evm_hex = material.evm_key.as_ref().map(|key| hex_secret(key.as_ref(), true));
    let plain = Zeroizing::new(serde_json::to_vec(&PlainOut {
        evm_key: evm_hex.as_ref().map(|s| s.as_str()),
        words: material.words.as_ref().map(|s| s.as_str()),
        passphrase: material.passphrase.as_ref().map(|s| s.as_str()),
    }).map_err(|_| invalid())?);
    let key = scrypt_key(password.as_bytes(), &salt, cost)?;
    let (salt_text, nonce_text) = (B64.encode(salt), B64.encode(nonce));
    let aad = backup_aad(cost.log_n, cost.r, cost.p, &salt_text, &nonce_text);
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|_| invalid())?;
    let sealed = cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: &plain, aad: aad.as_bytes() }).map_err(|_| invalid())?;
    let value = json!({
        "format": BACKUP_FORMAT, "version": BACKUP_VERSION, "kdf": "scrypt",
        "logN": cost.log_n, "r": cost.r, "p": cost.p, "salt": salt_text, "nonce": nonce_text,
        "ciphertext": B64.encode(sealed),
    });
    serde_json::to_string_pretty(&value).map(Zeroizing::new).map_err(|_| invalid())
}

/// バックアップを開く。違う形式・版・費用は `wallet_file_invalid`、パスワード違いと改ざんは `wallet_password_wrong`。
pub fn backup_decrypt(text: &str, password: &str) -> Result<Material, String> {
    if text.len() > MAX_FILE_BYTES { return Err(invalid()); }
    let value: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    if value.get("format").and_then(Value::as_str) != Some(BACKUP_FORMAT) || value.get("version").and_then(Value::as_u64) != Some(BACKUP_VERSION)
        || value.get("kdf").and_then(Value::as_str) != Some("scrypt") { return Err(invalid()); }
    let cost = KdfCost { log_n: u8::try_from(u64_field(&value, "logN")?).map_err(|_| invalid())?, r: u32_field(&value, "r")?, p: u32_field(&value, "p")? };
    if !cost_allowed(cost) || cost.log_n < 10 { return Err(invalid()); }
    let (salt_text, nonce_text) = (text_field(&value, "salt")?, text_field(&value, "nonce")?);
    let salt = B64.decode(salt_text).ok().filter(|s| (16..=64).contains(&s.len())).ok_or_else(invalid)?;
    let nonce: [u8; 12] = B64.decode(nonce_text).ok().and_then(|n| n.try_into().ok()).ok_or_else(invalid)?;
    let sealed = B64.decode(text_field(&value, "ciphertext")?).ok().filter(|c| c.len() >= 16).ok_or_else(invalid)?;
    let key = scrypt_key(password.as_bytes(), &salt, cost)?;
    let aad = backup_aad(cost.log_n, cost.r, cost.p, salt_text, nonce_text);
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|_| invalid())?;
    let plain = Zeroizing::new(cipher.decrypt(Nonce::from_slice(&nonce), Payload { msg: &sealed, aad: aad.as_bytes() }).map_err(|_| wrong_password())?);
    let parsed: PlainIn = serde_json::from_slice(&plain).map_err(|_| invalid())?;
    let mut material = Material::default();
    if let Some(hex) = parsed.evm_key.as_deref() {
        let bytes = Zeroizing::new(unhex_fixed::<32>(hex).ok_or_else(invalid)?);
        desktop_wallet::evm_address_of_bytes(&bytes).map_err(|_| invalid())?;
        material.evm_key = Some(bytes);
    }
    if let Some(words) = parsed.words.as_deref() {
        material.words = Some(wallet_seed::normalize_words(words).map_err(|_| invalid())?.into_zeroizing());
        material.passphrase = parsed.passphrase.as_deref().filter(|p| !p.is_empty()).map(|p| Zeroizing::new(p.to_owned()));
    }
    if material.evm_key.is_none() && material.words.is_none() { return Err(invalid()); }
    Ok(material)
}

// ------------------------------------------------------------------ 取り込む中身

/// 語（12/24語）と任意のパスフレーズ。EVM はアカウント0（`m/44'/60'/0'/0/0`）を一緒に導く。
pub fn material_from_seed(input: &str, passphrase: Option<&str>) -> Result<Material, String> {
    let words = wallet_seed::normalize_words(input)?.into_zeroizing();
    let passphrase = passphrase.filter(|p| !p.is_empty());
    if passphrase.is_some_and(|p| p.chars().count() > MAX_PASSPHRASE_CHARS) { return Err("wallet_params_invalid".into()); }
    let evm = {
        let seed = wallet_seed::seed_bytes(&Candidate { words: &words, passphrase })?;
        desktop_wallet::evm_account_zero(&seed.0)?
    };
    Ok(Material { evm_key: Some(evm), evm_from_seed: true, words: Some(words), passphrase: passphrase.map(|p| Zeroizing::new(p.to_owned())) })
}

/// EVM の鍵（64桁の16進、0x は任意）。
pub fn material_from_evm_hex(input: &str) -> Result<Material, String> {
    let bytes = Zeroizing::new(unhex_fixed::<32>(input.trim()).ok_or("wallet_key_invalid")?);
    desktop_wallet::evm_address_of_bytes(&bytes)?;
    Ok(Material { evm_key: Some(bytes), ..Material::default() })
}

fn seed_addresses(seeds: &dyn SeedStore) -> Result<(Value, Value), String> {
    if seeds.get()?.is_none() { return Ok((Value::Null, Value::Null)); }
    let sol = crate::wallet_sol::account(seeds)?.get("address").cloned().unwrap_or(Value::Null);
    let btc = Value::String(crate::wallet_btc::first_receive_address(seeds)?);
    Ok((sol, btc))
}

/// 中身から導くアドレス（EVM・SOL・BTC）。
pub fn material_addresses(material: &Material) -> Result<Value, String> {
    let evm = material.evm_key.as_ref().map(|key| desktop_wallet::evm_address_of_bytes(key)).transpose()?;
    let (sol, btc) = match &material.words {
        Some(words) => seed_addresses(&Candidate { words, passphrase: material.passphrase.as_ref().map(|p| p.as_str()) })?,
        None => (Value::Null, Value::Null),
    };
    Ok(json!({ "evm": evm, "sol": sol, "btc": btc }))
}

/// いま保存されている中身のアドレス。
pub fn vault_addresses(vault: &dyn Vault) -> Result<Value, String> {
    let evm = vault.evm_key()?.map(|key| desktop_wallet::evm_address_of_bytes(&key)).transpose()?;
    let (sol, btc) = seed_addresses(vault.seeds())?;
    Ok(json!({ "evm": evm, "sol": sol, "btc": btc }))
}

pub fn status(vault: &dyn Vault) -> Result<Value, String> {
    let evm = vault.evm_key()?.is_some();
    let seed = vault.seeds().get()?.is_some();
    Ok(json!({
        "evm": { "exists": evm, "backedUp": evm && vault.evm_backed_up()? },
        "seed": { "exists": seed, "backedUp": seed && vault.seeds().backed_up()?, "passphrase": seed && vault.seeds().passphrase()?.is_some() },
    }))
}

// ------------------------------------------------------------------ 書き出し

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RevealKind { Seed, EvmKey, SolKey }

impl RevealKind {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text { "seed" => Ok(Self::Seed), "evm_key" => Ok(Self::EvmKey), "sol_key" => Ok(Self::SolKey), _ => Err("wallet_params_invalid".into()) }
    }
}

/// 表示する秘密。中身があるか確かめ、OS の本人確認を通ってから読む。戻り値の2つ目は「パスフレーズあり」。
pub fn reveal(vault: &dyn Vault, auth: &dyn OsAuth, kind: RevealKind) -> Result<(Zeroizing<String>, bool), String> {
    match kind {
        RevealKind::EvmKey => { if vault.evm_key()?.is_none() { return Err("wallet_key_missing".into()); } }
        RevealKind::Seed | RevealKind::SolKey => { if vault.seeds().get()?.is_none() { return Err("wallet_seed_missing".into()); } }
    }
    auth.verify(REASON_REVEAL)?;
    match kind {
        RevealKind::Seed => {
            let words = vault.seeds().get()?.ok_or("wallet_seed_missing")?;
            Ok((words, vault.seeds().passphrase()?.is_some()))
        }
        RevealKind::EvmKey => {
            let key = vault.evm_key()?.ok_or("wallet_key_missing")?;
            let text = hex_secret(key.as_ref(), true);
            vault.set_evm_backed_up(true)?;
            Ok((text, false))
        }
        RevealKind::SolKey => Ok((crate::wallet_sol::keypair_base58(vault.seeds())?, false)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileKind { Keystore, Backup }

impl FileKind {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text { "keystore" => Ok(Self::Keystore), "backup" => Ok(Self::Backup), _ => Err("wallet_params_invalid".into()) }
    }
}

/// 書き出すファイルの中身と既定の名前。パスワードの長さ → 中身の有無 → OS の本人確認 → 暗号化、の順。
pub fn export_file(vault: &dyn Vault, auth: &dyn OsAuth, kind: FileKind, password: &str, cost: KdfCost) -> Result<(Zeroizing<String>, String), String> {
    check_new_password(password)?;
    match kind {
        FileKind::Keystore => {
            let key = vault.evm_key()?.ok_or("wallet_key_missing")?;
            auth.verify(REASON_EXPORT)?;
            let address = desktop_wallet::evm_address_of_bytes(&key)?;
            let text = keystore_encrypt(&key, password, cost, random_bytes(), random_bytes(), uuid::Uuid::new_v4())?;
            Ok((text, format!("hub-wallet-{}.json", &address[2..10])))
        }
        FileKind::Backup => {
            let material = Material {
                evm_key: vault.evm_key()?,
                evm_from_seed: false,
                words: vault.seeds().get()?,
                passphrase: vault.seeds().passphrase()?,
            };
            if material.evm_key.is_none() && material.words.is_none() { return Err("wallet_nothing_to_export".into()); }
            auth.verify(REASON_EXPORT)?;
            Ok((backup_encrypt(&material, password, cost, random_bytes(), random_bytes())?, "hub-wallet-backup.json".to_owned()))
        }
    }
}

/// 保存が済んだ書き出しの印。
pub fn mark_exported(vault: &dyn Vault, kind: FileKind) -> Result<(), String> {
    if vault.evm_key()?.is_some() { vault.set_evm_backed_up(true)?; }
    if kind == FileKind::Backup && vault.seeds().get()?.is_some() { vault.seeds().set_backed_up(true)?; }
    Ok(())
}

// ------------------------------------------------------------------ 取り込み

/// 置き換えになる部分（いまの中身があって、取り込む中身と違う）。
pub fn replaces(vault: &dyn Vault, material: &Material, keep_evm: bool) -> Result<(bool, bool), String> {
    let keep = keep_evm && material.evm_from_seed;
    let evm = match (&material.evm_key, keep) {
        (Some(new), false) => vault.evm_key()?.is_some_and(|current| !bool::from(current.as_slice().ct_eq(new.as_slice()))),
        _ => false,
    };
    let seed = match &material.words {
        Some(words) => wallet_seed::would_replace_with(vault.seeds(), words, material.passphrase.as_ref().map(|p| p.as_str()))?,
        None => false,
    };
    Ok((evm, seed))
}

/// 保存前の確かめ: 取り込む中身のアドレス、いまの状態（控えの有無）、置き換えになる部分。
pub fn preview(vault: &dyn Vault, material: &Material) -> Result<Value, String> {
    let (evm, seed) = replaces(vault, material, false)?;
    let (evm_kept, _) = replaces(vault, material, true)?;
    Ok(json!({
        "addresses": material_addresses(material)?,
        "current": status(vault)?,
        "currentAddresses": vault_addresses(vault)?,
        "evmFromSeed": material.evm_from_seed,
        "replaces": { "evm": evm, "seed": seed, "evmIfKept": evm_kept },
    }))
}

/// 保存。いまの中身があるときは OS の本人確認、置き換えになるときは明示の replace が要る。黙って上書きしない。
/// 保存の後に置き場から導き直し、確かめたアドレスと同じでなければ失敗にする。
pub fn commit(vault: &dyn Vault, auth: &dyn OsAuth, material: &Material, replace: bool, keep_evm: bool) -> Result<Value, String> {
    let keep = keep_evm && material.evm_from_seed;
    let (evm, seed) = replaces(vault, material, keep)?;
    if (evm || seed) && !replace { return Err("wallet_import_choice_required".into()); }
    let had_evm = vault.evm_key()?.is_some();
    if had_evm || vault.seeds().get()?.is_some() { auth.verify(REASON_IMPORT)?; }
    if let Some(words) = &material.words {
        wallet_seed::restore_with(vault.seeds(), words, material.passphrase.as_ref().map(|p| p.as_str()))?;
    }
    if let Some(key) = &material.evm_key {
        if !keep || !had_evm {
            vault.set_evm_key(key)?;
            vault.set_evm_backed_up(true)?;
        }
    }
    let saved = vault_addresses(vault)?;
    let expected = material_addresses(material)?;
    for chain in ["evm", "sol", "btc"] {
        if expected[chain].is_null() || (chain == "evm" && keep && had_evm) { continue; }
        if saved[chain] != expected[chain] { return Err("wallet_import_verify_failed".into()); }
    }
    Ok(json!({ "saved": true, "addresses": saved }))
}

// ------------------------------------------------------------------ パスワードの失敗の回数

/// 3回までは続けて試せる。その後は 30秒から倍々（上限1時間）待たせる。成功で戻る。
#[derive(Debug)]
pub struct Attempts { failures: u32, until: Option<Instant> }

impl Attempts {
    pub const fn new() -> Self { Attempts { failures: 0, until: None } }
    pub fn check(&self, now: Instant) -> Result<(), String> {
        match self.until { Some(until) if now < until => Err(format!("wallet_password_locked:{}", (until - now).as_secs() + 1)), _ => Ok(()) }
    }
    pub fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= 3 {
            let seconds = (30u64 << (self.failures - 3).min(7)).min(3600);
            self.until = Some(now + Duration::from_secs(seconds));
        }
    }
    pub fn succeeded(&mut self) { *self = Attempts::new(); }
}

pub fn with_attempts<T>(attempts: &Mutex<Attempts>, now: Instant, attempt: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    attempts.lock().unwrap_or_else(|e| e.into_inner()).check(now)?;
    let result = attempt();
    let mut slot = attempts.lock().unwrap_or_else(|e| e.into_inner());
    match &result {
        Ok(_) => slot.succeeded(),
        Err(code) if code == "wallet_password_wrong" => slot.failed(now),
        Err(_) => {}
    }
    result
}

static ATTEMPTS: Mutex<Attempts> = Mutex::new(Attempts::new());

// ------------------------------------------------------------------ 窓との受け渡し（命令）

/// 表示中の秘密。写す（クリップボード）ときだけ使い、隠すか時間切れで消す。
struct Held { secret: Zeroizing<String>, until: Instant }
static HELD: Mutex<Option<Held>> = Mutex::new(None);

struct Staged { id: u32, until: Instant, material: Material }
static STAGED: Mutex<Option<Staged>> = Mutex::new(None);
static NEXT_STAGE: AtomicU32 = AtomicU32::new(1);

fn main_only(window: &tauri::Webview) -> Result<(), String> { crate::wallet_native_only(window) }

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|_| "wallet_transfer_failed".to_owned())?
}

fn main_hwnd(app: &tauri::AppHandle) -> Result<isize, String> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        let window = app.get_webview_window("main").ok_or("native_window_required")?;
        Ok(window.hwnd().map_err(|_| "native_window_required")?.0 as isize)
    }
    #[cfg(not(windows))]
    { let _ = app; Err("os_auth_unavailable".into()) }
}

/// 窓を画面の撮影・録画・共有から外す（on）／戻す（off）。外せないときは表示しない。
async fn capture_guard(app: &tauri::AppHandle, hwnd: isize, on: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || { let _ = tx.send(os::set_capture_excluded(hwnd, on)); }).map_err(|_| "wallet_capture_guard_failed".to_owned())?;
        if rx.await.unwrap_or(false) { Ok(()) } else { Err("wallet_capture_guard_failed".into()) }
    }
    #[cfg(not(windows))]
    { let _ = (app, hwnd, on); Err("wallet_capture_guard_failed".into()) }
}

/// 表示の口（命令と lib.rs の wallet_seed_reveal が使う）: 本人確認 → 撮影から外す → 写せるよう60秒だけ持つ。
pub(crate) async fn reveal_for_window(app: &tauri::AppHandle, kind: RevealKind) -> Result<(Zeroizing<String>, bool), String> {
    let hwnd = main_hwnd(app)?;
    let (secret, passphrase) = blocking(move || reveal(&LiveVault, &WindowsAuth { hwnd }, kind)).await?;
    capture_guard(app, hwnd, true).await?;
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held { secret: secret.clone(), until: Instant::now() + Duration::from_secs(SHOW_SECONDS) });
    Ok((secret, passphrase))
}

/// OS の本人確認だけ（lib.rs の wallet_seed_restore の置き換えが使う）。
pub(crate) async fn verify_for_window(app: &tauri::AppHandle) -> Result<(), String> {
    let hwnd = main_hwnd(app)?;
    blocking(move || WindowsAuth { hwnd }.verify(REASON_IMPORT)).await
}

#[derive(serde::Serialize)]
pub struct Revealed {
    #[serde(serialize_with = "serialize_secret")]
    secret: Zeroizing<String>,
    passphrase: bool,
    seconds: u64,
}

fn serialize_secret<S: serde::Serializer>(secret: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(secret.as_str())
}

#[tauri::command]
pub async fn wallet_transfer_status(window: tauri::Webview) -> Result<Value, String> {
    main_only(&window)?;
    blocking(|| {
        let mut value = status(&LiveVault)?;
        #[cfg(windows)]
        { value["osAuth"] = json!(os::available()); }
        #[cfg(not(windows))]
        { value["osAuth"] = json!(false); }
        Ok(value)
    }).await
}

#[tauri::command]
pub async fn wallet_export_reveal(window: tauri::Webview, app: tauri::AppHandle, kind: String) -> Result<Revealed, String> {
    main_only(&window)?;
    let kind = RevealKind::parse(&kind)?;
    let (secret, passphrase) = reveal_for_window(&app, kind).await?;
    Ok(Revealed { secret, passphrase, seconds: SHOW_SECONDS })
}

/// 隠した（閉じた・60秒・窓を離れた）。持っていた秘密を消し、撮影の除外を戻す。
#[tauri::command]
pub async fn wallet_export_hide(window: tauri::Webview, app: tauri::AppHandle) -> Result<(), String> {
    main_only(&window)?;
    HELD.lock().unwrap_or_else(|e| e.into_inner()).take();
    let hwnd = main_hwnd(&app)?;
    capture_guard(&app, hwnd, false).await
}

/// 表示中の秘密を写す（押したときだけ）。クリップボードの履歴・クラウドには載せず、60秒後に変わっていなければ消す。
#[tauri::command]
pub async fn wallet_export_copy(window: tauri::Webview, app: tauri::AppHandle) -> Result<(), String> {
    main_only(&window)?;
    let secret = {
        let slot = HELD.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().filter(|held| Instant::now() < held.until).map(|held| held.secret.clone()).ok_or("wallet_secret_hidden")?
    };
    let hwnd = main_hwnd(&app)?;
    #[cfg(windows)]
    {
        let sequence = blocking(move || os::put_secret(hwnd, &secret)).await?;
        tokio::spawn(async move {
            tokio::time::sleep(CLIPBOARD_CLEAR).await;
            let _ = tokio::task::spawn_blocking(move || os::clear_if_unchanged(hwnd, sequence)).await;
        });
        Ok(())
    }
    #[cfg(not(windows))]
    { let _ = (hwnd, secret); Err("wallet_clipboard_failed".into()) }
}

async fn save_dialog(app: &tauri::AppHandle, name: &str) -> Result<std::path::PathBuf, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_file_name(name).add_filter("JSON", &["json"]).save_file(move |chosen| { let _ = tx.send(chosen); });
    let chosen = rx.await.map_err(|_| "wallet_dialog_failed".to_owned())?.ok_or("cancelled")?;
    chosen.as_path().map(|p| p.to_path_buf()).ok_or_else(|| "wallet_dialog_failed".to_owned())
}

async fn open_dialog(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().add_filter("JSON", &["json"]).pick_file(move |chosen| { let _ = tx.send(chosen); });
    let chosen = rx.await.map_err(|_| "wallet_dialog_failed".to_owned())?.ok_or("cancelled")?;
    chosen.as_path().map(|p| p.to_path_buf()).ok_or_else(|| "wallet_dialog_failed".to_owned())
}

/// 鍵ファイルかバックアップを書き出す。保存先はネイティブの保存の窓だけ。
#[tauri::command]
pub async fn wallet_export_file(window: tauri::Webview, app: tauri::AppHandle, kind: String, password: String) -> Result<Value, String> {
    main_only(&window)?;
    let password = Zeroizing::new(password);
    let kind = FileKind::parse(&kind)?;
    check_new_password(&password)?;
    let hwnd = main_hwnd(&app)?;
    let (content, name) = blocking(move || export_file(&LiveVault, &WindowsAuth { hwnd }, kind, &password, EXPORT_COST)).await?;
    let path = save_dialog(&app, &name).await?;
    blocking(move || {
        std::fs::write(&path, content.as_bytes()).map_err(|_| "wallet_file_write_failed".to_owned())?;
        mark_exported(&LiveVault, kind)
    }).await?;
    Ok(json!({ "saved": true }))
}

fn stage(material: Material, vault: &dyn Vault) -> Result<Value, String> {
    let mut value = preview(vault, &material)?;
    let id = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
    *STAGED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Staged { id, until: Instant::now() + IMPORT_TTL, material });
    value["id"] = json!(id);
    Ok(value)
}

/// 語か EVM の鍵を受け取り、導いたアドレスを返す（まだ保存しない）。入力は1回だけ渡され、ここで0に戻す。
#[tauri::command]
pub async fn wallet_import_preview(window: tauri::Webview, kind: String, secret: String, passphrase: Option<String>) -> Result<Value, String> {
    main_only(&window)?;
    let secret = Zeroizing::new(secret);
    let passphrase = passphrase.map(Zeroizing::new);
    blocking(move || {
        let material = match kind.as_str() {
            "seed" => material_from_seed(&secret, passphrase.as_ref().map(|p| p.as_str()))?,
            "evm_key" => material_from_evm_hex(&secret)?,
            _ => return Err("wallet_params_invalid".into()),
        };
        stage(material, &LiveVault)
    }).await
}

/// 鍵ファイルかバックアップを、ネイティブの選択の窓で選んで開く（まだ保存しない）。パスワードの失敗は回数で待たせる。
#[tauri::command]
pub async fn wallet_import_file_preview(window: tauri::Webview, app: tauri::AppHandle, kind: String, password: String) -> Result<Value, String> {
    main_only(&window)?;
    let password = Zeroizing::new(password);
    let kind = FileKind::parse(&kind)?;
    ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner()).check(Instant::now())?;
    let path = open_dialog(&app).await?;
    blocking(move || {
        let metadata = std::fs::metadata(&path).map_err(|_| invalid())?;
        if metadata.len() > MAX_FILE_BYTES as u64 { return Err(invalid()); }
        let text = Zeroizing::new(std::fs::read_to_string(&path).map_err(|_| invalid())?);
        let material = with_attempts(&ATTEMPTS, Instant::now(), || match kind {
            FileKind::Keystore => keystore_decrypt(&text, &password).map(|key| Material { evm_key: Some(key), ..Material::default() }),
            FileKind::Backup => backup_decrypt(&text, &password),
        })?;
        stage(material, &LiveVault)
    }).await
}

/// 確かめた中身を保存する。本人確認か選択が足りずに断ったときは、中身を残して選び直せるようにする。
#[tauri::command]
pub async fn wallet_import_commit(window: tauri::Webview, app: tauri::AppHandle, id: u32, replace: bool, keep_evm: bool) -> Result<Value, String> {
    main_only(&window)?;
    let staged = {
        let mut slot = STAGED.lock().unwrap_or_else(|e| e.into_inner());
        match slot.take() {
            Some(staged) if staged.id == id && Instant::now() < staged.until => staged,
            other => { *slot = other.filter(|s| Instant::now() < s.until); return Err("wallet_import_expired".into()); }
        }
    };
    let hwnd = main_hwnd(&app)?;
    let (staged, result) = blocking(move || {
        let result = commit(&LiveVault, &WindowsAuth { hwnd }, &staged.material, replace, keep_evm);
        Ok((staged, result))
    }).await?;
    if let Err(code) = &result {
        if matches!(code.as_str(), "wallet_import_choice_required" | "os_auth_declined") {
            STAGED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(staged);
        }
    }
    result
}

#[tauri::command]
pub fn wallet_import_cancel(window: tauri::Webview) -> Result<(), String> {
    main_only(&window)?;
    STAGED.lock().unwrap_or_else(|e| e.into_inner()).take();
    Ok(())
}

// ------------------------------------------------------------------ Windows の部品

#[cfg(windows)]
mod os {
    use windows::core::HSTRING;
    use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
    use zeroize::Zeroizing;

    pub fn available() -> bool {
        UserConsentVerifier::CheckAvailabilityAsync().and_then(|op| op.join()).is_ok_and(|a| a == UserConsentVerifierAvailability::Available)
    }

    /// Windows Hello の確認を、この窓の前に出す。使えない・取り消し・失敗はすべて断る。
    pub fn verify(hwnd: isize, reason: &str) -> Result<(), String> {
        if !available() { return Err("os_auth_unavailable".into()); }
        let interop = windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>().map_err(|_| "os_auth_unavailable".to_owned())?;
        let operation: windows_future::IAsyncOperation<UserConsentVerificationResult> =
            unsafe { interop.RequestVerificationForWindowAsync(HWND(hwnd as *mut core::ffi::c_void), &HSTRING::from(reason)) }
                .map_err(|_| "os_auth_unavailable".to_owned())?;
        match operation.join() {
            Ok(result) if result == UserConsentVerificationResult::Verified => Ok(()),
            _ => Err("os_auth_declined".into()),
        }
    }

    pub fn set_capture_excluded(hwnd: isize, on: bool) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
        unsafe { SetWindowDisplayAffinity(hwnd as _, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) != 0 }
    }

    unsafe fn put_bytes(format: u32, bytes: &[u8]) -> bool {
        use windows_sys::Win32::Foundation::GlobalFree;
        use windows_sys::Win32::System::DataExchange::SetClipboardData;
        use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if handle.is_null() { return false; }
        let target = GlobalLock(handle) as *mut u8;
        if target.is_null() { GlobalFree(handle); return false; }
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        GlobalUnlock(handle);
        if SetClipboardData(format, handle).is_null() { GlobalFree(handle); return false; }
        true
    }

    unsafe fn open(hwnd: isize) -> bool {
        use windows_sys::Win32::System::DataExchange::OpenClipboard;
        for _ in 0..10 {
            if OpenClipboard(hwnd as _) != 0 { return true; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    /// 秘密をクリップボードへ。履歴（Win+V）・クラウド・監視の対象から外す印をつける。返すのは書いた後の通し番号。
    pub fn put_secret(hwnd: isize, text: &str) -> Result<u32, String> {
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, RegisterClipboardFormatW};
        const CF_UNICODETEXT: u32 = 13;
        let wide: Zeroizing<Vec<u16>> = Zeroizing::new(text.encode_utf16().chain(std::iter::once(0)).collect());
        unsafe {
            if !open(hwnd) { return Err("wallet_clipboard_failed".into()); }
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let mut ok = EmptyClipboard() != 0 && put_bytes(CF_UNICODETEXT, bytes);
            for name in ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
                let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let format = RegisterClipboardFormatW(wide_name.as_ptr());
                ok = ok && format != 0 && put_bytes(format, &0u32.to_le_bytes());
            }
            if !ok { EmptyClipboard(); }
            CloseClipboard();
            if ok { Ok(GetClipboardSequenceNumber()) } else { Err("wallet_clipboard_failed".into()) }
        }
    }

    /// 写した後に誰も書き換えていなければ空にする。
    pub fn clear_if_unchanged(hwnd: isize, sequence: u32) {
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber};
        unsafe {
            if GetClipboardSequenceNumber() != sequence || !open(hwnd) { return; }
            if GetClipboardSequenceNumber() == sequence { EmptyClipboard(); }
            CloseClipboard();
        }
    }
}

#[cfg(test)]
#[path = "wallet_transfer_tests.rs"]
mod tests;
