//! 公開投稿の受け渡しの窓口：Hub からの読み取り（署名つき公開投稿とブロックリスト）、自分の投稿の署名、窓の橋への命令、時間線へ出す一覧。
//!
//! Hub の窓口（読み取りだけ）:
//!   GET /api/client/network/posts?authors=<did:key>,...  → { posts: [...], tombstones: [...] }（公開で、隠れていない物だけ）
//!   GET /api/client/network/blocklist                    → { authors: [...], origins: [...], cids: [...] }
//! どちらも Desktop の assertion で呼ぶ。署名は端末が全部確かめ直すので、Hub の答えは材料でしかない。
//! 窓から来る命令は主窓だけ。窓が渡すのは題と本文、接続の ID、相手から来た文書で、宛先は全部ここで組む。

use serde_json::{json, Value};

use crate::media_cache::MediaCache;
use crate::object_post::{cid_of, normalize_hub, Store, POST_TYPE, TOMBSTONE_TYPE};
use crate::object_swarm::{self as swarm, Bundle};

fn base_url(base: &str, path: &str) -> String {
    format!("{}/api/client/network/{path}", base.trim_end_matches('/'))
}

async fn authed(base: &str, request: crate::media_declaration_net::HubRequest) -> Result<crate::media_declaration_net::HubRequest, String> {
    if crate::dev_p2p::object_hub_without_auth() {
        return Ok(request);
    }
    Ok(request.bearer_auth(crate::media_declaration_net::assertion(base).await?))
}

pub async fn fetch_posts(base: &str, authors: &[String]) -> Result<Value, String> {
    let mut url = reqwest::Url::parse(&base_url(base, "posts")).map_err(|_| "ハブの接続先が正しくありません".to_owned())?;
    url.query_pairs_mut().append_pair("authors", &authors.join(","));
    let request = authed(base, crate::media_declaration_net::client()?.get(url)).await?;
    crate::media_declaration_net::send(request).await
}

pub async fn fetch_blocklist(base: &str) -> Result<Value, String> {
    let request = authed(base, crate::media_declaration_net::client()?.get(base_url(base, "blocklist"))).await?;
    crate::media_declaration_net::send(request).await
}

/// 端末で署名した公開物（hub.post.signed またはその取り消し）を Hub へ渡す。Hub は自分の根鍵の登録と、門・非公開・隠しの有無を確かめ、
/// 署名済みの公開物だけを保管する。秘密鍵は渡らない（署名は端末で済んでいる）。
pub async fn push_object(base: &str, doc: &Value) -> Result<Value, String> {
    let request = authed(base, crate::media_declaration_net::client()?.post(base_url(base, "posts")).json(&json!({ "object": doc }))).await?;
    crate::media_declaration_net::send(request).await
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn hub_base() -> String {
    crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref())
}

/// 自分の署名つき公開投稿を作って端末に置く。
pub async fn publish_own(node: &crate::personal_node::PersonalNodeService, storage: &str, title: &str, body: &str) -> Result<Value, String> {
    let did = crate::media_declaration::own_did(node)?;
    let hub = normalize_hub(&hub_base())?;
    swarm::refresh_context(storage, &hub, Some(did.clone())).await;
    let issued = now_iso();
    let statement = json!({
        "v": 1, "type": POST_TYPE, "post": format!("p-{}", crate::media_swarm_net::random_hex(8)), "revision": 1, "author": did,
        "issuedAt": issued, "title": title, "body": body, "bodyFormat": "plain", "attachments": [], "previous": null, "hub": hub, "visibility": "public",
    });
    let signed = node.sign_document(&did, statement, &issued).ok_or("portable_identity_unavailable")?;
    let mut store = Store::load(storage);
    // 自分だけの集合で取り込むと、整理がフォロー中の作者の保管を消してしまう。
    let mut allowed = swarm::allowed_authors();
    allowed.insert(did.clone());
    let out = store.absorb(std::slice::from_ref(&signed), &[], &allowed, None);
    if out.posts != 1 {
        return Err(format!("object_refused:{}", out.refused.keys().next().copied().unwrap_or("invalid")));
    }
    store.save(storage)?;
    // 告知は次の整理でも行う。ここで出せなくても投稿は端末に残る。
    let _ = swarm::announce_feeds(storage, &hub).await;
    Ok(json!({ "cid": cid_of(&signed), "post": signed.get("post").cloned().unwrap_or(Value::Null), "author": did }))
}

