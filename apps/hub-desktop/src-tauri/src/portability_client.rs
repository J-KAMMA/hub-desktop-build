//! アカウントの持ち運び（Web の /api/core/portability/* と同じことを Desktop から）。
//!
//! 窓から来るのは「書き出す」「取り込む」「引っ越す」の動詞と、引っ越し先の URL だけ。宛先は
//! `/api/client/portability/` の固定の道に閉じ、Hub への呼び出しは Rust が desktop assertion を付けて行う。
//!
//! 守ること:
//!   - 根鍵の秘密鍵はこの端末の外へ出ない。Hub へ送るのは署名済みの文書（束・登録文・Move）と公開鍵だけ。
//!   - 束には Hub ローカル ID・Account subject・ウォレット・メール・DM・他サービスのデータを入れない。
//!     Hub が返した下書きに禁止の鍵名・値があれば、署名せず・書き出さずに止める（`bundle_contains_forbidden_data`）。
//!   - 取り込みの検証（署名・禁止項目・全体拒否）は Hub 側が正本。ここでは形だけを見て送る。
//!   - 失敗はすべて閉じる。Hub と話せない・認証できないときは何も書かず、何も送らない。
//!
//! 束は P-256 の署名だけを付ける（Web と同じ）。耐量子の署名は 1 件 3 KiB を超え、2 万件の束が上限を越えるため。

use crate::portable_identity::{did_key_from_jwk, move_statement, registration_statement, sign_document};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;

/// Hub 側の readJsonBody の既定の上限（32 MiB）と同じ。束はこれを超えない。
const MAX_BUNDLE_BYTES: usize = 32 * 1024 * 1024;
const MAX_REPLY_BYTES: usize = 40 * 1024 * 1024;
const BUNDLE_PROTOCOL: &str = "hub.account.bundle";
const BUNDLE_VERSION: u64 = 2;

/// apps/hub/lib/portable-identity.ts の FORBIDDEN_KEYS と同じ並び。試験が TypeScript 側と突き合わせる。
const FORBIDDEN_KEYS: &[&str] = &[
    "profileid", "profile_id", "sourceprofileid", "hubprofileid", "localprofileid", "authorprofileid",
    "accountid", "account_id", "accountsubject", "account_subject", "pairwisesubject", "pairwise_subject", "subjectid",
    "wallet", "wallets", "walletaddress", "wallet_address", "walletlinks", "address", "addresses",
    "email", "emailaddress", "email_address", "emails", "phone", "phonenumber", "phone_number",
    "dm", "dms", "directmessages", "direct_messages", "conversations", "conversationid", "messages", "inbox_messages",
    "vault", "vaultid", "music", "musicid", "mail", "mailbox", "ai", "aimemories", "commerce", "commerceid", "identity", "identityid",
    "kyc", "legalname", "legal_name", "passkey", "passkeys", "session", "sessions", "password", "privatekey", "private_key", "mnemonic", "seed",
];
const PROSE_KEYS: &[&str] = &["content", "summary", "displayname", "name", "bio"];

/* ---------------------------------------------------------------- 純粋な部分（試験する） */

fn structural_problem(value: &str) -> Option<&'static str> {
    let bytes = value.as_bytes();
    if bytes.len() == 42 && value.starts_with("0x") && bytes[2..].iter().all(u8::is_ascii_hexdigit) {
        return Some("wallet_address_value");
    }
    let mut parts = value.splitn(2, '@');
    let (local, domain) = (parts.next().unwrap_or(""), parts.next());
    if let Some(domain) = domain {
        let plain = |text: &str| !text.is_empty() && !text.contains(|c: char| c.is_whitespace() || c == '@' || c == '/');
        if plain(local) && plain(domain) && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.') {
            return Some("email_value");
        }
    }
    None
}

/// 禁止の鍵名・値が入っていれば、その場所を返す。無ければ None。TypeScript の findForbiddenContent と同じ規則。
pub fn find_forbidden(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Array(items) => items.iter().enumerate().find_map(|(index, item)| find_forbidden(item, &format!("{path}[{index}]"))),
        Value::Object(map) => map.iter().find_map(|(key, entry)| {
            let lower = key.to_lowercase();
            if FORBIDDEN_KEYS.contains(&lower.as_str()) {
                return Some(format!("{path}.{key}"));
            }
            if let Value::String(text) = entry {
                if !PROSE_KEYS.contains(&lower.as_str()) && key != "inbox" {
                    if let Some(problem) = structural_problem(text) {
                        return Some(format!("{path}.{key}:{problem}"));
                    }
                }
            }
            find_forbidden(entry, &format!("{path}.{key}"))
        }),
        _ => None,
    }
}

