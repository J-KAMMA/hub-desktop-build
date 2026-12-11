//! wallet_transfer.rs の試験。公式の試験ベクトル（BIP-39/44/84、SLIP-0010、Web3 Secret Storage v3）と、
//! 本人確認なしの拒否・置き換えの選択・改ざん・パスワードの失敗回数・Debug に秘密が出ないこと・呼び出し元の確認。

use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

use crate::wallet_seed::{MemStore, TEST_WORDS_12};

const WORDS_24_ART: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
const EVM_0: &str = "0x9858effd232b4033e47d90003d41ec34ecaeda94";
const SOL_0: &str = "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk";
const BTC_0: &str = "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu";
const LOW: KdfCost = KdfCost { log_n: 10, r: 8, p: 1 };

struct MemVault { key: Mutex<Option<[u8; 32]>>, backed: Mutex<bool>, seeds: MemStore }

impl MemVault {
    fn empty() -> Self { MemVault { key: Mutex::new(None), backed: Mutex::new(false), seeds: MemStore::new() } }
    fn with_key(key: [u8; 32]) -> Self { let v = Self::empty(); *v.key.lock().unwrap() = Some(key); v }
}

impl Vault for MemVault {
    fn evm_key(&self) -> Result<Option<Zeroizing<[u8; 32]>>, String> { Ok(self.key.lock().unwrap().map(Zeroizing::new)) }
    fn set_evm_key(&self, key: &[u8; 32]) -> Result<(), String> { *self.key.lock().unwrap() = Some(*key); Ok(()) }
    fn evm_backed_up(&self) -> Result<bool, String> { Ok(*self.backed.lock().unwrap()) }
    fn set_evm_backed_up(&self, value: bool) -> Result<(), String> { *self.backed.lock().unwrap() = value; Ok(()) }
    fn seeds(&self) -> &dyn SeedStore { &self.seeds }
}

