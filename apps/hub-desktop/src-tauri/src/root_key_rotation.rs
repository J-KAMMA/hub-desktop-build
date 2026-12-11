//! 根鍵の更新（docs/hub-decentralization/KEY_ROTATION.md）の Desktop 側。
//!
//! Desktop の根鍵は Personal Node の身元鍵そのもの。更新は 2 段階で、秘密鍵は端末の外へ出ない。
//!   1. `portable_identity_sign_rotation`: 新しい鍵をこの端末で作り、端末の保管庫（身元鍵と同じ暗号化）の「次の鍵」の場所に
//!      置き、今の鍵（公開済みなら ML-DSA 鍵も）で「次はこの鍵」と署名した文書を返す。まだ今の鍵のまま。
//!      「次の鍵」が残っている間は別の鍵を作らない。文書が 10 分より古ければ、同じ「次の鍵」で署名し直す。
//!   2. 公開された actor 文書の根鍵が「次の鍵」と一致したときだけ、「次の鍵」を身元鍵にする
//!      （`portable_identity_activate_rotation` と、起動時の `reconcile_at_startup`）。利用者の操作や画面の値は根拠にしない。
//!      動いているノードは起動時に読んだ鍵を持ち続けるので、使われるのは次の起動から。
//! 前の鍵は、受け入れられたと確かめるまで動かさない。署名するのは更新文だけで、任意の文書には署名しない。

use crate::checkpoint::CheckpointStore;
use crate::node_identity::NodeKey;
use crate::portable_identity::{did_key_from_jwk, rotation_statement};
use serde_json::{json, Value};
use std::sync::Arc;

const NEXT_FOLDER: &str = "node-identity-next";
const NEXT_KEY_ID: &str = "6e6f6465-6e65-4000-8000-6b6579000001";
const MAX_RECORD: usize = 64 * 1024;
const MAX_ACTOR_DOCUMENT: usize = 262_144;
/// Hub が受け付ける更新文の鮮度（Hub 側の ROTATION_MAX_AGE_MS と同じ）。
const STATEMENT_MAX_AGE_MS: i64 = 600_000;

#[derive(serde::Serialize, serde::Deserialize)]
struct NextKey {
    pkcs8_pem: String,
    did: String,
    actor_url: String,
    statement: Value,
    issued_at: String,
}

fn guard(window: &tauri::Webview) -> Result<(), String> {
    let url = window.url().map_err(|_| "native_window_required")?;
    if !crate::local_pairing_address(window.label(), &url) {
        return Err("native_window_required".into());
    }
    Ok(())
}

fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 文書がまだ Hub に受け付けられる鮮度か（10 分以内）。
fn statement_is_fresh(issued_at: &str, now_ms: i64) -> bool {
    chrono::DateTime::parse_from_rfc3339(issued_at)
        .map(|at| now_ms - at.timestamp_millis() <= STATEMENT_MAX_AGE_MS && at.timestamp_millis() - now_ms <= STATEMENT_MAX_AGE_MS)
        .unwrap_or(false)
}

/// actor 文書が assertionMethod で公開している根鍵（did:key）。
fn published_root_keys(actor: &Value, actor_url: &str) -> Vec<String> {
    if actor.get("id").and_then(Value::as_str) != Some(actor_url) {
        return Vec::new();
    }
    let methods = match actor.get("assertionMethod") {
        Some(Value::Array(list)) => list.clone(),
        Some(one @ Value::Object(_)) => vec![one.clone()],
        _ => Vec::new(),
    };
    methods
        .iter()
        .filter(|method| method.get("type").and_then(Value::as_str) == Some("Multikey"))
        .filter(|method| method.get("controller").and_then(Value::as_str).map_or(true, |controller| controller == actor_url))
        .filter_map(|method| method.get("publicKeyMultibase").and_then(Value::as_str))
        .filter(|multibase| multibase.starts_with("zDn"))
        .map(|multibase| format!("did:key:{multibase}"))
        .collect()
}