/// Hub の下書きに、端末の根鍵で各投稿と束全体の署名を付ける。`sign` は文書に proof を付けて返す（秘密鍵は渡らない）。
/// 下書きの形が違う・禁止の項目がある・署名できないときは Err（何も返さない）。
pub fn sign_bundle(sign: &dyn Fn(Value) -> Option<Value>, did: &str, draft: Value) -> Result<(Value, usize), String> {
    let mut body = match draft {
        Value::Object(map) => map,
        _ => return Err("bundle_malformed".into()),
    };
    if body.get("protocol").and_then(Value::as_str) != Some(BUNDLE_PROTOCOL) || body.get("version").and_then(Value::as_u64) != Some(BUNDLE_VERSION) {
        return Err("bundle_malformed".into());
    }
    if body.contains_key("bundleProof") || body.contains_key("proof") {
        return Err("bundle_malformed".into());
    }
    if find_forbidden(&Value::Object(body.clone()), "$").is_some() {
        return Err("bundle_contains_forbidden_data".into());
    }
    // 署名する物は、束の仕様にある項目だけを写して作る。Hub が返した下書きの余計な項目（type・actor・object・target・
    // previousKey・newKey・rootKey・alsoKnownAs・@context など）は署名に入れず、あれば断る（Move や更新文を投稿に偽装させない）。
    let mut body = sanitize_draft(body)?;
    let posts = match body.remove("posts") {
        Some(Value::Array(posts)) => posts,
        _ => return Err("bundle_malformed".into()),
    };
    let mut signed_posts = Vec::with_capacity(posts.len());
    for post in posts {
        signed_posts.push(sign(post).ok_or("portable_identity_unavailable")?);
    }
    let count = signed_posts.len();
    body.insert("posts".into(), Value::Array(signed_posts));
    let subject = body.get("subject").and_then(Value::as_object).cloned().ok_or("bundle_malformed")?;
    let mut subject = subject;
    subject.insert("rootKey".into(), json!(did));
    body.insert("subject".into(), Value::Object(subject));
    let signed = sign(Value::Object(body)).ok_or("portable_identity_unavailable")?;
    let mut signed = signed.as_object().cloned().ok_or("portable_identity_unavailable")?;
    let proof = signed.remove("proof").ok_or("portable_identity_unavailable")?;
    signed.insert("bundleProof".into(), proof);
    Ok((Value::Object(signed), count))
}

/// Hub の返事から、窓へ渡してよい短い語を作る。本文は渡さない。
pub fn failure_code(status: u16, body: &Value) -> String {
    if status == 401 {
        return "desktop_not_connected".into();
    }
    let code = body.get("code").or_else(|| body.get("error")).and_then(Value::as_str)
        .filter(|code| (1..=48).contains(&code.len()) && code.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
    match code {
        Some(code) => format!("portability:{code}"),
        None => format!("portability_http_{status}"),
    }
}

fn identity_view(server: &Value, device_did: &str) -> Value {
    let text = |key: &str| server.get(key).and_then(Value::as_str).map(str::to_owned);
    let hints = server.get("importHints").filter(|hints| hints.is_object()).map(|hints| json!({
        "oldActor": hints.get("oldActor").and_then(Value::as_str),
        "followers": hints.get("followers").and_then(Value::as_u64).unwrap_or(0),
    }));
    json!({
        "actorUrl": text("actorUrl"),
        "rootKey": text("rootKey"),
        "movedTo": text("movedTo"),
        "deviceDid": device_did,
        "published": text("rootKey").as_deref() == Some(device_did),
        "importHints": hints,
    })
}

fn bundle_file_name(date: &str) -> String {
    format!("hub-account-bundle-{}.json", date.chars().take(10).collect::<String>())
}

/* ---------------------------------------------------------------- Hub への呼び出し */

fn hub_base() -> String {
    crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref())
}

fn unavailable() -> String {
    if crate::tor_net::anonymous_requested() { "tor_unavailable".into() } else { "hub_unavailable".into() }
}