/// 本人確認の見本。呼ばれた回数を数える。
struct MockAuth { answer: Result<(), &'static str>, calls: AtomicUsize }
impl MockAuth {
    fn ok() -> Self { MockAuth { answer: Ok(()), calls: AtomicUsize::new(0) } }
    fn unavailable() -> Self { MockAuth { answer: Err("os_auth_unavailable"), calls: AtomicUsize::new(0) } }
    fn declined() -> Self { MockAuth { answer: Err("os_auth_declined"), calls: AtomicUsize::new(0) } }
    fn calls(&self) -> usize { self.calls.load(Ordering::SeqCst) }
}
impl OsAuth for MockAuth {
    fn verify(&self, _reason: &str) -> Result<(), String> { self.calls.fetch_add(1, Ordering::SeqCst); self.answer.map_err(str::to_owned) }
}

fn unhex_vec(text: &str) -> Vec<u8> { unhex(text).unwrap() }
fn key_bytes(text: &str) -> [u8; 32] { unhex_fixed(text).unwrap() }

// ---- BIP-39 / BIP-44 / BIP-84 / SLIP-0010

#[test]
fn seed_import_derives_the_published_addresses_for_every_chain() {
    let material = material_from_seed(TEST_WORDS_12, None).unwrap();
    let addresses = material_addresses(&material).unwrap();
    assert_eq!(addresses["evm"], EVM_0, "BIP-44 m/44'/60'/0'/0/0");
    assert_eq!(addresses["sol"], SOL_0, "SLIP-0010 m/44'/501'/0'/0'");
    assert_eq!(addresses["btc"], BTC_0, "BIP-84 m/84'/0'/0'/0/0");
    assert!(material.evm_from_seed);
    // 空白・大文字の揺れは同じ語になる。
    let messy = material_from_seed(&format!("  {}\n", TEST_WORDS_12.to_uppercase()), Some("")).unwrap();
    assert_eq!(material_addresses(&messy).unwrap(), addresses);
}

#[test]
fn passphrase_follows_the_bip39_vectors_and_changes_every_address() {
    let seed = wallet_seed::seed_bytes(&Candidate { words: TEST_WORDS_12, passphrase: Some("TREZOR") }).unwrap();
    assert_eq!(hex_plain(&seed.0), "c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e53495531f09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04");
    let seed = wallet_seed::seed_bytes(&Candidate { words: WORDS_24_ART, passphrase: Some("TREZOR") }).unwrap();
    assert_eq!(hex_plain(&seed.0), "bda85446c68413707090a52022edd26a1c9462295029f2e60cd7c4f2bbd3097170af7a4d73245cafa9c3cca8d561a7c3de6f5d4a10be8ed2a5e608d68f92fcc8");
    let plain = material_addresses(&material_from_seed(TEST_WORDS_12, None).unwrap()).unwrap();
    let with = material_addresses(&material_from_seed(TEST_WORDS_12, Some("TREZOR")).unwrap()).unwrap();
    for chain in ["evm", "sol", "btc"] { assert_ne!(plain[chain], with[chain], "{chain}"); }
}

#[test]
fn seed_import_accepts_12_and_24_words_and_refuses_bad_checksums() {
    assert!(material_from_seed(WORDS_24_ART, None).is_ok());
    assert_eq!(material_from_seed(&vec!["abandon"; 12].join(" "), None).unwrap_err(), "wallet_seed_invalid");
    assert_eq!(material_from_seed(&format!("{TEST_WORDS_12} about"), None).unwrap_err(), "wallet_seed_invalid");
    assert!(material_from_seed(TEST_WORDS_12, Some(&"x".repeat(257))).is_err());
}

#[test]
fn evm_key_import_takes_64_hex_digits_only() {
    let key = "7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d";
    let a = material_from_evm_hex(key).unwrap();
    let b = material_from_evm_hex(&format!(" 0x{key}\n")).unwrap();
    assert_eq!(material_addresses(&a).unwrap(), material_addresses(&b).unwrap());
    assert!(!a.evm_from_seed && a.words.is_none());
    for bad in ["", "0x", &key[..63], &format!("{key}00"), &"0".repeat(64), &"f".repeat(64), "zz7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe"] {
        let error = material_from_evm_hex(bad).unwrap_err();
        assert_eq!(error, "wallet_key_invalid", "{bad}");
    }
}

// ---- Web3 Secret Storage v3（公式の試験ベクトル、パスワード testpassword。go-ethereum の accounts/keystore/testdata/v3_test_vector.json の wikipage_test_vector_scrypt / _pbkdf2 から写した。
// ethereum.org のページの scrypt の例は、RFC 7914 どおりの scrypt では中間値が再現できないので使わない）

const V3_KEY: &str = "7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d";
const V3_PBKDF2: &str = r#"{"crypto":{"cipher":"aes-128-ctr","cipherparams":{"iv":"6087dab2f9fdbbfaddc31a909735c1e6"},"ciphertext":"5318b4d5bcd28de64ee5559e671353e16f075ecae9f99c7a79a38af5f869aa46","kdf":"pbkdf2","kdfparams":{"c":262144,"dklen":32,"prf":"hmac-sha256","salt":"ae3cd4e7013836a3df6bd7241b12db061dbe2c6785853cce422d148a624ce0bd"},"mac":"517ead924a9d0dc3124507e3393d175ce3ff7c1e96529c6c555ce9e51205e9b2"},"id":"3198bc9c-6672-5ab3-d995-4942343ae5b6","version":3}"#;
const V3_SCRYPT: &str = r#"{"crypto":{"cipher":"aes-128-ctr","cipherparams":{"iv":"83dbcc02d8ccb40e466191a123791e0e"},"ciphertext":"d172bf743a674da9cdad04534d56926ef8358534d458fffccd4e6ad2fbde479c","kdf":"scrypt","kdfparams":{"dklen":32,"n":262144,"r":1,"p":8,"salt":"ab0c7876052600dd703518d6fc3fe8984592145b591fc8fb5c6d43190334ba19"},"mac":"2103ac29920d71da29f15d75b4a16dbe95cfd7ff8faea1056c33131d846e3097"},"id":"3198bc9c-6672-5ab3-d995-4942343ae5b6","version":3}"#;

/// RFC 7914 §12 の2つ目のベクトル（"password" / "NaCl", N=1024, r=8, p=16）の先頭32バイト。
#[test]
fn scrypt_matches_rfc_7914() {
    let dk = scrypt_key(b"password", b"NaCl", KdfCost { log_n: 10, r: 8, p: 16 }).unwrap();
    assert_eq!(hex_plain(dk.as_ref()), "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b373162");
}

#[test]
fn keystore_opens_the_official_pbkdf2_vector_and_refuses_the_out_of_spec_scrypt_one() {
    assert_eq!(hex_plain(keystore_decrypt(V3_PBKDF2, "testpassword").unwrap().as_ref()), V3_KEY);
    // geth の scrypt の例は r=1, N=2^18。RFC 7914 は N < 2^(16·r) を求めるので、RustCrypto の scrypt は受けない。
    // 実際に出回る鍵ファイル（geth・MetaMask・ethers）は r=8 で、それは往復の試験と RFC 7914 のベクトルで確かめている。
    assert_eq!(keystore_decrypt(V3_SCRYPT, "testpassword").unwrap_err(), "wallet_file_invalid");
    assert_eq!(keystore_decrypt(V3_PBKDF2, "testpassworD").unwrap_err(), "wallet_password_wrong");
}

#[test]
fn keystore_round_trip_wrong_password_and_tampering() {
    let key = key_bytes(V3_KEY);
    let text = keystore_encrypt(&key, "correct horse", LOW, [7; 32], [9; 16], uuid::Uuid::nil()).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["version"], 3);
    assert_eq!(value["crypto"]["kdf"], "scrypt");
    assert_eq!(value["crypto"]["kdfparams"]["n"], 1024);
    assert_eq!(format!("0x{}", value["address"].as_str().unwrap()), desktop_wallet::evm_address_of_bytes(&key).unwrap());
    assert!(!text.contains(V3_KEY), "the key is never in the file in the clear");
    assert_eq!(*keystore_decrypt(&text, "correct horse").unwrap(), key);
    assert_eq!(keystore_decrypt(&text, "correct hors").unwrap_err(), "wallet_password_wrong");
    let mut tampered = value.clone();
    let ct = tampered["crypto"]["ciphertext"].as_str().unwrap().to_owned();
    tampered["crypto"]["ciphertext"] = json!(format!("{}{}", if ct.starts_with('0') { "1" } else { "0" }, &ct[1..]));
    assert_eq!(keystore_decrypt(&tampered.to_string(), "correct horse").unwrap_err(), "wallet_password_wrong");
    let mut wrong_address = value.clone();
    wrong_address["address"] = json!("0000000000000000000000000000000000000001");
    assert_eq!(keystore_decrypt(&wrong_address.to_string(), "correct horse").unwrap_err(), "wallet_file_invalid");
    // 重すぎる費用・知らない暗号・版は開かない（パスワード違いとは区別する）。
    let mut heavy = value.clone();
    heavy["crypto"]["kdfparams"]["n"] = json!(1u64 << 24);
    assert_eq!(keystore_decrypt(&heavy.to_string(), "correct horse").unwrap_err(), "wallet_file_invalid");
    let mut cipher = value.clone();
    cipher["crypto"]["cipher"] = json!("aes-128-cbc");
    assert_eq!(keystore_decrypt(&cipher.to_string(), "correct horse").unwrap_err(), "wallet_file_invalid");
    let mut version = value;
    version["version"] = json!(4);
    assert_eq!(keystore_decrypt(&version.to_string(), "correct horse").unwrap_err(), "wallet_file_invalid");
    assert_eq!(keystore_decrypt(&"x".repeat(MAX_FILE_BYTES + 1), "a").unwrap_err(), "wallet_file_invalid");
}