/// 公開されている actor 文書を、自分で取りに行く。画面から渡された値は使わない。
async fn fetch_published_keys(actor_url: &str) -> Result<Vec<String>, String> {
    let parsed = reqwest::Url::parse(actor_url).map_err(|_| "invalid_actor_url")?;
    if parsed.scheme() != "https" || parsed.host_str().map_or(true, |host| host.parse::<std::net::IpAddr>().is_ok()) {
        return Err("invalid_actor_url".into());
    }
    let client = crate::anon_http::shared_client(crate::tor_net::Dest::Hub, std::time::Duration::from_secs(8), true)
        .map_err(|_| "actor_fetch_failed")?;
    let response = client
        .get(parsed)
        .header("accept", "application/activity+json, application/ld+json")
        .send()
        .await
        .map_err(|_| "actor_fetch_failed")?;
    if !response.status().is_success() {
        return Err("actor_fetch_failed".into());
    }
    let bytes = response.bytes().await.map_err(|_| "actor_fetch_failed")?;
    if bytes.len() > MAX_ACTOR_DOCUMENT {
        return Err("actor_document_too_large".into());
    }
    let actor: Value = serde_json::from_slice(&bytes).map_err(|_| "actor_document_invalid")?;
    Ok(published_root_keys(&actor, actor_url))
}

fn load_pending() -> Result<Option<NextKey>, String> {
    let _lock = CheckpointStore::lock_named_wait(NEXT_FOLDER)?;
    let store = CheckpointStore::named(NEXT_FOLDER)?;
    store.load_optional_bounded::<NextKey>(NEXT_KEY_ID, MAX_RECORD)
}

fn save_pending(next: &NextKey) -> Result<(), String> {
    let _lock = CheckpointStore::lock_named_wait(NEXT_FOLDER)?;
    let store = CheckpointStore::named(NEXT_FOLDER)?;
    if matches!(store.load_optional_bounded::<NextKey>(NEXT_KEY_ID, MAX_RECORD), Ok(Some(_))) {
        store.set_aside(NEXT_KEY_ID)?;
    }
    store.save(NEXT_KEY_ID, next)
}

fn clear_pending() -> Result<(), String> {
    let _lock = CheckpointStore::lock_named_wait(NEXT_FOLDER)?;
    let store = CheckpointStore::named(NEXT_FOLDER)?;
    store.set_aside(NEXT_KEY_ID)
}

fn disk_identity_did() -> Result<String, String> {
    let (pem, _) = crate::personal_node::read_key_pems()?;
    let key = NodeKey::from_pkcs8_pem(&pem).map_err(|_| "node_key_invalid")?;
    did_key_from_jwk(&key.public_jwk()).ok_or_else(|| "node_key_invalid".to_owned())
}

/// 公開された根鍵が「次の鍵」と一致していれば、「次の鍵」を身元鍵にして保留を片付ける。
async fn reconcile(next: NextKey) -> Result<Value, String> {
    // もう身元鍵が「次の鍵」なら（別の経路で入れ替わった）、保留を片付けるだけ。
    if disk_identity_did().is_ok_and(|did| did == next.did) {
        clear_pending()?;
        return Ok(json!({ "activated": false, "state": "already_current" }));
    }
    let published = fetch_published_keys(&next.actor_url).await?;
    if !published.iter().any(|key| key == &next.did) {
        return Err("rotation_not_published".into());
    }
    let (_, encryption) = crate::personal_node::read_key_pems()?;
    crate::personal_node::replace_key_pems(&next.pkcs8_pem, &encryption)?;
    clear_pending()?;
    Ok(json!({ "activated": true, "state": "activated", "effective": "next_launch" }))
}

/// 起動時。保留中の鍵があり、Hub が公開済みなら切り替える（使われるのは次の起動から）。通信できなければ何もしない。
pub async fn reconcile_at_startup() {
    let Ok(Some(next)) = load_pending() else { return };
    let _ = reconcile(next).await;
}