async fn hub_call(method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<Value, String> {
    // 道は固定の表だけ。窓から来た文字列は入らない。
    if !matches!(path, "/api/client/portability/identity" | "/api/client/portability/bundle" | "/api/client/portability/import"
        | "/api/client/portability/move" | "/api/client/portability/self-move" | "/api/client/portability/root-key") {
        return Err("portability_path_refused".into());
    }
    let base = hub_base();
    let assertion = match crate::desktop_account::assertion_if_registered(&base).await {
        Ok(Some(assertion)) => assertion,
        Ok(None) => return Err("desktop_not_connected".into()),
        Err(code) if code == "desktop_not_connected" => return Err(code),
        Err(_) => return Err(unavailable()),
    };
    let origin = reqwest::Url::parse(&base).map_err(|_| "hub_unavailable".to_owned())?.origin().ascii_serialization();
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = crate::anon_http::shared_client(crate::tor_net::Dest::Hub, Duration::from_secs(120), true).map_err(|_| unavailable())?;
    let mut request = client.request(method, url).bearer_auth(assertion).header(reqwest::header::ORIGIN, origin);
    if let Some(body) = body {
        request = request.json(body);
    }
    let mut response = request.send().await.map_err(|_| unavailable())?;
    let status = response.status().as_u16();
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > MAX_REPLY_BYTES.saturating_sub(bytes.len()) {
            return Err("hub_unavailable".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    if (200..300).contains(&status) { Ok(value) } else { Err(failure_code(status, &value)) }
}

/* ---------------------------------------------------------------- 窓から呼ぶ命令 */

fn main_only(window: &tauri::Webview) -> Result<(), String> {
    if window.label() == "main" { Ok(()) } else { Err("native_window_required".into()) }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn device_did(runner: &Arc<crate::RunnerState>) -> Result<(crate::personal_node::PersonalNodeService, String), String> {
    let node = runner.node.clone().ok_or("portable_identity_unavailable")?;
    let (jwk, _) = node.public_identity().ok_or("portable_identity_unavailable")?;
    let did = did_key_from_jwk(&jwk).ok_or("portable_identity_unavailable")?;
    Ok((node, did))
}

async fn server_identity() -> Result<Value, String> {
    hub_call(reqwest::Method::GET, "/api/client/portability/identity", None).await
}

/// いまの身元（Hub 側の actor・公開済みの根鍵・移転の記録）と、この端末の根鍵が公開済みか。
#[tauri::command]
pub async fn portability_identity(window: tauri::Webview, runner: tauri::State<'_, Arc<crate::RunnerState>>) -> Result<Value, String> {
    main_only(&window)?;
    let (_, did) = device_did(&runner)?;
    Ok(identity_view(&server_identity().await?, &did))
}

/// 公開鍵の登録文に端末の根鍵で署名して Hub へ送る（Hub は actor の assertionMethod に載せる）。
#[tauri::command]
pub async fn portability_publish_root_key(window: tauri::Webview, runner: tauri::State<'_, Arc<crate::RunnerState>>) -> Result<Value, String> {
    main_only(&window)?;
    let (node, did) = device_did(&runner)?;
    let identity = server_identity().await?;
    let actor = identity.get("actorUrl").and_then(Value::as_str).ok_or("federation_not_enabled")?;
    let issued = now_iso();
    let statement = registration_statement(actor, &did, &issued).ok_or("invalid_actor_url")?;
    let signed = node.sign_document(&did, statement, &issued).ok_or("portable_identity_unavailable")?;
    hub_call(reqwest::Method::PUT, "/api/client/portability/root-key", Some(&json!({ "statement": signed }))).await?;
    Ok(json!({ "published": true }))
}

/// 束を、利用者が選んだ場所へ書き出す。キャンセルなら null。根鍵が公開済みでなければ書き出さない。
#[tauri::command]
pub async fn portability_export(window: tauri::Webview, app: tauri::AppHandle, runner: tauri::State<'_, Arc<crate::RunnerState>>) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    main_only(&window)?;
    let (node, did) = device_did(&runner)?;
    // 先に保存先を選ばせる。選ばれなければ Hub へは何も頼まない。
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().add_filter("JSON", &["json"]).set_file_name(bundle_file_name(&now_iso())).save_file(move |chosen| { let _ = tx.send(chosen); });
    let Some(chosen) = rx.await.map_err(|_| "portability_dialog_failed".to_owned())? else { return Ok(Value::Null) };
    let path = chosen.as_path().ok_or("portability_dialog_failed")?.to_path_buf();
    if identity_view(&server_identity().await?, &did)["published"] != json!(true) {
        return Err("root_key_not_published".into());
    }
    let reply = hub_call(reqwest::Method::GET, "/api/client/portability/bundle", None).await?;
    let draft = reply.get("draft").cloned().ok_or("bundle_malformed")?;
    let gated = reply.get("gatedSkipped").and_then(Value::as_u64).unwrap_or(0);
    let issued = now_iso();
    let (signed, posts) = sign_bundle(&|document| sign_document(&|data| node.sign_bytes(data), &did, document, &issued), &did, draft)?;
    let text = serde_json::to_vec(&signed).map_err(|_| "bundle_malformed".to_owned())?;
    if text.len() > MAX_BUNDLE_BYTES {
        return Err("bundle_too_large".into());
    }
    tokio::fs::write(&path, text).await.map_err(|_| "portability_write_failed".to_owned())?;
    Ok(json!({ "posts": posts, "gatedSkipped": gated }))
}

/// 利用者が選んだ束のファイルを Hub へ送って取り込む。キャンセルなら null。検証は Hub が全体に対して行う。
#[tauri::command]
pub async fn portability_import(window: tauri::Webview, app: tauri::AppHandle, refollow: bool) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    main_only(&window)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().add_filter("JSON", &["json"]).pick_file(move |chosen| { let _ = tx.send(chosen); });
    let Some(chosen) = rx.await.map_err(|_| "portability_dialog_failed".to_owned())? else { return Ok(Value::Null) };
    let path = chosen.as_path().ok_or("portability_dialog_failed")?.to_path_buf();
    let metadata = tokio::fs::metadata(&path).await.map_err(|_| "portability_read_failed".to_owned())?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_BUNDLE_BYTES as u64 - 1024 {
        return Err("bundle_too_large".into());
    }
    let bytes = tokio::fs::read(&path).await.map_err(|_| "portability_read_failed".to_owned())?;
    let bundle: Value = serde_json::from_slice(&bytes).map_err(|_| "bundle_malformed".to_owned())?;
    if bundle.get("protocol").and_then(Value::as_str) != Some(BUNDLE_PROTOCOL) {
        return Err("bundle_malformed".into());
    }
    let summary = hub_call(reqwest::Method::POST, "/api/client/portability/import", Some(&json!({ "bundle": bundle, "refollow": refollow }))).await?;
    let pick = |key: &str| summary.get(key).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "imported": pick("imported"), "duplicates": pick("duplicates"), "skipped": pick("skipped"),
        "provenance": pick("provenance"), "followersHinted": pick("followersHinted"),
    }))
}