// ---- 暗号化バックアップ

fn full_material() -> Material {
    let mut material = material_from_seed(TEST_WORDS_12, Some("TREZOR")).unwrap();
    material.evm_key = Some(Zeroizing::new(key_bytes(V3_KEY)));
    material.evm_from_seed = false;
    material
}

#[test]
fn backup_round_trip_wrong_password_and_tamper_detection() {
    let material = full_material();
    let text = backup_encrypt(&material, "a long password", LOW, [1; 32], [2; 12]).unwrap();
    for secret in [V3_KEY, "abandon", "TREZOR"] { assert!(!text.contains(secret), "{secret} in the clear"); }
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((value["format"].as_str(), value["version"].as_u64(), value["kdf"].as_str()), (Some(BACKUP_FORMAT), Some(1), Some("scrypt")));
    let back = backup_decrypt(&text, "a long password").unwrap();
    assert_eq!(material_addresses(&back).unwrap(), material_addresses(&material).unwrap());
    assert_eq!(back.words.as_deref().map(String::as_str), Some(TEST_WORDS_12));
    assert_eq!(back.passphrase.as_deref().map(String::as_str), Some("TREZOR"));
    assert!(!back.evm_from_seed);
    assert_eq!(backup_decrypt(&text, "a long passworD").unwrap_err(), "wallet_password_wrong");
    // 暗号文・nonce・見出し（AAD）のどれを変えても開かない。
    let sealed = B64.decode(value["ciphertext"].as_str().unwrap()).unwrap();
    for i in [0, sealed.len() / 2, sealed.len() - 1] {
        let mut flipped = sealed.clone();
        flipped[i] ^= 1;
        let mut tampered = value.clone();
        tampered["ciphertext"] = json!(B64.encode(&flipped));
        assert_eq!(backup_decrypt(&tampered.to_string(), "a long password").unwrap_err(), "wallet_password_wrong");
    }
    let mut nonce = value.clone();
    nonce["nonce"] = json!(B64.encode([3u8; 12]));
    assert_eq!(backup_decrypt(&nonce.to_string(), "a long password").unwrap_err(), "wallet_password_wrong");
    let mut cost = value.clone();
    cost["r"] = json!(7);
    assert_eq!(backup_decrypt(&cost.to_string(), "a long password").unwrap_err(), "wallet_password_wrong");
    let mut version = value.clone();
    version["version"] = json!(2);
    assert_eq!(backup_decrypt(&version.to_string(), "a long password").unwrap_err(), "wallet_file_invalid");
    let mut weak = value;
    weak["logN"] = json!(4);
    assert_eq!(backup_decrypt(&weak.to_string(), "a long password").unwrap_err(), "wallet_file_invalid");
}

