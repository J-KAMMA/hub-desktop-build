//! 端末ウォレットの24語（BIP-39）。ソラナとビットコインの鍵はここから導く。
//! OS の保管庫に置き、EVM の鍵（desktop_wallet.rs）とは別のエントリにする。
//! 24語・鍵・アドレスはログにも Debug にも出さない。窓へ返すのは確認ダイアログの後の reveal だけ。
//! 仕様: docs/hub-desktop-wallet/SOL_BTC.md §1。

use std::sync::Mutex;

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha512;
use zeroize::{Zeroize, Zeroizing};

const SERVICE: &str = "jkamma-hub";
/// デバッグ版（127.0.0.1:1430 の開発用）は別の項目を使い、本番の24語に触れない。
pub const SEED_ENTRY: &str = if cfg!(debug_assertions) { "device-seed-bip39-v1-dev" } else { "device-seed-bip39-v1" };
pub const BACKED_UP_ENTRY: &str = if cfg!(debug_assertions) { "device-seed-backed-up-v1-dev" } else { "device-seed-backed-up-v1" };
/// 任意の BIP-39 パスフレーズ（取り込みで指定されたときだけ。2026-12-12）。無ければ項目が無い。
pub const PASSPHRASE_ENTRY: &str = if cfg!(debug_assertions) { "device-seed-passphrase-v1-dev" } else { "device-seed-passphrase-v1" };
/// 作る語数。取り込みは 12語と24語を受ける（ACCEPTED_WORD_COUNTS）。
pub const WORD_COUNT: usize = 24;
pub const ACCEPTED_WORD_COUNTS: [usize; 2] = [12, 24];

/// 24語。Debug にも Display にも中身を出さず、捨てるとき0で埋める。
pub struct Words(Zeroizing<String>);

impl Words {
    pub fn as_str(&self) -> &str { &self.0 }
    pub fn into_zeroizing(self) -> Zeroizing<String> { self.0 }
}

/// 窓へ返す24語。json! の中間の写しを作らず、持ち主の文字列を直接直列化する（Tauri 側の直列化の緩衝は消せない）。
#[derive(serde::Serialize)]
pub struct Revealed {
    #[serde(serialize_with = "serialize_words")]
    pub words: Zeroizing<String>,
}

fn serialize_words<S: serde::Serializer>(words: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(words.as_str())
}
impl std::fmt::Debug for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Words(..)") }
}
/// 鍵の素（BIP-39 の64バイト、導出した32バイトなど）。Debug は伏せる。
pub struct Secret(pub Vec<u8>);
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Secret(..)") }
}
impl Drop for Secret {
    fn drop(&mut self) { self.0.zeroize(); }
}

/// 24語の置き場。本番は OS の保管庫、試験はメモリ。
pub trait SeedStore: Sync {
    fn get(&self) -> Result<Option<Zeroizing<String>>, String>;
    fn set(&self, words: &str) -> Result<(), String>;
    fn backed_up(&self) -> Result<bool, String>;
    fn set_backed_up(&self, value: bool) -> Result<(), String>;
    /// BIP-39 のパスフレーズ。既定は無し（試験の置き場や見本の置き場）。
    fn passphrase(&self) -> Result<Option<Zeroizing<String>>, String> { Ok(None) }
    fn set_passphrase(&self, _value: Option<&str>) -> Result<(), String> { Err("credential_store_unavailable".into()) }
}

pub struct KeyringStore;

fn entry(name: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, name).map_err(|_| "credential_store_unavailable".to_owned())
}