/// 別の Hub へ引っ越す（旧 Hub が動いている場合）。根鍵が公開済みなら、署名した Move も添える。
#[tauri::command]
pub async fn portability_move(window: tauri::Webview, runner: tauri::State<'_, Arc<crate::RunnerState>>, target: String) -> Result<Value, String> {
    main_only(&window)?;
    let (node, did) = device_did(&runner)?;
    let identity = server_identity().await?;
    let actor = identity.get("actorUrl").and_then(Value::as_str).ok_or("federation_not_enabled")?.to_owned();
    let published = now_iso();
    let statement = move_statement(&actor, &target, &published, &format!("{actor}/moves/{}", uuid::Uuid::new_v4()));
    // 検査は move_statement が持つ（https/http・資格情報なし・同じ URL でない）。外れたら送らない。
    let statement = statement.ok_or("invalid_move")?;
    let mut body = json!({ "target": target });
    if identity_view(&identity, &did)["published"] == json!(true) {
        body["move"] = node.sign_document(&did, statement, &published).ok_or("portable_identity_unavailable")?;
    }
    let reply = hub_call(reqwest::Method::POST, "/api/client/portability/move", Some(&body)).await?;
    Ok(json!({ "movedTo": reply.get("movedTo"), "notified": reply.get("notified"), "redirectUntil": reply.get("redirectUntil") }))
}