#[test]
fn backup_with_only_one_part_and_nothing() {
    let only_key = Material { evm_key: Some(Zeroizing::new(key_bytes(V3_KEY))), ..Material::default() };
    let text = backup_encrypt(&only_key, "password!", LOW, [4; 32], [5; 12]).unwrap();
    let back = backup_decrypt(&text, "password!").unwrap();
    assert!(back.words.is_none() && back.evm_key.is_some());
    assert_eq!(backup_encrypt(&Material::default(), "password!", LOW, [4; 32], [5; 12]).unwrap_err(), "wallet_nothing_to_export");
}

// ---- 本人確認

#[test]
fn nothing_is_revealed_or_exported_without_os_auth() {
    let vault = MemVault::with_key(key_bytes(V3_KEY));
    wallet_seed::restore(vault.seeds(), TEST_WORDS_12).unwrap();
    for auth in [MockAuth::unavailable(), MockAuth::declined()] {
        let expected = auth.answer.unwrap_err();
        for kind in [RevealKind::Seed, RevealKind::EvmKey, RevealKind::SolKey] {
            assert_eq!(reveal(&vault, &auth, kind).unwrap_err(), expected);
        }
        for kind in [FileKind::Keystore, FileKind::Backup] {
            assert_eq!(export_file(&vault, &auth, kind, "password!", LOW).unwrap_err(), expected);
        }
        assert_eq!(auth.calls(), 5);
    }
    assert!(!vault.evm_backed_up().unwrap(), "a refused reveal marks nothing");
}

