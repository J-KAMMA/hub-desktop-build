//! 持ち運べる身元（docs/hub-decentralization/DESIGN.md 2.3）の Desktop 側。
//!
//! 根鍵は Personal Node の身元鍵（P-256、`node_identity.rs`）そのもの。端末の保管庫から出ない。
//! このモジュールが外へ出すのは **公開鍵（did:key）と、鍵が署名した文書だけ**。秘密鍵は返さない。
//!
//! 署名は W3C Data Integrity の `ecdsa-jcs-2019`（RFC 8785 の正規化 JSON）。`apps/hub/lib/portable-identity.ts` と
//! `apps/federation/src/identity.ts` が同じ文書を検証する。互換は下の試験ベクトルで縛る。
//!
//! 根鍵はログイン資格にも、ウォレット鍵にも、Identity の assertion にも使わない（AGENTS.md）。
//! 署名するのは次の2種類の文書だけで、任意の文書への署名は受け付けない。
//!   - 公開鍵の登録文（`HubRootKeyRegistration`）
//!   - 移転宣言（`Move`、actor = object = 旧 actor）
//!
//! lib.rs への登録（このモジュールでは編集しない）:
//!   mod portable_identity;
//!   .invoke_handler の一覧に
//!     portable_identity::portable_identity_public,
//!     portable_identity::portable_identity_sign_registration,
//!     portable_identity::portable_identity_sign_move,

use crate::node_identity::PublicKeyJwk;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const DID_KEY_PREFIX: &str = "did:key:";
const MULTICODEC_P256_PUB: [u8; 2] = [0x80, 0x24];
const AS_CONTEXT: &str = "https://www.w3.org/ns/activitystreams";
const DATA_INTEGRITY_CONTEXT: &str = "https://w3id.org/security/data-integrity/v2";
const CRYPTOSUITE: &str = "ecdsa-jcs-2019";
/// 耐量子の proof（ML-DSA-65）。W3C Data Integrity の ML-DSA 暗号スイートの命名に合わせる（docs/hub-world-network/PQ-SIGNATURES.md）。
pub const PQ_CRYPTOSUITE: &str = "mldsa65-jcs-2024";
/// multicodec mldsa-65-pub（0x1211）の varint。
const MULTICODEC_MLDSA65_PUB: [u8; 2] = [0x91, 0x24];

/* ---------------------------------------------------------------- base58btc / did:key */