/// 自分の投稿の取り消し（その投稿の全版）を署名して端末に置く。保管済みの版は消え、配る一式に取り消しが載る。
pub fn withdraw_own(node: &crate::personal_node::PersonalNodeService, storage: &str, post: &str) -> Result<usize, String> {
    let did = crate::media_declaration::own_did(node)?;
    let mut store = Store::load(storage);
    let mut allowed = swarm::allowed_authors();
    allowed.insert(did.clone());
    let top = store.live(&allowed).into_iter().filter(|p| p.author == did && p.post == post).map(|p| p.revision).max();
    // 上限を超えた版を後から出しても覆えるよう、見つからなくても revision 1 の取り消しは作らず、見つかった最大の版で作る。
    let Some(revision) = top else { return Ok(0) };
    let issued = now_iso();
    let statement = json!({ "v": 1, "type": TOMBSTONE_TYPE, "post": post, "revision": revision, "author": did, "issuedAt": issued });
    let signed = node.sign_document(&did, statement, &issued).ok_or("portable_identity_unavailable")?;
    let out = store.absorb(&[], std::slice::from_ref(&signed), &allowed, None);
    store.save(storage)?;
    Ok(out.tombstones)
}

/// 時間線へ出す一覧：保管している公開投稿（署名と許可を毎回確かめ直したもの）。`sync` なら先に仲間の端末へ取りに行く。
pub async fn peer_feed(storage: &str, sync: bool, own: Option<String>) -> Value {
    if !MediaCache::open(storage).map(|c| c.settings().posts).unwrap_or(false) {
        return json!({ "enabled": false, "items": [] });
    }
    let hub = hub_base();
    let mut taken = 0;
    swarm::refresh_context(storage, &hub, own).await;
    if sync {
        taken = swarm::sync_from_peers(storage, &hub).await.unwrap_or(0);
    }
    let store = Store::load(storage);
    let allowed = swarm::allowed_authors();
    let items: Vec<Value> = store
        .live(&allowed)
        .into_iter()
        .take(100)
        .map(|p| {
            json!({
                "cid": p.cid, "post": p.post, "revision": p.revision, "author": p.author, "hub": p.hub, "issuedAt": p.issued_at, "title": p.title, "body": p.body,
                "attachments": p.attachments.iter().map(|(t, i)| json!({ "type": t, "id": i })).collect::<Vec<_>>(),
                "viaPeers": store.via_peers.contains(&p.cid),
            })
        })
        .collect();
    json!({ "enabled": true, "taken": taken, "items": items })
}

// ---------------------------------------------------------------------------
// Tauri コマンド
// ---------------------------------------------------------------------------

type State<'a> = tauri::State<'a, std::sync::Arc<crate::RunnerState>>;

async fn storage_of(state: &State<'_>) -> Result<String, String> {
    let node = state.node.as_ref().ok_or("media_unavailable:node_storage")?;
    let path = node.status().await.storage_path;
    if path.is_empty() {
        return Err("media_unavailable:node_storage".into());
    }
    Ok(path)
}

fn conn_arg(value: &str) -> Result<&str, String> {
    if value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()) { Ok(value) } else { Err("object_swarm_conn".into()) }
}

fn bundle_json(bundle: &Bundle) -> Value {
    json!({ "posts": bundle.posts, "tombs": bundle.tombs })
}

#[tauri::command]
pub async fn object_swarm_attach(webview: tauri::Webview, state: State<'_>) -> Result<swarm::Status, String> {
    crate::native_pi(&webview)?;
    swarm::attach(&storage_of(&state).await?);
    Ok(swarm::status())
}