#[test]
fn reveal_after_os_auth_returns_each_format() {
    let vault = MemVault::with_key(key_bytes(V3_KEY));
    let auth = MockAuth::ok();
    assert_eq!(reveal(&vault, &auth, RevealKind::Seed).unwrap_err(), "wallet_seed_missing");
    assert_eq!(auth.calls(), 0, "no prompt for something that does not exist");
    wallet_seed::restore_with(vault.seeds(), TEST_WORDS_12, Some("TREZOR")).unwrap();
    let (words, passphrase) = reveal(&vault, &auth, RevealKind::Seed).unwrap();
    assert_eq!((words.as_str(), passphrase), (TEST_WORDS_12, true));
    let (key, _) = reveal(&vault, &auth, RevealKind::EvmKey).unwrap();
    assert_eq!(key.as_str(), format!("0x{V3_KEY}"));
    assert!(vault.evm_backed_up().unwrap());
    // SOL の鍵は64バイト（秘密32 + 公開32）。後半は公開鍵 = アドレス。
    let (sol, _) = reveal(&vault, &auth, RevealKind::SolKey).unwrap();
    let bytes = bs58::decode(sol.as_str()).into_vec().unwrap();
    assert_eq!(bytes.len(), 64);
    let address = material_addresses(&material_from_seed(TEST_WORDS_12, Some("TREZOR")).unwrap()).unwrap()["sol"].as_str().unwrap().to_owned();
    assert_eq!(bs58::encode(&bytes[32..]).into_string(), address);
    let empty = MemVault::empty();
    assert_eq!(reveal(&empty, &auth, RevealKind::EvmKey).unwrap_err(), "wallet_key_missing");
}

#[test]
fn export_files_open_again_and_check_the_password_first() {
    let vault = MemVault::with_key(key_bytes(V3_KEY));
    wallet_seed::restore(vault.seeds(), TEST_WORDS_12).unwrap();
    let auth = MockAuth::ok();
    assert_eq!(export_file(&vault, &auth, FileKind::Backup, "short", LOW).unwrap_err(), "wallet_password_short");
    assert_eq!(auth.calls(), 0);
    let (keystore, name) = export_file(&vault, &auth, FileKind::Keystore, "password!", LOW).unwrap();
    assert!(name.starts_with("hub-wallet-") && name.ends_with(".json"));
    assert_eq!(*keystore_decrypt(&keystore, "password!").unwrap(), key_bytes(V3_KEY));
    let (backup, _) = export_file(&vault, &auth, FileKind::Backup, "password!", LOW).unwrap();
    assert_eq!(material_addresses(&backup_decrypt(&backup, "password!").unwrap()).unwrap(), vault_addresses(&vault).unwrap());
    *vault.seeds.backed.lock().unwrap() = false;
    mark_exported(&vault, FileKind::Backup).unwrap();
    assert!(vault.evm_backed_up().unwrap() && vault.seeds().backed_up().unwrap());
}

// ---- 取り込みの保存

#[test]
fn import_into_an_empty_wallet_needs_no_prompt_and_saves_the_previewed_addresses() {
    let vault = MemVault::empty();
    let auth = MockAuth::unavailable();
    let material = material_from_seed(TEST_WORDS_12, None).unwrap();
    let shown = preview(&vault, &material).unwrap();
    assert_eq!(shown["replaces"], json!({"evm": false, "seed": false, "evmIfKept": false}));
    let saved = commit(&vault, &auth, &material, false, false).unwrap();
    assert_eq!(saved["addresses"], shown["addresses"]);
    assert_eq!(saved["addresses"]["evm"], EVM_0);
    assert_eq!(auth.calls(), 0);
    assert!(vault.seeds().backed_up().unwrap() && vault.evm_backed_up().unwrap());
}