/// 旧 Hub に頼らない移転。取り込んだ束にあったフォロワーへ、根鍵の署名つきの Move を Hub 経由で配る。
#[tauri::command]
pub async fn portability_self_move(window: tauri::Webview, runner: tauri::State<'_, Arc<crate::RunnerState>>) -> Result<Value, String> {
    main_only(&window)?;
    let (node, did) = device_did(&runner)?;
    let identity = server_identity().await?;
    let view = identity_view(&identity, &did);
    if view["published"] != json!(true) {
        return Err("root_key_not_published".into());
    }
    let actor = view["actorUrl"].as_str().ok_or("federation_not_enabled")?.to_owned();
    let old = view["importHints"]["oldActor"].as_str().ok_or("no_import_hints")?.to_owned();
    let published = now_iso();
    let statement = move_statement(&old, &actor, &published, &format!("{old}/moves/{}", uuid::Uuid::new_v4())).ok_or("invalid_move")?;
    let signed = node.sign_document(&did, statement, &published).ok_or("portable_identity_unavailable")?;
    let reply = hub_call(reqwest::Method::POST, "/api/client/portability/self-move", Some(&json!({ "move": signed }))).await?;
    Ok(json!({ "delivered": reply.get("delivered") }))
}

/// 束の仕様（hub.account.bundle v2）にある項目。これ以外は署名に入れない。
const BUNDLE_TOP_KEYS: &[&str] = &["protocol", "version", "exportedAt", "subject", "profile", "following", "followers", "posts", "communities", "settings", "nodeEvents"];
const POST_KEYS: &[&str] = &["originalId", "published", "content", "inReplyTo", "attachments", "audience"];
const POST_TYPES: &[&str] = &["Note", "Article"];
/// 署名してよい文書（Move・登録・更新・削除）の形を作る項目。束の中のどこにも要らない。
const STATEMENT_KEYS: &[&str] = &["type", "actor", "object", "target", "previousKey", "newKey", "rootKey", "alsoKnownAs", "@context", "id", "proof"];

fn pick(value: &Value, allowed: &[&str]) -> Result<Map<String, Value>, String> {
    let map = value.as_object().ok_or("bundle_malformed")?;
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("bundle_malformed".into());
    }
    Ok(map.clone())
}

fn has_statement_key(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_statement_key),
        Value::Object(map) => map.iter().any(|(key, entry)| STATEMENT_KEYS.contains(&key.as_str()) || has_statement_key(entry)),
        _ => false,
    }
}

fn pick_list(value: Option<&Value>, allowed: &[&str]) -> Result<Value, String> {
    let items = value.and_then(Value::as_array).ok_or("bundle_malformed")?;
    items.iter().map(|item| pick(item, allowed).map(Value::Object)).collect::<Result<Vec<_>, _>>().map(Value::Array)
}

/// Hub の下書きから、仕様の項目だけを写した物を作る。余計な項目・署名してよい文書の形になる項目・許さない `type` があれば断る。
fn sanitize_draft(body: Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut clean = pick(&Value::Object(body.clone()), BUNDLE_TOP_KEYS)?;
    clean.insert("subject".into(), Value::Object(pick(body.get("subject").ok_or("bundle_malformed")?, &["actor", "rootKey"])?));
    let profile = body.get("profile").ok_or("bundle_malformed")?;
    let mut profile = pick(profile, &["handle", "displayName", "summary", "avatar"])?;
    if let Some(avatar) = profile.get("avatar").filter(|avatar| !avatar.is_null()) {
        profile.insert("avatar".into(), media_ref(avatar)?);
    }
    clean.insert("profile".into(), Value::Object(profile));
    clean.insert("following".into(), pick_list(body.get("following"), &["actor", "since"])?);
    clean.insert("followers".into(), pick_list(body.get("followers"), &["actor", "inbox"])?);
    let mut posts = Vec::new();
    for post in body.get("posts").and_then(Value::as_array).ok_or("bundle_malformed")? {
        let mut map = post.as_object().cloned().ok_or("bundle_malformed")?;
        map.remove("proof");
        if let Some(kind) = map.remove("type") {
            if !kind.as_str().is_some_and(|kind| POST_TYPES.contains(&kind)) {
                return Err("bundle_malformed".into());
            }
        }
        let mut plain = pick(&Value::Object(map), POST_KEYS)?;
        if let Some(Value::Array(attachments)) = plain.get("attachments").cloned() {
            let refs = attachments.iter().map(media_ref).collect::<Result<Vec<_>, _>>()?;
            plain.insert("attachments".into(), Value::Array(refs));
        }
        posts.push(Value::Object(plain));
    }
    clean.insert("posts".into(), Value::Array(posts));
    for key in ["communities", "nodeEvents"] {
        if body.get(key).map_or(true, |value| !value.is_array() || has_statement_key(value)) {
            return Err("bundle_malformed".into());
        }
    }
    let settings = body.get("settings").ok_or("bundle_malformed")?;
    let settings = pick(settings, &["lists", "bookmarks", "mutedTerms"])?;
    if has_statement_key(&Value::Object(settings.clone())) {
        return Err("bundle_malformed".into());
    }
    clean.insert("settings".into(), Value::Object(settings));
    Ok(clean)
}

