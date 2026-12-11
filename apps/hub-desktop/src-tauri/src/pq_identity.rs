//! 根鍵の耐量子の相棒（ML-DSA-65、NIST FIPS 204）。docs/hub-world-network/PQ-SIGNATURES.md。
//!
//! 長期署名（投稿・取り消し・移転・登録・メディア宣言）は、P-256 の署名と ML-DSA-65 の署名の両方を付ける（ハイブリッド）。
//! 秘密鍵は P-256 の根鍵と同じ端末の保管庫（`node-pq-identity`）に置き、サーバーへは出さない。保存するのは 32 バイトの種だけ。
//! 公開鍵は文書の PQ proof の verificationMethod（Multikey、multicodec 0x1211）に載り、Hub / Federation の登録で公開される。
//!
//! 検証側の規則（`portable_identity::verify_document` が使う）：作者が PQ 鍵を公開済みなら、両方の署名が通ること。
//! 公開前の（旧い）物は P-256 だけで通す。公開した後の日付で PQ proof が無い物は、格下げとして拒む。
//! 「公開済み」は、この端末が見た最初の有効なハイブリッド署名（または自分の鍵）で固定する（`observe`）。ここでの固定は指紋だけ。

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, Keypair, MlDsa65, Seed, Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const PUBLIC_KEY_BYTES: usize = 1952;
pub const SIGNATURE_BYTES: usize = 3309;
const MAX_PINS: usize = 20_000;

pub struct PqKey {
    signing: SigningKey<MlDsa65>,
}

impl PqKey {
    pub fn create() -> Self {
        let mut seed = [0_u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        Self::from_seed(&seed).expect("32 bytes")
    }

    pub fn from_seed(bytes: &[u8]) -> Option<Self> {
        let seed = Seed::try_from(bytes).ok()?;
        Some(Self { signing: SigningKey::<MlDsa65>::from_seed(&seed) })
    }

    /// 保管する形（種）。**秘密なので外へ出さない。**
    pub fn seed(&self) -> Vec<u8> {
        self.signing.to_seed().as_slice().to_vec()
    }

    pub fn public_bytes(&self) -> Vec<u8> {
        self.signing.verifying_key().encode().as_slice().to_vec()
    }

    pub fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        let signature: Signature<MlDsa65> = self.signing.try_sign(message).ok()?;
        Some(signature.encode().as_slice().to_vec())
    }
}

pub fn verify(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(encoded_key) = EncodedVerifyingKey::<MlDsa65>::try_from(public) else { return false };
    let Ok(encoded_signature) = EncodedSignature::<MlDsa65>::try_from(signature) else { return false };
    let Some(parsed) = Signature::<MlDsa65>::decode(&encoded_signature) else { return false };
    VerifyingKey::<MlDsa65>::decode(&encoded_key).verify(message, &parsed).is_ok()
}

/* ---------------------------------------------------------------- 公開済みの PQ 鍵（作者ごとの固定） */

#[derive(Clone, Serialize, Deserialize)]
struct Pin {
    /// 公開鍵の SHA-256（16 進）。
    fp: String,
    /// この日時より前の P-256 だけの物は、旧い物として通す（RFC 3339）。
    since: String,
}

#[derive(Default)]
struct State {
    map: BTreeMap<String, Pin>,
    path: Option<PathBuf>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn fingerprint(public: &[u8]) -> String {
    Sha256::digest(public).iter().map(|b| format!("{b:02x}")).collect()
}

fn instant(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value).ok().map(|t| t.timestamp_millis())
}

/// 起動時に呼ぶ。固定の一覧を読み、以後の変更をこのファイルへ書く。
pub fn init_pins(path: PathBuf) {
    let loaded: BTreeMap<String, Pin> = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    for (did, pin) in loaded {
        guard.map.entry(did).or_insert(pin);
    }
    guard.path = Some(path);
}