#[tauri::command]
pub async fn portable_identity_sign_rotation(
    window: tauri::Webview,
    runner: tauri::State<'_, Arc<crate::RunnerState>>,
    actor_url: String,
) -> Result<Value, String> {
    guard(&window)?;
    let node = runner.node.as_ref().ok_or("portable_identity_unavailable")?;
    let (jwk, _) = node.public_identity().ok_or("portable_identity_unavailable")?;
    let did = did_key_from_jwk(&jwk).ok_or("portable_identity_unavailable")?;
    // 入れ替え済みで再起動待ちのとき、いまの鍵で署名しても Hub は受け付けない。
    if disk_identity_did()? != did {
        return Err("restart_required".into());
    }
    let issued = now_iso();
    if let Some(next) = load_pending()? {
        if next.did == did {
            clear_pending()?;
        } else {
            if next.actor_url != actor_url {
                return Err("rotation_pending_for_another_actor".into());
            }
            // 保留中の鍵がある間は、別の鍵を作らない。文書が新しければそのまま返し、古ければ同じ鍵で署名し直す。
            if statement_is_fresh(&next.issued_at, chrono::Utc::now().timestamp_millis()) {
                return Ok(json!({ "statement": next.statement, "newKey": next.did, "reused": true }));
            }
            let statement = rotation_statement(&actor_url, &did, &next.did, &issued, &nonce()).ok_or("invalid_rotation")?;
            let signed = node.sign_document(&did, statement, &issued).ok_or("portable_identity_unavailable")?;
            save_pending(&NextKey { statement: signed.clone(), issued_at: issued, ..next })?;
            let next = load_pending()?.ok_or("no_pending_rotation")?;
            return Ok(json!({ "statement": signed, "newKey": next.did, "reused": false }));
        }
    }
    let next = NodeKey::create();
    let next_did = did_key_from_jwk(&next.public_jwk()).ok_or("portable_identity_unavailable")?;
    let statement = rotation_statement(&actor_url, &did, &next_did, &issued, &nonce()).ok_or("invalid_rotation")?;
    let signed = node.sign_document(&did, statement, &issued).ok_or("portable_identity_unavailable")?;
    // 署名できたものだけ「次の鍵」を保管庫へ置く。ここで失敗したら文書も返さない。
    save_pending(&NextKey {
        pkcs8_pem: next.to_pkcs8_pem().map_err(|e| e.to_string())?,
        did: next_did.clone(),
        actor_url,
        statement: signed.clone(),
        issued_at: issued,
    })?;
    Ok(json!({ "statement": signed, "newKey": next_did, "reused": false }))
}

/// 保留中の更新があるか（再起動後も画面が続きを出せるように）。鍵の中身は返さない。
#[tauri::command]
pub async fn portable_identity_rotation_state(window: tauri::Webview) -> Result<Value, String> {
    guard(&window)?;
    Ok(match load_pending()? {
        Some(next) => json!({ "pending": true, "newKey": next.did, "actorUrl": next.actor_url, "statement": next.statement,
            "fresh": statement_is_fresh(&next.issued_at, chrono::Utc::now().timestamp_millis()) }),
        None => json!({ "pending": false }),
    })
}

/// 公開された actor 文書の根鍵が「次の鍵」と一致したときだけ、「次の鍵」を身元鍵にする。引数は取らない。
#[tauri::command]
pub async fn portable_identity_activate_rotation(window: tauri::Webview) -> Result<Value, String> {
    guard(&window)?;
    let next = load_pending()?.ok_or("no_pending_rotation")?;
    reconcile(next).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_is_fresh_for_ten_minutes_only() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-08T10:10:00.000Z").unwrap().timestamp_millis();
        assert!(statement_is_fresh("2026-12-08T10:00:00.000Z", now));
        assert!(!statement_is_fresh("2026-12-08T09:59:59.000Z", now));
        assert!(!statement_is_fresh("not a date", now));
    }

    #[test]
    fn it_reads_only_the_root_keys_the_actor_itself_publishes() {
        let actor = "https://hub.example/users/ann";
        let doc = json!({
            "id": actor,
            "assertionMethod": [
                { "id": format!("{actor}#root-key"), "type": "Multikey", "controller": actor, "publicKeyMultibase": "zDnaeabc" },
                { "id": format!("{actor}#pq-key"), "type": "Multikey", "controller": actor, "publicKeyMultibase": "z2pq" },
                { "type": "Multikey", "controller": "https://evil.example/u", "publicKeyMultibase": "zDnaeevil" }
            ]
        });
        assert_eq!(published_root_keys(&doc, actor), vec!["did:key:zDnaeabc".to_owned()]);
        // 別の actor の文書は、鍵があっても根拠にしない。
        assert!(published_root_keys(&doc, "https://hub.example/users/bob").is_empty());
    }

    #[test]
    fn the_actor_address_must_be_https_with_a_name() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for bad in ["http://hub.example/users/a", "https://127.0.0.1/users/a", "not a url"] {
            assert_eq!(runtime.block_on(fetch_published_keys(bad)).unwrap_err(), "invalid_actor_url");
        }
    }
}