impl SeedStore for KeyringStore {
    fn get(&self) -> Result<Option<Zeroizing<String>>, String> {
        match entry(SEED_ENTRY)?.get_password() {
            Ok(words) => Ok(Some(Zeroizing::new(words))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err("credential_store_unavailable".to_owned()),
        }
    }
    fn set(&self, words: &str) -> Result<(), String> {
        entry(SEED_ENTRY)?.set_password(words).map_err(|_| "credential_store_unavailable".to_owned())
    }
    fn backed_up(&self) -> Result<bool, String> {
        match entry(BACKED_UP_ENTRY)?.get_password() {
            Ok(value) => Ok(value == "1"),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(_) => Err("credential_store_unavailable".to_owned()),
        }
    }
    fn set_backed_up(&self, value: bool) -> Result<(), String> {
        entry(BACKED_UP_ENTRY)?.set_password(if value { "1" } else { "0" })
            .map_err(|_| "credential_store_unavailable".to_owned())
    }
    fn passphrase(&self) -> Result<Option<Zeroizing<String>>, String> {
        match entry(PASSPHRASE_ENTRY)?.get_password() {
            Ok(value) if !value.is_empty() => Ok(Some(Zeroizing::new(value))),
            Ok(_) | Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err("credential_store_unavailable".to_owned()),
        }
    }
    fn set_passphrase(&self, value: Option<&str>) -> Result<(), String> {
        let item = entry(PASSPHRASE_ENTRY)?;
        match value.filter(|v| !v.is_empty()) {
            Some(text) => item.set_password(text).map_err(|_| "credential_store_unavailable".to_owned()),
            None => match item.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(_) => Err("credential_store_unavailable".to_owned()),
            },
        }
    }
}

/// 同時に作成・復元が走らないようにする。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn status(store: &dyn SeedStore) -> Result<Value, String> {
    let exists = store.get()?.is_some();
    let backed_up = exists && store.backed_up()?;
    Ok(json!({ "exists": exists, "backedUp": backed_up }))
}

/// 乱数32バイトから24語を作る。既にあるときは作らない（上書きは restore の確認つき経路だけ）。
pub fn create(store: &dyn SeedStore) -> Result<(), String> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if store.get()?.is_some() { return Err("wallet_seed_exists".into()); }
    use rand::RngCore;
    let mut entropy = Secret(vec![0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut entropy.0);
    let mnemonic = bip39::Mnemonic::from_entropy(&entropy.0).map_err(|_| "wallet_seed_invalid".to_owned())?;
    let words = Words(Zeroizing::new(mnemonic.to_string()));
    store.set(words.as_str())?;
    store.set_backed_up(false)
}

pub fn reveal(store: &dyn SeedStore) -> Result<Words, String> {
    store.get()?.map(|w| Words(w)).ok_or_else(|| "wallet_seed_missing".to_owned())
}

pub fn mark_backed_up(store: &dyn SeedStore) -> Result<(), String> {
    if store.get()?.is_none() { return Err("wallet_seed_missing".into()); }
    store.set_backed_up(true)
}

/// 入力（空白の揺れ・大文字を許す）を12語か24語に整える。語表と検査用の末尾の符号が合わなければ拒否する。
pub fn normalize_words(input: &str) -> Result<Words, String> {
    let words: Vec<Zeroizing<String>> = input.split_whitespace().map(|word| Zeroizing::new(word.to_lowercase())).collect();
    if !ACCEPTED_WORD_COUNTS.contains(&words.len()) { return Err("wallet_seed_invalid".into()); }
    let joined = Words(Zeroizing::new(words.iter().map(|w| w.as_str()).collect::<Vec<_>>().join(" ")));
    bip39::Mnemonic::parse_in_normalized(bip39::Language::English, joined.as_str())
        .map_err(|_| "wallet_seed_invalid".to_owned())?;
    Ok(joined)
}

/// 復元。既にある24語と違うものに置き換えるかどうかは呼び出し側が確認ダイアログで決める。
pub fn restore(store: &dyn SeedStore, input: &str) -> Result<(), String> {
    restore_with(store, input, None)
}

/// 復元（パスフレーズつき）。前の語のパスフレーズは残さない（無ければ消す）。
pub fn restore_with(store: &dyn SeedStore, input: &str, passphrase: Option<&str>) -> Result<(), String> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let words = normalize_words(input)?;
    let passphrase = passphrase.filter(|p| !p.is_empty());
    // 既定の置き場（パスフレーズを持てない）に、パスフレーズつきを黙って入れない。
    if passphrase.is_some() || store.passphrase()?.is_some() { store.set_passphrase(passphrase)?; }
    store.set(words.as_str())?;
    // 本人が入力した語なので、書き写しは済んでいる。
    store.set_backed_up(true)
}

/// 置き換えになるか（既にあって、入力と違う）。
pub fn would_replace(store: &dyn SeedStore, input: &str) -> Result<bool, String> {
    would_replace_with(store, input, None)
}