#[tauri::command]
pub async fn object_swarm_status() -> swarm::Status {
    swarm::status()
}

#[tauri::command]
pub async fn object_swarm_signal_out(webview: tauri::Webview, conn: String, kind: String, sdp: String) -> Result<(), String> {
    crate::native_pi(&webview)?;
    swarm::bridge().signal_out(conn_arg(&conn)?, &kind, &sdp).await.map_err(String::from)
}

#[tauri::command]
pub async fn object_swarm_ready(webview: tauri::Webview, conn: String) -> Result<(), String> {
    crate::native_pi(&webview)?;
    swarm::bridge().ready(conn_arg(&conn)?).map_err(String::from)
}

/// 窓が相手から受け取った一式。検査は Rust（`Store::absorb`）。
#[tauri::command]
pub async fn object_swarm_bundle(webview: tauri::Webview, conn: String, rid: u64, posts: Vec<Value>, tombs: Vec<Value>) -> Result<(), String> {
    crate::native_pi(&webview)?;
    swarm::bridge().bundle_in(conn_arg(&conn)?, rid, Bundle { posts, tombs }).map_err(String::from)
}

#[tauri::command]
pub async fn object_swarm_fail(webview: tauri::Webview, conn: String, rid: Option<u64>, reason: String) -> Result<(), String> {
    crate::native_pi(&webview)?;
    swarm::bridge().fail(conn_arg(&conn)?, rid, &reason);
    Ok(())
}

#[tauri::command]
pub async fn object_swarm_closed(webview: tauri::Webview, conn: String) -> Result<(), String> {
    crate::native_pi(&webview)?;
    swarm::bridge().closed_by_window(conn_arg(&conn)?);
    Ok(())
}

/// 窓の相手が求めた一式。失敗は理由コード（missing / rate）の文字列。
#[tauri::command]
pub async fn object_swarm_serve(webview: tauri::Webview, conn: String) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    swarm::serve(conn_arg(&conn)?).await.map(|b| bundle_json(&b)).map_err(String::from)
}

#[tauri::command]
pub async fn object_posts_publish_own(webview: tauri::Webview, state: State<'_>, title: String, body: String) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let node = state.node.as_ref().ok_or("portable_identity_unavailable")?;
    publish_own(node, &storage_of(&state).await?, &title, &body).await
}

#[tauri::command]
pub async fn object_posts_withdraw_own(webview: tauri::Webview, state: State<'_>, post: String) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let node = state.node.as_ref().ok_or("portable_identity_unavailable")?;
    let storage = storage_of(&state).await?;
    let made = withdraw_own(node, &storage, &post)?;
    let _ = swarm::announce_feeds(&storage, &hub_base()).await;
    Ok(json!({ "withdrawn": made }))
}

/// 定期の整理（文脈の更新、Hub からの取り戻し、告知し直し）。設定がオフなら何にも触れない。
#[tauri::command]
pub async fn object_posts_maintain(webview: tauri::Webview, state: State<'_>) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let storage = storage_of(&state).await?;
    let own = state.node.as_ref().and_then(|n| crate::media_declaration::own_did(n).ok());
    if let Some(node) = state.node.as_ref() {
        let _ = crate::post_signing::flush_unpublished(node).await;
    }
    Ok(swarm::maintain(&storage, &hub_base(), own).await)
}

/// 時間線の穴埋め：Hub が届かない・遅いときに、フォロー中の作者の投稿を仲間の端末から集めて返す（仲間から受け取った印つき）。
#[tauri::command]
pub async fn object_posts_peer_feed(webview: tauri::Webview, state: State<'_>, sync: Option<bool>) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let storage = storage_of(&state).await?;
    let own = state.node.as_ref().and_then(|n| crate::media_declaration::own_did(n).ok());
    Ok(peer_feed(&storage, sync.unwrap_or(false), own).await)
}

/// 設定が変わったとき（lib.rs の media_p2p_settings_set から）。
pub async fn apply_settings(storage: &str) {
    swarm::apply_settings(storage).await;
}