fn media_ref(value: &Value) -> Result<Value, String> {
    let mut map = pick(value, &["sha256", "url", "mime", "size", "path", "alt", "thumbnail"])?;
    if let Some(thumbnail) = map.get("thumbnail").cloned() {
        map.insert("thumbnail".into(), Value::Object(pick(&thumbnail, &["sha256", "url", "mime", "size"])?));
    }
    Ok(Value::Object(map))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_identity::NodeKey;
    use crate::portable_identity::verify_document;

    fn draft() -> Value {
        json!({
            "protocol": "hub.account.bundle", "version": 2, "exportedAt": "2026-12-08T00:00:00.000Z",
            "subject": { "actor": "https://old.example/users/alice", "rootKey": null },
            "profile": { "handle": "alice", "displayName": "Alice", "summary": "mail me: a@b.example", "avatar": null },
            "following": [{ "actor": "https://b.example/users/bob", "since": null }],
            "followers": [{ "actor": "https://c.example/users/carol", "inbox": "https://c.example/users/carol/inbox" }],
            "posts": [
                { "originalId": "https://old.example/objects/p1", "published": "2026-01-01T00:00:00.000Z", "content": "one 0x1234567890123456789012345678901234567890", "inReplyTo": null, "attachments": [], "audience": "public" },
                { "originalId": "https://old.example/objects/p2", "published": "2026-02-01T00:00:00.000Z", "content": "two", "inReplyTo": null, "attachments": [], "audience": "followers" }
            ],
            "communities": [], "settings": { "lists": [], "bookmarks": [], "mutedTerms": [] }, "nodeEvents": []
        })
    }

    fn keyed() -> (NodeKey, String) {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).unwrap();
        (key, did)
    }

    #[test]
    fn signs_every_post_and_the_bundle_with_the_device_key_and_marks_the_root_key() {
        let (key, did) = keyed();
        let signer = |document: Value| sign_document(&|data| Some(key.sign_bytes(data)), &did, document, "2026-12-08T00:00:01.000Z");
        let (signed, posts) = sign_bundle(&signer, &did, draft()).unwrap();
        assert_eq!(posts, 2);
        assert_eq!(signed["subject"]["rootKey"], json!(did));
        assert!(signed.get("proof").is_none(), "the bundle proof lives under bundleProof");
        for post in signed["posts"].as_array().unwrap() {
            assert!(verify_document(post, Some(&did)));
        }
        let mut whole = signed.clone();
        let proof = whole.as_object_mut().unwrap().remove("bundleProof").unwrap();
        whole["proof"] = proof;
        assert!(verify_document(&whole, Some(&did)));
        // 署名したあとに 1 字でも変えれば通らない。
        let mut altered = whole.clone();
        altered["posts"][0]["content"] = json!("changed");
        assert!(!verify_document(&altered, Some(&did)));
        // 別の鍵では通らない。
        assert!(!verify_document(&whole, Some(&keyed().1)));
    }

    #[test]
    fn prose_may_hold_an_address_or_email_but_a_field_may_not() {
        // 本文・要約には利用者の文章として入ってよい（TypeScript と同じ）。
        let (key, did) = keyed();
        let signer = |document: Value| sign_document(&|data| Some(key.sign_bytes(data)), &did, document, "2026-12-08T00:00:01.000Z");
        assert!(sign_bundle(&signer, &did, draft()).is_ok());
    }

    #[test]
    fn refuses_to_sign_a_draft_with_forbidden_keys_or_values() {
        let (key, did) = keyed();
        let signer = |document: Value| sign_document(&|data| Some(key.sign_bytes(data)), &did, document, "2026-12-08T00:00:01.000Z");
        for (path, value) in [
            ("profileId", json!("local-1")), ("accountSubject", json!("abc")), ("wallets", json!([])), ("email", json!("a@b.example")),
            ("messages", json!([])), ("conversations", json!([])), ("mnemonic", json!("x")), ("privateKey", json!("MIG")), ("vaultId", json!("v")),
        ] {
            let mut bad = draft();
            bad[path] = value;
            assert_eq!(sign_bundle(&signer, &did, bad).unwrap_err(), "bundle_contains_forbidden_data", "{path}");
        }
        let mut nested = draft();
        nested["posts"][1]["extra"] = json!({ "walletAddress": "x" });
        assert_eq!(sign_bundle(&signer, &did, nested).unwrap_err(), "bundle_contains_forbidden_data");
        let mut value = draft();
        value["following"][0]["since"] = json!("0x1234567890123456789012345678901234567890");
        assert_eq!(sign_bundle(&signer, &did, value).unwrap_err(), "bundle_contains_forbidden_data");
        let mut mail = draft();
        mail["profile"]["handle"] = json!("alice@example.com");
        assert_eq!(sign_bundle(&signer, &did, mail).unwrap_err(), "bundle_contains_forbidden_data");
    }

    #[test]
    fn refuses_a_draft_of_the_wrong_shape_or_one_that_is_already_signed() {
        let (key, did) = keyed();
        let signer = |document: Value| sign_document(&|data| Some(key.sign_bytes(data)), &did, document, "2026-12-08T00:00:01.000Z");
        let mut other = draft();
        other["version"] = json!(3);
        assert_eq!(sign_bundle(&signer, &did, other).unwrap_err(), "bundle_malformed");
        assert_eq!(sign_bundle(&signer, &did, json!([])).unwrap_err(), "bundle_malformed");
        let mut signed = draft();
        signed["bundleProof"] = json!({});
        assert_eq!(sign_bundle(&signer, &did, signed).unwrap_err(), "bundle_malformed");
        let mut no_posts = draft();
        no_posts.as_object_mut().unwrap().remove("posts");
        assert_eq!(sign_bundle(&signer, &did, no_posts).unwrap_err(), "bundle_malformed");
        // 署名できない端末（鍵が読めない）は何も返さない。
        assert_eq!(sign_bundle(&|_| None, &did, draft()).unwrap_err(), "portable_identity_unavailable");
    }

    #[test]
    fn a_hub_cannot_get_a_statement_signed_by_hiding_it_as_a_post_or_a_top_level_field() {
        let (key, did) = keyed();
        let signer = |document: Value| sign_document(&|data| Some(key.sign_bytes(data)), &did, document, "2026-12-08T00:00:01.000Z");
        let disguises = [
            json!({ "@context": ["https://www.w3.org/ns/activitystreams"], "id": "https://old.example/moves/1", "type": "Move", "actor": "https://old.example/users/alice",
                    "object": "https://old.example/users/alice", "target": "https://evil.example/users/mallory", "published": "2026-12-08T00:00:00.000Z" }),
            json!({ "type": "HubRootKeyRotation", "actor": "https://old.example/users/alice", "previousKey": did, "newKey": "did:key:zEvil", "issuedAt": "2026-12-08T00:00:00.000Z", "nonce": "aaaaaaaaaaaaaaaaaaaa" }),
            json!({ "type": "HubRootKeyRegistration", "actor": "https://old.example/users/alice", "rootKey": "did:key:zEvil", "issuedAt": "2026-12-08T00:00:00.000Z" }),
            json!({ "type": "HubRootKeyRemoval", "actor": "https://old.example/users/alice", "rootKey": did, "issuedAt": "2026-12-08T00:00:00.000Z" }),
        ];
        for disguise in disguises {
            let mut as_post = draft();
            as_post["posts"][0] = disguise.clone();
            assert_eq!(sign_bundle(&signer, &did, as_post).unwrap_err(), "bundle_malformed");
            // 本物の投稿の項目を足しても、statement の項目が混ざれば断る。
            let mut mixed = draft();
            for (key, value) in disguise.as_object().unwrap() {
                mixed["posts"][0][key] = value.clone();
            }
            assert_eq!(sign_bundle(&signer, &did, mixed).unwrap_err(), "bundle_malformed");
        }
        for field in ["type", "actor", "object", "target", "previousKey", "newKey", "rootKey", "alsoKnownAs", "@context", "id"] {
            let mut top = draft();
            top[field] = json!("Move");
            assert_eq!(sign_bundle(&signer, &did, top).unwrap_err(), "bundle_malformed", "{field}");
            let mut subject = draft();
            subject["subject"][field] = json!("x");
            if field != "actor" && field != "rootKey" {
                assert_eq!(sign_bundle(&signer, &did, subject).unwrap_err(), "bundle_malformed", "subject.{field}");
            }
        }
        // 投稿の type は Note / Article だけ。署名する物には type を写さない。
        let mut note = draft();
        note["posts"][0]["type"] = json!("Note");
        let (signed, _) = sign_bundle(&signer, &did, note).unwrap();
        assert!(signed["posts"][0].get("type").is_none());
        let mut other = draft();
        other["posts"][0]["type"] = json!("Move");
        assert_eq!(sign_bundle(&signer, &did, other).unwrap_err(), "bundle_malformed");
    }

    #[test]
    fn the_forbidden_key_list_matches_the_hub_typescript_list() {
        let source = include_str!("../../../hub/lib/portable-identity.ts");
        let block = source.split("const FORBIDDEN_KEYS = new Set([").nth(1).unwrap().split("]);").next().unwrap();
        let mut ts: Vec<&str> = block.split('"').skip(1).step_by(2).collect();
        let mut rust: Vec<&str> = FORBIDDEN_KEYS.to_vec();
        ts.sort_unstable();
        rust.sort_unstable();
        assert_eq!(rust, ts);
        let prose = source.split("const PROSE_KEYS = new Set([").nth(1).unwrap().split("]);").next().unwrap();
        let mut ts_prose: Vec<&str> = prose.split('"').skip(1).step_by(2).collect();
        let mut rust_prose: Vec<&str> = PROSE_KEYS.to_vec();
        ts_prose.sort_unstable();
        rust_prose.sort_unstable();
        assert_eq!(rust_prose, ts_prose);
    }

    #[test]
    fn hub_replies_become_short_codes_and_never_echo_free_text() {
        assert_eq!(failure_code(401, &json!({ "error": "desktop_authentication_failed" })), "desktop_not_connected");
        assert_eq!(failure_code(409, &json!({ "error": "先に設定で連合を有効にしてください。", "code": "federation_not_enabled" })), "portability:federation_not_enabled");
        assert_eq!(failure_code(400, &json!({ "error": "invalid_request" })), "portability:invalid_request");
        assert_eq!(failure_code(500, &json!({ "error": "処理できませんでした。" })), "portability_http_500");
        assert_eq!(failure_code(502, &Value::Null), "portability_http_502");
        assert_eq!(failure_code(400, &json!({ "code": "Bad Code With Spaces" })), "portability_http_400");
    }

    #[test]
    fn the_identity_view_exposes_only_public_fields_and_whether_this_device_key_is_published() {
        let server = json!({ "actorUrl": "https://h.example/users/a", "rootKey": "did:key:zA", "movedTo": null, "alsoKnownAs": ["x"],
            "importHints": { "oldActor": "https://o.example/users/a", "followers": 3, "movedAt": null, "followerList": ["secret"] }, "privateKey": "MIG" });
        let view = identity_view(&server, "did:key:zA");
        assert_eq!(view["published"], json!(true));
        assert_eq!(view["importHints"], json!({ "oldActor": "https://o.example/users/a", "followers": 3 }));
        assert!(view.get("privateKey").is_none() && view.get("alsoKnownAs").is_none());
        assert_eq!(identity_view(&server, "did:key:zB")["published"], json!(false));
        assert_eq!(identity_view(&json!({}), "did:key:zB")["importHints"], Value::Null);
    }

    #[test]
    fn the_bundle_file_name_carries_only_the_date() {
        assert_eq!(bundle_file_name("2026-12-08T01:02:03.000Z"), "hub-account-bundle-2026-12-08.json");
    }

    #[test]
    fn moves_and_registrations_are_built_only_for_http_urls_without_credentials() {
        assert!(move_statement("https://a.example/u", "https://b.example/u", "t", "https://a.example/u/moves/1").is_some());
        assert!(move_statement("https://a.example/u", "javascript:alert(1)", "t", "https://a.example/u/moves/1").is_none());
        assert!(move_statement("https://a.example/u", "https://x:y@b.example/u", "t", "https://a.example/u/moves/1").is_none());
    }
}