pub fn base58_encode(bytes: &[u8]) -> String {
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    // 大きな整数を 58 進に直す（筆算）。
    let mut digits: Vec<u8> = Vec::new();
    for byte in bytes {
        let mut carry = u32::from(*byte);
        for digit in digits.iter_mut() {
            carry += u32::from(*digit) << 8;
            *digit = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let mut out = String::with_capacity(zeros + digits.len());
    out.extend(std::iter::repeat('1').take(zeros));
    out.extend(digits.iter().rev().map(|digit| ALPHABET[usize::from(*digit)] as char));
    out
}

pub fn base58_decode(value: &str) -> Option<Vec<u8>> {
    let ones = value.bytes().take_while(|byte| *byte == b'1').count();
    let mut bytes: Vec<u8> = Vec::new();
    for character in value.bytes() {
        let index = ALPHABET.iter().position(|candidate| *candidate == character)?;
        let mut carry = index as u32;
        for byte in bytes.iter_mut() {
            carry += u32::from(*byte) * 58;
            *byte = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    let mut out = vec![0_u8; ones];
    out.extend(bytes.iter().rev());
    Some(out)
}

/// 公開鍵 JWK から did:key（P-256、圧縮点）を作る。座標が 32 バイトでなければ None。
pub fn did_key_from_jwk(jwk: &PublicKeyJwk) -> Option<String> {
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return None;
    }
    let x = URL_SAFE_NO_PAD.decode(&jwk.x).ok()?;
    let y = URL_SAFE_NO_PAD.decode(&jwk.y).ok()?;
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    let mut payload = Vec::with_capacity(35);
    payload.extend_from_slice(&MULTICODEC_P256_PUB);
    payload.push(if y[31] & 1 == 1 { 3 } else { 2 });
    payload.extend_from_slice(&x);
    Some(format!("{DID_KEY_PREFIX}z{}", base58_encode(&payload)))
}

pub fn jwk_from_did_key(did: &str) -> Option<PublicKeyJwk> {
    let multibase = did.strip_prefix(DID_KEY_PREFIX)?.strip_prefix('z')?;
    let bytes = base58_decode(multibase)?;
    if bytes.len() != 35 || bytes[..2] != MULTICODEC_P256_PUB {
        return None;
    }
    // 曲線上にない点は from_sec1_bytes が拒む。
    let verifying = VerifyingKey::from_sec1_bytes(&bytes[2..]).ok()?;
    let point = verifying.to_encoded_point(false);
    Some(PublicKeyJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: URL_SAFE_NO_PAD.encode(point.x()?),
        y: URL_SAFE_NO_PAD.encode(point.y()?),
    })
}

/* ---------------------------------------------------------------- RFC 8785 */

fn utf16_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// 正規化 JSON。キーは UTF-16 コード単位順、空白なし。数値と文字列は serde_json の既定の書き方
/// （ES の JSON.stringify と一致する範囲）。
pub fn jcs(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|left, right| utf16_cmp(left, right));
            let parts: Vec<String> = keys
                .into_iter()
                .map(|key| format!("{}:{}", Value::String(key.clone()), jcs(&map[key])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => format!("[{}]", items.iter().map(jcs).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

/* ---------------------------------------------------------------- Data Integrity ecdsa-jcs-2019 */

fn proof_config_for(document: &Map<String, Value>, suite: &str, method: &str, created: &str) -> Value {
    let mut config = Map::new();
    if let Some(context) = document.get("@context") {
        config.insert("@context".into(), context.clone());
    }
    config.insert("type".into(), json!("DataIntegrityProof"));
    config.insert("cryptosuite".into(), json!(suite));
    config.insert("created".into(), json!(created));
    config.insert("verificationMethod".into(), json!(method));
    config.insert("proofPurpose".into(), json!("assertionMethod"));
    Value::Object(config)
}

fn proof_config(document: &Map<String, Value>, did: &str, created: &str) -> Value {
    let fragment = did.strip_prefix(DID_KEY_PREFIX).unwrap_or(did);
    proof_config_for(document, CRYPTOSUITE, &format!("{did}#{fragment}"), created)
}

/// ML-DSA-65 の公開鍵の Multikey 表記（`z` + base58btc(0x91 0x24 + 鍵)）。actor の assertionMethod と PQ proof の fragment に使う。
pub fn pq_multibase(public: &[u8]) -> String {
    let mut payload = Vec::with_capacity(2 + public.len());
    payload.extend_from_slice(&MULTICODEC_MLDSA65_PUB);
    payload.extend_from_slice(public);
    format!("z{}", base58_encode(&payload))
}

pub fn pq_public_from_multibase(value: &str) -> Option<Vec<u8>> {
    let bytes = base58_decode(value.strip_prefix('z')?)?;
    (bytes.len() == 2 + crate::pq_identity::PUBLIC_KEY_BYTES && bytes[..2] == MULTICODEC_MLDSA65_PUB).then(|| bytes[2..].to_vec())
}

fn hash_data(document: &Map<String, Value>, config: &Value) -> Vec<u8> {
    let mut data = Sha256::digest(jcs(config).as_bytes()).to_vec();
    data.extend_from_slice(&Sha256::digest(jcs(&Value::Object(document.clone())).as_bytes()));
    data
}

/// 文書に proof を付けて返す。署名は `sign`（バイト列 → 64 バイトの r||s）に頼む。秘密鍵はここに来ない。
pub fn sign_document(
    sign: &dyn Fn(&[u8]) -> Option<[u8; 64]>,
    did: &str,
    document: Value,
    created: &str,
) -> Option<Value> {
    let mut plain = document.as_object()?.clone();
    plain.remove("proof");
    let config = proof_config(&plain, did, created);
    let signature = sign(&hash_data(&plain, &config))?;
    let mut proof = config.as_object()?.clone();
    proof.insert("proofValue".into(), json!(format!("z{}", base58_encode(&signature))));
    plain.insert("proof".into(), Value::Object(proof));
    Some(Value::Object(plain))
}

/// ハイブリッド署名。P-256 の proof に加え、`pq` があれば ML-DSA-65 の proof を付け、`proof` は 2 つの配列（Data Integrity の proof set）になる。
/// `pq` が None なら従来どおりの単独の proof。どちらの署名も、proof を除いた同じ文書に対して独立に付く。
pub fn sign_document_hybrid(
    sign: &dyn Fn(&[u8]) -> Option<[u8; 64]>,
    pq: Option<&crate::pq_identity::PqKey>,
    did: &str,
    document: Value,
    created: &str,
) -> Option<Value> {
    let classical = sign_document(sign, did, document, created)?;
    let Some(pq) = pq else { return Some(classical) };
    let mut plain = classical.as_object()?.clone();
    let first = plain.remove("proof")?;
    let method = format!("{did}#{}", pq_multibase(&pq.public_bytes()));
    let config = proof_config_for(&plain, PQ_CRYPTOSUITE, &method, created);
    let signature = pq.sign(&hash_data(&plain, &config))?;
    let mut proof = config.as_object()?.clone();
    proof.insert("proofValue".into(), json!(format!("z{}", base58_encode(&signature))));
    plain.insert("proof".into(), Value::Array(vec![first, Value::Object(proof)]));
    Some(Value::Object(plain))
}

fn proof_text<'a>(proof: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    proof.get(key).and_then(Value::as_str)
}

fn proof_common_ok(proof: &Map<String, Value>, suite: &str) -> bool {
    proof_text(proof, "type") == Some("DataIntegrityProof")
        && proof_text(proof, "cryptosuite") == Some(suite)
        && proof_text(proof, "proofPurpose") == Some("assertionMethod")
        && proof_text(proof, "created").is_some()
}

fn proof_config_of(proof: &Map<String, Value>) -> Value {
    Value::Object(proof.iter().filter(|(key, _)| key.as_str() != "proofValue").map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// P-256 の proof を検証し、通れば署名者の did を返す。
fn verify_p256_proof(plain: &Map<String, Value>, proof: &Map<String, Value>, expected_did: Option<&str>) -> Option<String> {
    if !proof_common_ok(proof, CRYPTOSUITE) {
        return None;
    }
    let (method, value) = (proof_text(proof, "verificationMethod")?, proof_text(proof, "proofValue")?);
    let mut parts = method.split('#');
    let did = parts.next().unwrap_or_default();
    let fragment = parts.next();
    if parts.next().is_some() || fragment.is_some_and(|f| Some(f) != did.strip_prefix(DID_KEY_PREFIX)) {
        return None;
    }
    if expected_did.is_some_and(|expected| expected != did) {
        return None;
    }
    let jwk = jwk_from_did_key(did)?;
    let (Ok(x), Ok(y)) = (URL_SAFE_NO_PAD.decode(&jwk.x), URL_SAFE_NO_PAD.decode(&jwk.y)) else { return None };
    let mut point = [0_u8; 65];
    point[0] = 4;
    point[1..33].copy_from_slice(&x);
    point[33..].copy_from_slice(&y);
    let verifying = VerifyingKey::from_sec1_bytes(&point).ok()?;
    let signature_bytes = value.strip_prefix('z').and_then(base58_decode)?;
    let signature = Signature::from_slice(&signature_bytes).ok()?;
    verifying.verify(&hash_data(plain, &proof_config_of(proof)), &signature).ok()?;
    Some(did.to_owned())
}

/// ML-DSA-65 の proof を検証し、通れば（PQ 公開鍵）を返す。署名者の did（`#` の前）は P-256 の proof と同じでなければならない。
fn verify_pq_proof(plain: &Map<String, Value>, proof: &Map<String, Value>, did: &str) -> Option<Vec<u8>> {
    if !proof_common_ok(proof, PQ_CRYPTOSUITE) {
        return None;
    }
    let (method, value) = (proof_text(proof, "verificationMethod")?, proof_text(proof, "proofValue")?);
    let (method_did, fragment) = method.split_once('#')?;
    if method_did != did {
        return None;
    }
    let public = pq_public_from_multibase(fragment)?;
    let signature = value.strip_prefix('z').and_then(base58_decode)?;
    crate::pq_identity::verify(&public, &hash_data(plain, &proof_config_of(proof)), &signature).then_some(public)
}

/// 検証する。expected_did を渡すと、その鍵の署名だけを通す。
///
/// `proof` は 1 つ（P-256 のみ、旧形式）か、P-256 と ML-DSA-65 の 2 つの配列。規則（PQ-SIGNATURES.md）：
///   - P-256 の署名は必ず通る。PQ proof があれば、それも通り、その鍵が作者に固定された鍵と同じであること。
///   - PQ proof が無い物は、作者が PQ 鍵を公開済みなら、その公開より前の日付のものだけ通す（格下げの拒否）。
/// 通った PQ 鍵は、この呼び出しで作者に固定される（`pq_identity::observe`）。
pub fn verify_document(document: &Value, expected_did: Option<&str>) -> bool {
    let Some(object) = document.as_object() else { return false };
    let mut plain = object.clone();
    let Some(raw) = plain.remove("proof") else { return false };
    let proofs: Vec<&Map<String, Value>> = match &raw {
        Value::Object(single) => vec![single],
        Value::Array(list) if (1..=2).contains(&list.len()) => {
            let objects: Vec<&Map<String, Value>> = list.iter().filter_map(Value::as_object).collect();
            if objects.len() != list.len() {
                return false;
            }
            objects
        }
        _ => return false,
    };
    let (mut classical, mut pq) = (None, None);
    for proof in proofs {
        match proof_text(proof, "cryptosuite") {
            Some(CRYPTOSUITE) if classical.is_none() => classical = Some(proof),
            Some(PQ_CRYPTOSUITE) if pq.is_none() => pq = Some(proof),
            _ => return false,
        }
    }
    let Some(classical) = classical else { return false };
    let Some(did) = verify_p256_proof(&plain, classical, expected_did) else { return false };
    let created = proof_text(classical, "created").unwrap_or_default();
    match pq {
        None => crate::pq_identity::legacy_allowed(&did, created),
        Some(pq_proof) => match verify_pq_proof(&plain, pq_proof, &did) {
            Some(public) => crate::pq_identity::observe(&did, &public, proof_text(pq_proof, "created").unwrap_or(created)),
            None => false,
        },
    }
}

/// 文書に付いた PQ 公開鍵（Multikey）。登録で Hub / Federation へ公開する値の取り出し用。PQ proof が無ければ None。
pub fn pq_public_of(document: &Value) -> Option<Vec<u8>> {
    let proofs = match document.get("proof")? {
        Value::Array(list) => list.iter().filter_map(Value::as_object).collect::<Vec<_>>(),
        _ => return None,
    };
    let proof = proofs.into_iter().find(|p| proof_text(p, "cryptosuite") == Some(PQ_CRYPTOSUITE))?;
    pq_public_from_multibase(proof_text(proof, "verificationMethod")?.split_once('#')?.1)
}

/* ---------------------------------------------------------------- 署名してよい文書（この 2 種類だけ） */

fn http_url(value: &str) -> bool {
    value.len() <= 2048
        && (value.starts_with("https://") || value.starts_with("http://"))
        && !value.contains(['#', ' ', '\n'])
        && !value[value.find("://").map_or(0, |at| at + 3)..].split('/').next().unwrap_or_default().contains('@')
}

pub fn registration_statement(actor: &str, did: &str, issued_at: &str) -> Option<Value> {
    http_url(actor).then(|| {
        json!({
            "@context": [AS_CONTEXT, DATA_INTEGRITY_CONTEXT],
            "type": "HubRootKeyRegistration",
            "actor": actor,
            "rootKey": did,
            "issuedAt": issued_at,
        })
    })
}

pub fn move_statement(old_actor: &str, new_actor: &str, published: &str, id: &str) -> Option<Value> {
    (http_url(old_actor) && http_url(new_actor) && old_actor != new_actor && http_url(id)).then(|| {
        json!({
            "@context": [AS_CONTEXT, DATA_INTEGRITY_CONTEXT],
            "id": id,
            "type": "Move",
            "actor": old_actor,
            "object": old_actor,
            "target": new_actor,
            "published": published,
        })
    })
}

/// 根鍵の更新文（docs/hub-decentralization/KEY_ROTATION.md）。前の鍵が次の鍵を名指しする。署名は前の鍵で付ける。
/// `nonce` は 16〜64 文字の [A-Za-z0-9_-]。2 つの鍵は別々の did:key でなければならない。
pub fn rotation_statement(actor: &str, previous_key: &str, new_key: &str, issued_at: &str, nonce: &str) -> Option<Value> {
    let nonce_ok = (16..=64).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let keys_ok = previous_key != new_key
        && jwk_from_did_key(previous_key).is_some()
        && jwk_from_did_key(new_key).is_some();
    (http_url(actor) && nonce_ok && keys_ok).then(|| {
        json!({
            "@context": [AS_CONTEXT, DATA_INTEGRITY_CONTEXT],
            "type": "HubRootKeyRotation",
            "actor": actor,
            "previousKey": previous_key,
            "newKey": new_key,
            "issuedAt": issued_at,
            "nonce": nonce,
        })
    })
}

/* ---------------------------------------------------------------- Tauri コマンド */

fn guard(window: &tauri::Webview) -> Result<(), String> {
    let url = window.url().map_err(|_| "native_window_required")?;
    if !crate::local_pairing_address(window.label(), &url) {
        return Err("native_window_required".into());
    }
    Ok(())
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 公開してよい根鍵。画面に「公開している根鍵」として出す。
#[tauri::command]
pub async fn portable_identity_public(
    window: tauri::Webview,
    runner: tauri::State<'_, Arc<crate::RunnerState>>,
) -> Result<Value, String> {
    guard(&window)?;
    let node = runner.node.as_ref().ok_or("portable_identity_unavailable")?;
    let (jwk, _) = node.public_identity().ok_or("portable_identity_unavailable")?;
    let did = did_key_from_jwk(&jwk).ok_or("portable_identity_unavailable")?;
    // The ML-DSA-65 public key published next to it (null until the device has created one). Public key only.
    let pq = node.pq_key().map(|key| pq_multibase(&key.public_bytes()));
    Ok(json!({ "didKey": did, "publicKeyJwk": jwk, "pqKey": pq }))
}

/// 新しい家（または今の Hub）の actor に、この根鍵を公開するための登録文に署名する。
#[tauri::command]
pub async fn portable_identity_sign_registration(
    window: tauri::Webview,
    runner: tauri::State<'_, Arc<crate::RunnerState>>,
    actor_url: String,
) -> Result<Value, String> {
    guard(&window)?;
    let node = runner.node.as_ref().ok_or("portable_identity_unavailable")?;
    let (jwk, _) = node.public_identity().ok_or("portable_identity_unavailable")?;
    let did = did_key_from_jwk(&jwk).ok_or("portable_identity_unavailable")?;
    let issued = now_iso();
    let statement = registration_statement(&actor_url, &did, &issued).ok_or("invalid_actor_url")?;
    node.sign_document(&did, statement, &issued).ok_or_else(|| "portable_identity_unavailable".into())
}

/// 移転宣言（actor = object = 旧 actor、target = 新 actor）に署名する。
#[tauri::command]
pub async fn portable_identity_sign_move(
    window: tauri::Webview,
    runner: tauri::State<'_, Arc<crate::RunnerState>>,
    old_actor: String,
    new_actor: String,
) -> Result<Value, String> {
    guard(&window)?;
    let node = runner.node.as_ref().ok_or("portable_identity_unavailable")?;
    let (jwk, _) = node.public_identity().ok_or("portable_identity_unavailable")?;
    let did = did_key_from_jwk(&jwk).ok_or("portable_identity_unavailable")?;
    let published = now_iso();
    let id = format!("{old_actor}/moves/{}", uuid::Uuid::new_v4());
    let statement = move_statement(&old_actor, &new_actor, &published, &id).ok_or("invalid_move")?;
    node.sign_document(&did, statement, &published).ok_or_else(|| "portable_identity_unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_identity::NodeKey;

    /// apps/hub/lib/portable-identity.test.ts と apps/federation/tests/portable-move.test.ts が検証する、Hub 側の署名ベクトル。
    const HUB_VECTOR: &str = r#"{"@context":["https://www.w3.org/ns/activitystreams","https://w3id.org/security/data-integrity/v2"],"id":"https://old.example/users/alice/moves/vector-1","type":"Move","actor":"https://old.example/users/alice","object":"https://old.example/users/alice","target":"https://new.example/users/alice","published":"2026-10-13T00:00:00.000Z","proof":{"@context":["https://www.w3.org/ns/activitystreams","https://w3id.org/security/data-integrity/v2"],"type":"DataIntegrityProof","cryptosuite":"ecdsa-jcs-2019","created":"2026-10-13T00:00:01.000Z","verificationMethod":"did:key:zDnaetdQB2SnQPcGgPpxPzMBYrbDoFvTZAktv7i3iLp8BtqNJ#zDnaetdQB2SnQPcGgPpxPzMBYrbDoFvTZAktv7i3iLp8BtqNJ","proofPurpose":"assertionMethod","proofValue":"z3y74AyJs9zQbJXNXBrTGtZdssr839bou9RWACBvgFMPtRaeJb3hzC4mZ3pLSvJG3cKWY6Fq1WTJTUdaecYECQZ3H"}}"#;
    const HUB_DID: &str = "did:key:zDnaetdQB2SnQPcGgPpxPzMBYrbDoFvTZAktv7i3iLp8BtqNJ";

    fn signer(key: &NodeKey) -> impl Fn(&[u8]) -> Option<[u8; 64]> + '_ {
        move |data| Some(key.sign_bytes(data))
    }

    #[test]
    fn verifies_a_proof_made_by_the_hub_typescript_signer() {
        let document: Value = serde_json::from_str(HUB_VECTOR).unwrap();
        assert!(verify_document(&document, Some(HUB_DID)));
    }

    #[test]
    fn rejects_the_hub_vector_after_any_change_or_under_another_key() {
        let mut document: Value = serde_json::from_str(HUB_VECTOR).unwrap();
        document["target"] = json!("https://evil.example/users/alice");
        assert!(!verify_document(&document, None));
        let original: Value = serde_json::from_str(HUB_VECTOR).unwrap();
        let other = did_key_from_jwk(&NodeKey::create().public_jwk()).unwrap();
        assert!(!verify_document(&original, Some(&other)));
    }

    #[test]
    fn did_key_round_trips_and_matches_the_published_p256_example() {
        let jwk = jwk_from_did_key("did:key:zDnaerDaTF5BXEavCrfRZEk316dpbLsfPDZ3WJ5hRTPFU2169").unwrap();
        assert_eq!(jwk.x, "fyNYMN0976ci7xqiSdag3buk-ZCwgXU4kz9XNkBlNUI");
        assert_eq!(did_key_from_jwk(&jwk).unwrap(), "did:key:zDnaerDaTF5BXEavCrfRZEk316dpbLsfPDZ3WJ5hRTPFU2169");
        let key = NodeKey::create().public_jwk();
        let did = did_key_from_jwk(&key).unwrap();
        assert!(did.starts_with("did:key:zDn"));
        assert_eq!(jwk_from_did_key(&did).unwrap(), key);
    }

    #[test]
    fn a_document_it_signs_verifies_and_only_under_its_own_key() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let statement = move_statement("https://a.example/users/x", "https://b.example/users/x", "2026-10-13T00:00:00.000Z", "https://a.example/users/x/moves/1").unwrap();
        let signed = sign_document(&signer(&key), &did, statement, "2026-10-13T00:00:01.000Z").unwrap();
        assert!(verify_document(&signed, Some(&did)));
        let other = did_key_from_jwk(&NodeKey::create().public_jwk()).unwrap();
        assert!(!verify_document(&signed, Some(&other)));
        let mut tampered = signed.clone();
        tampered["target"] = json!("https://evil.example/users/x");
        assert!(!verify_document(&tampered, Some(&did)));
    }

    #[test]
    fn prints_a_desktop_signature_for_the_hub_to_verify() {
        // cargo test emit_desktop -- --nocapture の出力を Hub / Federation の試験に貼って、逆向きの互換も縛れる。
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let statement = registration_statement("https://a.example/users/x", &did, "2026-10-13T00:00:00.000Z").unwrap();
        let signed = sign_document(&signer(&key), &did, statement, "2026-10-13T00:00:00.000Z").unwrap();
        assert!(verify_document(&signed, Some(&did)));
        println!("DESKTOP_VECTOR {}", serde_json::to_string(&json!({ "did": did, "signed": signed })).unwrap());
    }

    #[test]
    fn jcs_sorts_keys_and_has_no_whitespace() {
        let value = json!({"b": 1, "a": [true, null, "x"], "c": {"z": 1, "y": 2}});
        assert_eq!(jcs(&value), r#"{"a":[true,null,"x"],"b":1,"c":{"y":2,"z":1}}"#);
    }

    #[test]
    fn it_only_builds_the_two_documents_it_is_allowed_to_sign() {
        assert!(registration_statement("javascript:alert(1)", "did:key:z", "t").is_none());
        assert!(registration_statement("https://user:pw@evil.example/x", "did:key:z", "t").is_none());
        assert!(move_statement("https://a.example/u", "https://a.example/u", "t", "https://a.example/u/moves/1").is_none());
        assert!(move_statement("https://a.example/u", "ftp://b.example/u", "t", "https://a.example/u/moves/1").is_none());
    }

    /* ------------------------------------------------------------ ハイブリッド署名（P-256 + ML-DSA-65） */

    use crate::pq_identity::PqKey;

    fn hybrid_statement(created: &str, key: &NodeKey, did: &str, pq: Option<&PqKey>) -> Value {
        let statement = move_statement("https://a.example/users/x", "https://b.example/users/x", created, "https://a.example/users/x/moves/1").unwrap();
        sign_document_hybrid(&signer(key), pq, did, statement, created).unwrap()
    }

    const TS_HYBRID_VECTOR: &str = include_str!("../../../hub/lib/testing/pq-vectors/ts-hybrid.json");
    const RUST_HYBRID_VECTOR: &str = include_str!("../../../hub/lib/testing/pq-vectors/rust-hybrid.json");

    #[test]
    fn verifies_a_hybrid_document_made_by_the_hub_typescript_signer() {
        // apps/hub/lib/testing/pq-vectors/ts-hybrid.json: P-256 + ML-DSA-65 signed by apps/hub/lib/pq-signatures.ts (noble).
        let vector: Value = serde_json::from_str(TS_HYBRID_VECTOR).unwrap();
        let did = vector["did"].as_str().unwrap();
        assert_eq!(vector["signed"]["proof"].as_array().map(|p| p.len()), Some(2));
        assert!(verify_document(&vector["signed"], Some(did)));
        let mut tampered = vector["signed"].clone();
        flip_proof_byte(&mut tampered, 1, 100);
        assert!(!verify_document(&tampered, Some(did)));
    }

    #[test]
    fn a_hybrid_document_signed_here_matches_the_checked_in_vector_and_can_be_regenerated() {
        // The Rust-signed vector the Hub's TypeScript tests verify (apps/hub/lib/pq-signatures.test.ts).
        // Regenerate: PQ_VECTOR_OUT=<path to rust-hybrid.json> cargo test --lib prints_a_hybrid_vector
        let vector: Value = serde_json::from_str(RUST_HYBRID_VECTOR).unwrap();
        let did = vector["did"].as_str().unwrap();
        assert_eq!(vector["signed"]["proof"].as_array().map(|p| p.len()), Some(2));
        assert!(verify_document(&vector["signed"], Some(did)));
    }

    #[test]
    fn prints_a_hybrid_vector() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let pq = PqKey::create();
        let signed = hybrid_statement("2026-12-03T00:00:00.000Z", &key, &did, Some(&pq));
        assert!(verify_document(&signed, Some(&did)));
        if let Ok(path) = std::env::var("PQ_VECTOR_OUT") {
            std::fs::write(path, serde_json::to_string(&json!({ "did": did, "signed": signed })).unwrap()).unwrap();
        }
    }

    /// proofValue の 1 バイトを書き換える（base58 を戻して反転し、また符号化する）。
    fn flip_proof_byte(document: &mut Value, index: usize, at: usize) {
        let value = document["proof"][index]["proofValue"].as_str().unwrap().strip_prefix('z').unwrap().to_owned();
        let mut bytes = base58_decode(&value).unwrap();
        bytes[at] ^= 1;
        document["proof"][index]["proofValue"] = json!(format!("z{}", base58_encode(&bytes)));
    }

    #[test]
    fn a_hybrid_document_carries_both_proofs_and_verifies() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let pq = PqKey::create();
        let signed = hybrid_statement("2026-12-03T00:00:01.000Z", &key, &did, Some(&pq));
        let proofs = signed["proof"].as_array().expect("a proof set");
        assert_eq!(proofs.len(), 2);
        assert_eq!(proofs[0]["cryptosuite"], CRYPTOSUITE);
        assert_eq!(proofs[1]["cryptosuite"], PQ_CRYPTOSUITE);
        assert!(proofs[1]["verificationMethod"].as_str().unwrap().starts_with(&format!("{did}#z")));
        assert_eq!(pq_public_of(&signed), Some(pq.public_bytes()));
        assert!(verify_document(&signed, Some(&did)));
        assert!(crate::pq_identity::is_published(&did), "the verified ML-DSA key is now the author's published key");
    }

    #[test]
    fn a_tampered_pq_signature_or_a_tampered_document_is_rejected() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let signed = hybrid_statement("2026-12-03T00:00:01.000Z", &key, &did, Some(&PqKey::create()));
        let mut bad_pq = signed.clone();
        flip_proof_byte(&mut bad_pq, 1, 200);
        assert!(!verify_document(&bad_pq, Some(&did)), "the P-256 proof alone is not enough once a PQ proof is present");
        let mut bad_classical = signed.clone();
        flip_proof_byte(&mut bad_classical, 0, 10);
        assert!(!verify_document(&bad_classical, Some(&did)));
        let mut bad_body = signed.clone();
        bad_body["target"] = json!("https://evil.example/users/x");
        assert!(!verify_document(&bad_body, Some(&did)));
        assert!(verify_document(&signed, Some(&did)));
    }

    #[test]
    fn a_missing_pq_proof_is_a_downgrade_once_the_author_published_a_key() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let pq = PqKey::create();
        assert!(verify_document(&hybrid_statement("2026-12-03T00:00:00.000Z", &key, &did, Some(&pq)), Some(&did)));
        let stripped_now = hybrid_statement("2026-12-03T00:00:05.000Z", &key, &did, None);
        assert!(!verify_document(&stripped_now, Some(&did)), "P-256 only, dated after the key was published");
        // The proof set with its PQ half removed is the same downgrade.
        let mut half = hybrid_statement("2026-12-03T00:00:06.000Z", &key, &did, Some(&pq));
        let first = half["proof"][0].clone();
        half["proof"] = json!([first]);
        assert!(!verify_document(&half, Some(&did)));
    }

    #[test]
    fn legacy_objects_stay_valid_before_a_key_is_published_and_when_dated_before_it() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        // No ML-DSA key published: the P-256 signature alone is accepted (the single-proof legacy form).
        let legacy = hybrid_statement("2026-12-03T00:00:00.000Z", &key, &did, None);
        assert!(legacy["proof"].is_object());
        assert!(verify_document(&legacy, Some(&did)));
        // Then the author publishes a key: objects dated before it remain accepted, later ones need both.
        let pq = PqKey::create();
        assert!(verify_document(&hybrid_statement("2026-12-03T00:00:10.000Z", &key, &did, Some(&pq)), Some(&did)));
        assert!(verify_document(&legacy, Some(&did)), "dated before the publication");
        assert!(!verify_document(&hybrid_statement("2026-12-03T00:00:20.000Z", &key, &did, None), Some(&did)));
    }

    #[test]
    fn another_pq_key_under_the_same_author_is_refused() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        assert!(verify_document(&hybrid_statement("2026-12-03T00:00:00.000Z", &key, &did, Some(&PqKey::create())), Some(&did)));
        let swapped = hybrid_statement("2026-12-03T00:00:30.000Z", &key, &did, Some(&PqKey::create()));
        assert!(!verify_document(&swapped, Some(&did)), "both signatures are valid but the ML-DSA key is not the published one");
    }

    #[test]
    fn a_proof_set_with_the_wrong_shape_is_refused() {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        let signed = hybrid_statement("2026-12-03T00:00:00.000Z", &key, &did, Some(&PqKey::create()));
        let (classical, pq) = (signed["proof"][0].clone(), signed["proof"][1].clone());
        let mut doubled = signed.clone();
        doubled["proof"] = json!([classical.clone(), classical.clone()]);
        assert!(!verify_document(&doubled, Some(&did)));
        let mut pq_only = signed.clone();
        pq_only["proof"] = json!([pq.clone()]);
        assert!(!verify_document(&pq_only, Some(&did)));
        let mut three = signed.clone();
        three["proof"] = json!([classical, pq.clone(), pq]);
        assert!(!verify_document(&three, Some(&did)));
    }

    /* ------------------------------------------------------------ 根鍵の更新 */

    const NONCE: &str = "AbCdEfGhIjKlMnOp12345-_x";

    #[test]
    fn a_rotation_is_signed_by_the_previous_key_only_and_names_the_new_one() {
        let (old, new) = (NodeKey::create(), NodeKey::create());
        let (old_did, new_did) = (did_key_from_jwk(&old.public_jwk()).unwrap(), did_key_from_jwk(&new.public_jwk()).unwrap());
        let statement = rotation_statement("https://a.example/users/x", &old_did, &new_did, "2026-12-08T00:00:00.000Z", NONCE).unwrap();
        let signed = sign_document(&signer(&old), &old_did, statement, "2026-12-08T00:00:01.000Z").unwrap();
        assert_eq!(signed["type"], "HubRootKeyRotation");
        assert_eq!(signed["newKey"], new_did.as_str());
        assert!(verify_document(&signed, Some(&old_did)));
        assert!(!verify_document(&signed, Some(&new_did)), "the new key does not vouch for itself");
        assert!(!signed.to_string().contains("\"d\""), "no private key material");
        let mut tampered = signed.clone();
        tampered["newKey"] = json!(did_key_from_jwk(&NodeKey::create().public_jwk()).unwrap());
        assert!(!verify_document(&tampered, Some(&old_did)));
    }

    #[test]
    fn a_rotation_chain_a_to_b_to_c_verifies_step_by_step() {
        let keys = [NodeKey::create(), NodeKey::create(), NodeKey::create()];
        let dids: Vec<String> = keys.iter().map(|k| did_key_from_jwk(&k.public_jwk()).unwrap()).collect();
        for step in 0..2 {
            let statement = rotation_statement("https://a.example/users/x", &dids[step], &dids[step + 1], "2026-12-08T00:00:00.000Z", NONCE).unwrap();
            let signed = sign_document(&signer(&keys[step]), &dids[step], statement, "2026-12-08T00:00:01.000Z").unwrap();
            assert!(verify_document(&signed, Some(&dids[step])));
            assert!(!verify_document(&signed, Some(&dids[(step + 2) % 3])));
        }
    }

    #[test]
    fn it_refuses_to_build_a_bad_rotation() {
        let did = did_key_from_jwk(&NodeKey::create().public_jwk()).unwrap();
        let other = did_key_from_jwk(&NodeKey::create().public_jwk()).unwrap();
        let ok = |actor: &str, a: &str, b: &str, nonce: &str| rotation_statement(actor, a, b, "t", nonce).is_some();
        assert!(ok("https://a.example/u", &did, &other, NONCE));
        assert!(!ok("https://a.example/u", &did, &did, NONCE), "same key");
        assert!(!ok("javascript:alert(1)", &did, &other, NONCE));
        assert!(!ok("https://a.example/u", &did, "did:key:zNotAKey", NONCE));
        assert!(!ok("https://a.example/u", &did, &other, "short"));
        assert!(!ok("https://a.example/u", &did, &other, "has spaces in the nonce!"));
    }

    #[test]
    fn base58_keeps_leading_zero_bytes() {
        assert_eq!(base58_decode(&base58_encode(&[0, 0, 1, 2, 3])).unwrap(), vec![0, 0, 1, 2, 3]);
        assert_eq!(base58_encode(&[0, 0]), "11");
    }
}