/// 置き換えになるか（語かパスフレーズのどちらかが、いまのものと違う）。
pub fn would_replace_with(store: &dyn SeedStore, input: &str, passphrase: Option<&str>) -> Result<bool, String> {
    let words = normalize_words(input)?;
    let Some(current) = store.get()? else { return Ok(false) };
    let current_pass = store.passphrase()?;
    let same_pass = current_pass.as_deref().map(String::as_str).unwrap_or("") == passphrase.unwrap_or("");
    Ok(current.as_str() != words.as_str() || !same_pass)
}

/// BIP-39 の64バイトのシード（保管庫のパスフレーズがあればそれで、無ければ空）。
pub fn seed_bytes(store: &dyn SeedStore) -> Result<Secret, String> {
    let words = reveal(store)?;
    let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, words.as_str())
        .map_err(|_| "wallet_seed_invalid".to_owned())?;
    let passphrase = store.passphrase()?;
    let mut seed = mnemonic.to_seed(passphrase.as_deref().map(String::as_str).unwrap_or(""));
    let out = Secret(seed.to_vec());
    seed.zeroize();
    Ok(out)
}

/// The AI account (m/44'/60'/1'/0/0) of the device seed, EVM only. The seed never leaves this module, so the AI path gets an account and no seed (owner decision 2026-12-08, docs/hub-ai-economy/DESIGN.md).
pub(crate) fn ai_account() -> Result<crate::desktop_wallet::AiAccount, String> {
    let seed = seed_bytes(&KeyringStore)?;
    crate::desktop_wallet::derive_ai_account(&seed.0)
}

/// SLIP-0010（ed25519、硬化導出のみ）。`path` の各要素は硬化の印（0x8000_0000）を含まない添字。
pub fn slip10_ed25519(seed: &[u8], path: &[u32]) -> Result<Secret, String> {
    type Mac512 = Hmac<Sha512>;
    let mut mac = Mac512::new_from_slice(b"ed25519 seed").map_err(|_| "wallet_derive_failed".to_owned())?;
    mac.update(seed);
    let out = mac.finalize().into_bytes();
    let mut key = Secret(out[..32].to_vec());
    let mut chain = Secret(out[32..].to_vec());
    for index in path {
        if *index >= 0x8000_0000 { return Err("wallet_derive_failed".into()); }
        let mut mac = Mac512::new_from_slice(&chain.0).map_err(|_| "wallet_derive_failed".to_owned())?;
        mac.update(&[0u8]);
        mac.update(&key.0);
        mac.update(&(index | 0x8000_0000).to_be_bytes());
        let out = mac.finalize().into_bytes();
        key = Secret(out[..32].to_vec());
        chain = Secret(out[32..].to_vec());
    }
    Ok(key)
}

pub fn restore_replace_confirmation() -> (&'static str, &'static str) {
    (
        "24語を置き換えます",
        "いまの24語は、この端末から消えます。控えが無いと、そのソラナとビットコインは二度と動かせません。",
    )
}

#[cfg(test)]
pub struct MemStore {
    pub words: Mutex<Option<String>>,
    pub backed: Mutex<bool>,
    pub pass: Mutex<Option<String>>,
}

#[cfg(test)]
impl MemStore {
    pub fn new() -> Self { MemStore { words: Mutex::new(None), backed: Mutex::new(false), pass: Mutex::new(None) } }
    pub fn with(words: &str) -> Self { MemStore { words: Mutex::new(Some(words.to_owned())), backed: Mutex::new(false), pass: Mutex::new(None) } }
}