fn persist(guard: &State) {
    let Some(path) = &guard.path else { return };
    let Ok(bytes) = serde_json::to_vec(&guard.map) else { return };
    let temp = path.with_extension("tmp");
    if std::fs::write(&temp, bytes).is_ok() {
        let _ = std::fs::rename(&temp, path);
    }
}

/// 検証に通った PQ 鍵を作者に固定する。すでに別の鍵が固定されていれば false（鍵のすり替え）。
/// `created` は署名した proof の日時。同じ鍵なら、より古い日時で `since` を更新する。
pub fn observe(did: &str, public: &[u8], created: &str) -> bool {
    let fp = fingerprint(public);
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.map.get_mut(did) {
        Some(pin) if pin.fp != fp => false,
        Some(pin) => {
            if let (Some(new), Some(old)) = (instant(created), instant(&pin.since)) {
                if new < old {
                    pin.since = created.to_owned();
                    persist(&guard);
                }
            }
            true
        }
        None => {
            if guard.map.len() < MAX_PINS {
                guard.map.insert(did.to_owned(), Pin { fp, since: created.to_owned() });
                persist(&guard);
            }
            true
        }
    }
}

/// 作者が PQ 鍵を公開済みか。
pub fn is_published(did: &str) -> bool {
    state().lock().unwrap_or_else(|e| e.into_inner()).map.contains_key(did)
}

/// PQ proof の無い物を通してよいか。公開前なら通す。公開後でも、`created` が公開より前なら旧い物として通す。
pub fn legacy_allowed(did: &str, created: &str) -> bool {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.map.get(did) {
        None => true,
        Some(pin) => matches!((instant(created), instant(&pin.since)), (Some(c), Some(s)) if c < s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_signs_and_only_that_key_verifies_untampered_messages() {
        let key = PqKey::create();
        let other = PqKey::create();
        let signature = key.sign(b"hello").unwrap();
        assert_eq!(key.public_bytes().len(), PUBLIC_KEY_BYTES);
        assert_eq!(signature.len(), SIGNATURE_BYTES);
        assert!(verify(&key.public_bytes(), b"hello", &signature));
        assert!(!verify(&key.public_bytes(), b"hellp", &signature));
        assert!(!verify(&other.public_bytes(), b"hello", &signature));
        let mut bad = signature.clone();
        bad[100] ^= 1;
        assert!(!verify(&key.public_bytes(), b"hello", &bad));
        assert!(!verify(&key.public_bytes(), b"hello", &signature[..100]));
        assert!(!verify(&[0; 10], b"hello", &signature));
    }

    #[test]
    fn the_stored_seed_restores_the_same_key() {
        let key = PqKey::create();
        let again = PqKey::from_seed(&key.seed()).unwrap();
        assert_eq!(again.public_bytes(), key.public_bytes());
        assert!(PqKey::from_seed(&[1, 2, 3]).is_none());
    }

    #[test]
    fn a_pinned_key_cannot_be_swapped_and_legacy_objects_stop_at_the_cutoff() {
        let did = format!("did:key:zDnTest{}", uuid::Uuid::new_v4().simple());
        let (a, b) = (PqKey::create().public_bytes(), PqKey::create().public_bytes());
        assert!(!is_published(&did));
        assert!(legacy_allowed(&did, "2026-01-01T00:00:00.000Z"));
        assert!(observe(&did, &a, "2026-12-01T00:00:00.000Z"));
        assert!(is_published(&did));
        assert!(!observe(&did, &b, "2026-12-01T00:00:00.000Z"), "another key for the same author is refused");
        assert!(legacy_allowed(&did, "2026-11-30T23:59:59.000Z"), "older than the publication");
        assert!(!legacy_allowed(&did, "2026-12-01T00:00:00.000Z"));
        assert!(!legacy_allowed(&did, "not a date"));
        assert!(observe(&did, &a, "2026-11-01T00:00:00.000Z"), "an earlier hybrid object moves the cutoff back");
        assert!(!legacy_allowed(&did, "2026-11-15T00:00:00.000Z"));
        assert!(legacy_allowed(&did, "2026-10-31T00:00:00.000Z"));
    }
}