#[test]
fn import_over_an_existing_wallet_needs_os_auth_and_an_explicit_replace() {
    let vault = MemVault::with_key(key_bytes(V3_KEY));
    let other = material_from_seed(TEST_WORDS_12, None).unwrap();
    assert_eq!(preview(&vault, &other).unwrap()["current"]["evm"], json!({"exists": true, "backedUp": false}));
    // 置き換えになるのに replace が無い → 断る（本人確認の前）。
    let auth = MockAuth::ok();
    assert_eq!(commit(&vault, &auth, &other, false, false).unwrap_err(), "wallet_import_choice_required");
    assert_eq!(auth.calls(), 0);
    // 本人確認が通らない → 何も変わらない。
    for refused in [MockAuth::unavailable(), MockAuth::declined()] {
        assert!(commit(&vault, &refused, &other, true, false).is_err());
        assert_eq!(*vault.key.lock().unwrap(), Some(key_bytes(V3_KEY)));
        assert!(vault.seeds().get().unwrap().is_none());
    }
    // いまの EVM の鍵を残す選択: 語だけ入り、EVM は元のまま。
    commit(&vault, &auth, &other, false, true).unwrap();
    assert_eq!(*vault.key.lock().unwrap(), Some(key_bytes(V3_KEY)));
    assert_eq!(vault_addresses(&vault).unwrap()["sol"], SOL_0);
    assert_eq!(auth.calls(), 1, "the wallet existed, so even a non-replacing import asked");
    // 置き換え: EVM もアカウント0になる。
    commit(&vault, &auth, &other, true, false).unwrap();
    assert_eq!(vault_addresses(&vault).unwrap()["evm"], EVM_0);
    // 同じ語の取り込みは置き換えにならない（パスフレーズが違えば置き換え）。
    assert_eq!(replaces(&vault, &other, false).unwrap(), (false, false));
    let with_pass = material_from_seed(TEST_WORDS_12, Some("TREZOR")).unwrap();
    assert_eq!(replaces(&vault, &with_pass, true).unwrap(), (false, true));
    assert_eq!(commit(&vault, &auth, &with_pass, false, true).unwrap_err(), "wallet_import_choice_required");
}

#[test]
fn a_plain_seed_import_clears_an_earlier_passphrase() {
    let vault = MemVault::empty();
    let auth = MockAuth::ok();
    commit(&vault, &auth, &material_from_seed(TEST_WORDS_12, Some("TREZOR")).unwrap(), false, false).unwrap();
    assert!(vault.seeds().passphrase().unwrap().is_some());
    commit(&vault, &auth, &material_from_seed(TEST_WORDS_12, None).unwrap(), true, false).unwrap();
    assert!(vault.seeds().passphrase().unwrap().is_none());
    assert_eq!(vault_addresses(&vault).unwrap()["btc"], BTC_0);
}

// ---- パスワードの失敗の回数

#[test]
fn failed_passwords_are_rate_limited_and_reset_on_success() {
    let attempts = Mutex::new(Attempts::new());
    let t0 = Instant::now();
    let wrong = || -> Result<(), String> { Err("wallet_password_wrong".into()) };
    for _ in 0..2 { assert!(with_attempts(&attempts, t0, wrong).is_err()); assert!(attempts.lock().unwrap().check(t0).is_ok()); }
    assert!(with_attempts(&attempts, t0, wrong).is_err());
    let locked = with_attempts(&attempts, t0, || Ok::<_, String>(())).unwrap_err();
    assert!(locked.starts_with("wallet_password_locked:"), "{locked}");
    assert!(attempts.lock().unwrap().check(t0 + Duration::from_secs(29)).is_err());
    assert!(attempts.lock().unwrap().check(t0 + Duration::from_secs(30)).is_ok());
    // 次の失敗は倍の60秒。形式の誤りは回数に入れない。
    let t1 = t0 + Duration::from_secs(30);
    assert!(with_attempts(&attempts, t1, wrong).is_err());
    assert!(attempts.lock().unwrap().check(t1 + Duration::from_secs(59)).is_err());
    let t2 = t1 + Duration::from_secs(60);
    assert!(with_attempts(&attempts, t2, || -> Result<(), String> { Err("wallet_file_invalid".into()) }).is_err());
    assert!(attempts.lock().unwrap().check(t2).is_ok());
    with_attempts(&attempts, t2, || Ok::<_, String>(())).unwrap();
    assert_eq!(attempts.lock().unwrap().failures, 0);
    let mut many = Attempts::new();
    for _ in 0..40 { many.failed(t0); }
    assert!(many.check(t0 + Duration::from_secs(3600)).is_ok(), "capped at one hour");
}