#[cfg(test)]
impl SeedStore for MemStore {
    fn get(&self) -> Result<Option<Zeroizing<String>>, String> { Ok(self.words.lock().unwrap().clone().map(Zeroizing::new)) }
    fn set(&self, words: &str) -> Result<(), String> { *self.words.lock().unwrap() = Some(words.to_owned()); Ok(()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(*self.backed.lock().unwrap()) }
    fn set_backed_up(&self, value: bool) -> Result<(), String> { *self.backed.lock().unwrap() = value; Ok(()) }
    fn passphrase(&self) -> Result<Option<Zeroizing<String>>, String> { Ok(self.pass.lock().unwrap().clone().map(Zeroizing::new)) }
    fn set_passphrase(&self, value: Option<&str>) -> Result<(), String> { *self.pass.lock().unwrap() = value.map(str::to_owned); Ok(()) }
}

#[cfg(test)]
pub const TEST_WORDS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

#[cfg(test)]
mod wallet_seed_tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
    fn unhex(text: &str) -> Vec<u8> { (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect() }

    #[test]
    fn wallet_slip10_master_vector_1() {
        // SLIP-0010 ed25519 test vector 1, seed 000102030405060708090a0b0c0d0e0f.
        let seed = unhex("000102030405060708090a0b0c0d0e0f");
        let master = slip10_ed25519(&seed, &[]).unwrap();
        assert_eq!(hex(&master.0), "2b4be7f19ee27bbf30c667b642d5f4aa69fd169872f8fc3059c08ebae2eb19e7");
        let child = slip10_ed25519(&seed, &[0]).unwrap();
        assert_eq!(hex(&child.0), "68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3");
        let deep = slip10_ed25519(&seed, &[0, 1, 2, 2, 1_000_000_000]).unwrap();
        assert_eq!(hex(&deep.0), "8f94d394a8e8fd6b1bc2f3f49f5c47e385281d5c17e65324b0f62483e37e8793");
    }

    #[test]
    fn wallet_seed_entry_names_split_debug_from_release() {
        if cfg!(debug_assertions) {
            assert!(SEED_ENTRY.ends_with("-dev") && BACKED_UP_ENTRY.ends_with("-dev"));
        } else {
            assert_eq!(SEED_ENTRY, "device-seed-bip39-v1");
            assert_eq!(BACKED_UP_ENTRY, "device-seed-backed-up-v1");
        }
    }

    #[test]
    fn wallet_slip10_rejects_pre_hardened_index() {
        assert!(slip10_ed25519(&[1; 16], &[0x8000_0000]).is_err());
    }

    #[test]
    fn wallet_seed_create_restore_and_status() {
        let store = MemStore::new();
        assert_eq!(status(&store).unwrap(), json!({"exists": false, "backedUp": false}));
        create(&store).unwrap();
        assert_eq!(status(&store).unwrap(), json!({"exists": true, "backedUp": false}));
        assert_eq!(create(&store).unwrap_err(), "wallet_seed_exists");
        let words = reveal(&store).unwrap();
        assert_eq!(words.as_str().split(' ').count(), WORD_COUNT);
        mark_backed_up(&store).unwrap();
        assert_eq!(status(&store).unwrap(), json!({"exists": true, "backedUp": true}));
        // 自分の24語を空白と大文字が崩れた形で戻せる。
        let messy = format!("  {}  ", words.as_str().to_uppercase().replace(' ', "\n"));
        let other = MemStore::new();
        restore(&other, &messy).unwrap();
        assert_eq!(other.get().unwrap().unwrap().as_str(), words.as_str());
        assert_eq!(status(&other).unwrap(), json!({"exists": true, "backedUp": true}));
    }

    #[test]
    fn wallet_seed_restore_rejects_bad_words() {
        let store = MemStore::new();
        // 12語は受ける（2026-12-12、取り込み）。13語・25語は受けない。
        assert!(restore(&MemStore::new(), TEST_WORDS_12).is_ok());
        assert!(restore(&store, &format!("{TEST_WORDS_12} about")).is_err());
        let bad_checksum = vec!["abandon"; 24].join(" ");
        assert!(restore(&store, &bad_checksum).is_err());
        let unknown = format!("{} zzzzzz", vec!["abandon"; 23].join(" "));
        assert!(restore(&store, &unknown).is_err());
        assert!(store.get().unwrap().is_none());
    }

    #[test]
    fn wallet_seed_would_replace_only_when_different() {
        let store = MemStore::new();
        create(&store).unwrap();
        let mine = reveal(&store).unwrap();
        assert!(!would_replace(&store, mine.as_str()).unwrap());
        let other = MemStore::new();
        create(&other).unwrap();
        let theirs = reveal(&other).unwrap();
        assert!(would_replace(&store, theirs.as_str()).unwrap());
    }

    #[test]
    fn wallet_seed_never_in_debug_output() {
        let store = MemStore::new();
        create(&store).unwrap();
        let words = reveal(&store).unwrap();
        let first = words.as_str().split(' ').next().unwrap().to_owned();
        let seed = seed_bytes(&store).unwrap();
        let shown = format!("{words:?} {seed:?} {:?}", slip10_ed25519(&seed.0, &[1]).unwrap());
        assert!(!shown.contains(&first) || first.len() < 4 || shown == "Words(..) Secret(..) Secret(..)");
        assert_eq!(shown, "Words(..) Secret(..) Secret(..)");
    }
}