// ---- 秘密が Debug・誤り・ログに出ない

#[test]
fn secrets_never_appear_in_debug_or_error_text() {
    let material = full_material();
    assert_eq!(format!("{material:?}"), "Material(..)");
    let shown = format!("{:?} {:?}", wallet_seed::normalize_words(TEST_WORDS_12).unwrap(), wallet_seed::Secret(vec![1, 2, 3]));
    assert_eq!(shown, "Words(..) Secret(..)");
    let wrong_key = format!("{V3_KEY}ff");
    let errors = [
        material_from_evm_hex(&wrong_key).unwrap_err(),
        material_from_seed(&format!("{TEST_WORDS_12} zoo"), Some("TREZOR")).unwrap_err(),
        keystore_decrypt(V3_PBKDF2, "nope").unwrap_err(),
        backup_decrypt("{\"format\":\"x\"}", "nope").unwrap_err(),
    ];
    for error in errors {
        assert!(error.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c == ':' || c.is_ascii_digit()), "{error}");
        for secret in ["abandon", "TREZOR", &V3_KEY[..16], "nope"] { assert!(!error.contains(secret)); }
    }
    // 本番の源（試験を除く）にログの出力が無い。
    let source = include_str!("wallet_transfer.rs");
    let production = source.split("#[cfg(test)]").next().unwrap();
    for needle in ["println!", "eprintln!", "dbg!", "log::info", "log::warn", "log::debug", "log::error", "tracing::", "format!(\"{:?}", "{secret}", "{words}", "{password}"] {
        assert!(!production.contains(needle), "{needle}");
    }
    // Hub やほかのサーバーへ出す口が無い。
    for needle in ["reqwest", "hub_client", "http://", "https://", "wallet_net"] { assert!(!production.contains(needle), "{needle}"); }
}

// ---- 呼び出し元の確認

#[test]
fn every_command_checks_the_bundled_main_window_first() {
    let source = include_str!("wallet_transfer.rs");
    let production = source.split("#[cfg(test)]").next().unwrap();
    let commands: Vec<&str> = production.split("#[tauri::command]").skip(1).collect();
    assert_eq!(commands.len(), 9);
    for command in commands {
        let body = &command[command.find('{').unwrap() + 1..];
        let first = body.trim_start().lines().next().unwrap().trim();
        assert_eq!(first, "main_only(&window)?;", "{}", command.lines().next().unwrap());
    }
    assert!(production.contains("fn main_only(window: &tauri::Webview) -> Result<(), String> { crate::wallet_native_only(window) }"));
    // 命令の登録は lib.rs にあり、どれも同じ名前で1回ずつ。
    let lib = include_str!("lib.rs");
    for name in ["wallet_transfer_status", "wallet_export_reveal", "wallet_export_hide", "wallet_export_copy", "wallet_export_file", "wallet_import_preview", "wallet_import_file_preview", "wallet_import_commit", "wallet_import_cancel"] {
        assert_eq!(lib.matches(&format!("wallet_transfer::{name},")).count(), 1, "{name}");
    }
}

#[test]
fn kinds_are_a_closed_list() {
    assert!(RevealKind::parse("seed").is_ok() && RevealKind::parse("evm_key").is_ok() && RevealKind::parse("sol_key").is_ok());
    assert!(RevealKind::parse("btc_key").is_err() && RevealKind::parse("").is_err());
    assert!(FileKind::parse("keystore").is_ok() && FileKind::parse("backup").is_ok() && FileKind::parse("csv").is_err());
    assert_eq!(check_new_password("1234567").unwrap_err(), "wallet_password_short");
    assert!(check_new_password("12345678").is_ok());
    assert!(check_new_password(&"x".repeat(1025)).is_err());
    let _ = unhex_vec("00");
}
