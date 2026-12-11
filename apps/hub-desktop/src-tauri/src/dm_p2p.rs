//! Device-to-device DM over Tor onion services, stage 1 (docs/hub-dm-p2p/DESIGN.md sections 3 to 7).
//!
//! This file holds the keyring, the Hub contact-card calls, the service lifecycle, the outbox worker and the Tauri
//! commands. Protocol rules live in `dm_p2p_proto`, storage in `dm_p2p_store`, Tor and the stream handlers in
//! `dm_p2p_net`. Only the bundled `main` window may call these commands.
//!
//! The Hub only ever sees the signed contact card (DM public key and onion addresses). Message bodies, read marks and
//! signalling never touch any operator server. Nothing here logs: never log bodies, onion addresses or keys.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::dm_p2p_net::{self as net, DmTor, Events, Node, Running};
use crate::dm_p2p_proto::{self as proto, DmKey};
use crate::dm_p2p_store::{dm_dir, Store};

const KEY_SERVICE: &str = "jkamma-hub-dm";
const KEY_ACCOUNT_DM: &str = "dm-key";
const KEY_ACCOUNT_STORE: &str = "store-key";
const KEY_ACCOUNT_ENC: &str = "enc-key";
/// Card is republished (fresh `issuedAt`, 30 days from now) once it is this old.
const CARD_REFRESH_MS: i64 = 10 * 24 * 60 * 60 * 1000;
const WORKER_TICK: Duration = Duration::from_secs(20);

type CmdResult = Result<Value, String>;

// ---------------------------------------------------------------------------
// Keyring (the only durable home of the DM key and the at-rest key)
// ---------------------------------------------------------------------------

fn entry(account: &str) -> Result<keyring::Entry, &'static str> {
    keyring::Entry::new(KEY_SERVICE, account).map_err(|_| "credential_store_unavailable")
}

fn get_secret(account: &str) -> Result<Option<[u8; 32]>, &'static str> {
    match entry(account)?.get_password() {
        Ok(text) => {
            let bytes = B64.decode(text.trim()).map_err(|_| "credential_store_unavailable")?;
            Ok(Some(bytes.try_into().map_err(|_| "credential_store_unavailable")?))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("credential_store_unavailable"),
    }
}

fn put_secret(account: &str, secret: &[u8; 32]) -> Result<(), &'static str> {
    let entry = entry(account)?;
    entry.set_password(&B64.encode(secret)).map_err(|_| "credential_store_unavailable")?;
    // A read-back rejects a store that accepts writes but forgets them.
    match entry.get_password() {
        Ok(text) if B64.decode(text.trim()).ok().as_deref() == Some(&secret[..]) => Ok(()),
        _ => Err("credential_store_unavailable"),
    }
}

fn secret_or_create(account: &str) -> Result<[u8; 32], &'static str> {
    if let Some(secret) = get_secret(account)? {
        return Ok(secret);
    }
    let mut secret = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut secret);
    put_secret(account, &secret)?;
    Ok(secret)
}

// ---------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------

struct Active {
    node: Arc<Node>,
    running: Running,
    worker: tokio::task::JoinHandle<()>,
}

struct Shared {
    store: Mutex<Option<Arc<Store>>>,
    tor: DmTor,
    run: tokio::sync::Mutex<Option<Active>>,
    kick: tokio::sync::Notify,
    inflight: Mutex<HashSet<String>>,
    wanted: AtomicBool,
    /// One open call-signalling link per peer (`dm_call_signal`). Held only in memory, never persisted.
    links: Mutex<std::collections::HashMap<String, tokio::sync::mpsc::UnboundedSender<String>>>,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| Shared {
        store: Mutex::new(None),
        tor: DmTor::default(),
        run: tokio::sync::Mutex::new(None),
        kick: tokio::sync::Notify::new(),
        inflight: Mutex::new(HashSet::new()),
        wanted: AtomicBool::new(false),
        links: Mutex::new(Default::default()),
    })
}

fn store() -> Result<Arc<Store>, String> {
    let shared = shared();
    let mut slot = shared.store.lock().map_err(|_| "dm_store".to_owned())?;
    if let Some(store) = slot.as_ref() {
        return Ok(store.clone());
    }
    let key = secret_or_create(KEY_ACCOUNT_STORE)?;
    let store = Arc::new(Store::open(&dm_dir().join("dm.sqlite"), key)?);
    *slot = Some(store.clone());
    Ok(store)
}

struct TauriEvents;

impl TauriEvents {
    fn emit(name: &str, payload: Value) {
        use tauri::Emitter as _;
        if let Some(app) = crate::hub_window::app_handle() {
            let _ = app.emit_to("main", name, payload);
        }
    }
}

impl Events for TauriEvents {
    fn message(&self, peer_key: &str, id: &str) {
        Self::emit("dm://message", json!({ "peerKey": peer_key, "id": id }));
    }
    fn status(&self, id: &str, status: &str) {
        Self::emit("dm://status", json!({ "id": id, "status": status }));
    }
    fn key_changed(&self, peer_key: &str) {
        Self::emit("dm://key-changed", json!({ "peerKey": peer_key }));
    }
    fn call(&self, peer_key: &str, payload: &str) {
        Self::emit("dm://call", json!({ "peerKey": peer_key, "body": payload }));
    }
    fn group(&self, event: &crate::dm_groups::GroupEvent) {
        use crate::dm_groups::GroupEvent as E;
        match event {
            E::Message { gref, id } => Self::emit("dm://group-message", json!({ "gref": gref, "id": id })),
            E::Changed { gref } => Self::emit("dm://group-changed", json!({ "gref": gref })),
            E::Left { gref } => Self::emit("dm://group-left", json!({ "gref": gref })),
            // Files reach the file receiver; the window hears about them through `dm://file`.
            E::File { .. } => {}
        }
    }
    fn link(&self, what: &str) {
        Self::emit("dm://link", json!({ "what": what }));
    }
    fn file(&self, peer_key: &str, transfer: &str, state: &str) {
        Self::emit("dm://file", json!({ "peerKey": peer_key, "transfer": transfer, "state": state }));
    }
}

fn main_only(window: &tauri::Webview) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("native_window_required".into())
    }
}

// ---------------------------------------------------------------------------
// Hub contact-card calls (the Hub stores and shows the card; it carries nothing else)
// ---------------------------------------------------------------------------

fn hub_base() -> String {
    crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref())
}

fn hub_failure() -> String {
    if crate::tor_net::anonymous_requested() {
        "tor_unavailable".into()
    } else {
        "hub_unavailable".into()
    }
}

async fn hub_call(method: reqwest::Method, path: &str, body: Option<Value>) -> Result<(u16, Value), String> {
    let base = hub_base();
    let assertion = match crate::desktop_account::assertion_if_registered(&base).await {
        Ok(Some(assertion)) => assertion,
        Ok(None) => return Err("desktop_not_connected".into()),
        Err(code) if code == "desktop_not_connected" => return Err(code),
        Err(_) => return Err(hub_failure()),
    };
    let origin = reqwest::Url::parse(&base).map_err(|_| "hub_unavailable".to_owned())?.origin().ascii_serialization();
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = crate::anon_http::shared_client(crate::tor_net::Dest::Hub, Duration::from_secs(20), true).map_err(|_| hub_failure())?;
    let mut request = client.request(method, url).bearer_auth(assertion).header(reqwest::header::ORIGIN, origin);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.map_err(|_| hub_failure())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|_| hub_failure())?;
    if bytes.len() > 128 * 1024 {
        return Err("hub_unavailable".into());
    }
    let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    Ok((status, value))
}

fn valid_visibility(value: &str) -> bool {
    matches!(value, "mutuals" | "followers" | "everyone")
}

fn profile_id_ok(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn peer_key_ok(value: &str) -> bool {
    proto::parse_public(value).is_some()
}

async fn put_card(card: &proto::Card, visibility: &str) -> Result<(), String> {
    let (status, _) = hub_call(reqwest::Method::PUT, "/api/client/dm-card", Some(json!({ "card": card, "visibility": visibility }))).await?;
    match status {
        200 | 204 => Ok(()),
        401 | 403 => Err("desktop_not_connected".into()),
        _ => Err(format!("card_publish_failed:{status}")),
    }
}

async fn delete_card() -> Result<(), String> {
    let (status, _) = hub_call(reqwest::Method::DELETE, "/api/client/dm-card", None).await?;
    match status {
        200 | 204 | 404 => Ok(()),
        _ => Err(format!("card_remove_failed:{status}")),
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

fn load_or_create_key() -> Result<Arc<DmKey>, String> {
    let seed = secret_or_create(KEY_ACCOUNT_DM)?;
    let enc_seed = secret_or_create(KEY_ACCOUNT_ENC)?;
    Ok(Arc::new(DmKey::from_seeds(&seed, &enc_seed)))
}

/// The group engine with its own at-rest key (derived from the store key, so the two databases never share one) and its
/// saved MLS state.
fn open_groups(key: &Arc<DmKey>) -> Result<Arc<crate::dm_groups::Groups>, String> {
    use sha2::Digest as _;
    let store_key = secret_or_create(KEY_ACCOUNT_STORE)?;
    let derive = |label: &str| -> [u8; 32] {
        let mut hasher = sha2::Sha256::new();
        hasher.update(label.as_bytes());
        hasher.update(store_key);
        hasher.finalize().into()
    };
    let dir = dm_dir();
    std::fs::create_dir_all(&dir).map_err(|_| "dm_store".to_owned())?;
    let db = crate::dm_groups::GroupStore::open(&dir.join("groups.sqlite"), derive("hub.dm.groups.db.v1"))?;
    let persist = crate::dm_groups::Persist { path: dir.join("groups.mls"), key: derive("hub.dm.groups.mls.v1") };
    Ok(Arc::new(crate::dm_groups::Groups::new(key.clone(), db, Some(persist))))
}

fn visibility_of(store: &Store) -> String {
    store.meta_get("visibility").ok().flatten().filter(|v| valid_visibility(v)).unwrap_or_else(|| "mutuals".into())
}

/// The mailbox onion this person's primary advertises (set when a second device was linked as the mailbox).
fn mailbox_onion_of(store: &Store) -> Option<String> {
    store.meta_get("mailbox_onion").ok().flatten().filter(|v| proto::valid_onion(v))
}

async fn publish(node: &Node, store: &Store) -> Result<(), String> {
    // A linked device and a mailbox device are not contacts: only the primary has a card.
    if node.is_linked() || node.multi.mailbox_role().is_some() {
        return Ok(());
    }
    let card = proto::make_card(&node.key, mailbox_onion_of(store), proto::now_ms(), proto::MAX_CARD_LIFETIME_MS);
    put_card(&card, &visibility_of(store)).await?;
    if let Ok(mut slot) = node.card.lock() {
        *slot = card;
    }
    let _ = store.meta_set("card_published_at", &proto::now_ms().to_string());
    Ok(())
}

/// Starts the service if it is not running. `publish_required`: on the user's `dm_enable` a failed card publication
/// rolls everything back; on a start-up resume the worker keeps trying.
async fn start(publish_required: bool) -> Result<(), String> {
    let shared = shared();
    let mut run = shared.run.lock().await;
    if run.is_some() {
        return Ok(());
    }
    let store = store()?;
    let key = load_or_create_key()?;
    let card = proto::make_card(&key, mailbox_onion_of(&store), proto::now_ms(), proto::MAX_CARD_LIFETIME_MS);
    let groups = open_groups(&key)?;
    let node = Arc::new(Node::with_groups(store.clone(), key, Arc::new(TauriEvents), card, groups));
    node.multi.set_staging_dir(dm_dir().join("files"));
    node.multi.set_sticker_root(dm_dir().join("stickers"));
    node.multi.set_mailbox_dir(dm_dir().join("mailbox"));
    node.restore_roles();
    node.start_groups();
    let running = net::launch(&shared.tor, node.clone()).await.map_err(|code| {
        if code == "tor_unavailable" {
            "tor_unavailable".to_owned()
        } else {
            code.to_owned()
        }
    });
    let running = match running {
        Ok(running) => running,
        Err(error) => {
            shared.tor.shutdown().await;
            return Err(error);
        }
    };
    if let Err(error) = publish(&node, &store).await {
        if publish_required {
            running.stop();
            shared.tor.shutdown().await;
            return Err(error);
        }
        let _ = store.meta_set("card_published_at", "0");
    }
    let worker = tokio::spawn(worker(node.clone()));
    *run = Some(Active { node, running, worker });
    Ok(())
}

async fn stop() {
    let shared = shared();
    let mut run = shared.run.lock().await;
    if let Some(active) = run.take() {
        active.worker.abort();
        active.running.stop();
    }
    shared.tor.shutdown().await;
    if let Ok(mut set) = shared.inflight.lock() {
        set.clear();
    }
    if let Ok(mut links) = shared.links.lock() {
        links.clear();
    }
    crate::dm_call::set_media_open(false);
}

/// Called once at app start: brings the service back when the user had DM turned on.
pub async fn resume() {
    let Ok(store) = store() else { return };
    if store.meta_get("card_delete_pending").ok().flatten().as_deref() == Some("1") && delete_card().await.is_ok() {
        let _ = store.meta_set("card_delete_pending", "0");
    }
    if store.meta_get("enabled").ok().flatten().as_deref() != Some("1") {
        return;
    }
    shared().wanted.store(true, Ordering::SeqCst);
    let mut delay = 30u64;
    while shared().wanted.load(Ordering::SeqCst) {
        if start(false).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(600);
    }
}

// ---------------------------------------------------------------------------
// Outbox worker (DESIGN section 5: sender retry, 1 -> 30 minutes, 30 days)
// ---------------------------------------------------------------------------

async fn worker(node: Arc<Node>) {
    let sh = shared();
    loop {
        tokio::select! {
            _ = sh.kick.notified() => {}
            _ = tokio::time::sleep(WORKER_TICK) => {}
        }
        let now = proto::now_ms();
        if let Ok(expired) = node.store.outbox_expire(now) {
            for id in expired {
                node.events.status(&id, "failed");
            }
        }
        let published_at = node.store.meta_get("card_published_at").ok().flatten().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        if now - published_at > CARD_REFRESH_MS {
            let _ = publish(&node, &node.store).await;
        }
        spawn_group_work(node.clone());
        let Ok(due) = node.store.outbox_due(now) else { continue };
        let mut by_peer: std::collections::BTreeMap<String, Vec<crate::dm_p2p_store::Outgoing>> = Default::default();
        for item in due {
            by_peer.entry(item.peer_key.clone()).or_default().push(item);
        }
        for (peer, items) in by_peer {
            let first = sh.inflight.lock().map(|mut set| set.insert(peer.clone())).unwrap_or(false);
            if !first {
                continue;
            }
            let node = node.clone();
            tokio::spawn(async move {
                deliver_to_peer(&node, &peer, items).await;
                if let Ok(mut set) = shared().inflight.lock() {
                    set.remove(&peer);
                }
            });
        }
    }
}

fn onion_of(peer_key: &str) -> Option<String> {
    let public = proto::parse_public(peer_key)?;
    Some(proto::onion_from_public(&public.to_bytes()))
}

/// Group, sync and link frames, the clock, and the mailbox (all once at a time).
fn spawn_group_work(node: Arc<Node>) {
    const KEY: &str = "\u{0}groups";
    let first = shared().inflight.lock().map(|mut set| set.insert(KEY.to_string())).unwrap_or(false);
    if !first {
        return;
    }
    tokio::spawn(async move {
        let dial = |onion: String| async move { shared().tor.connect(&onion).await.ok() };
        node.tick();
        node.flush(&dial).await;
        node.push_mailbox_config(&dial).await;
        node.collect_mailbox(&dial).await;
        node.collect_relays(&dial).await;
        if let Ok(mut set) = shared().inflight.lock() {
            set.remove(KEY);
        }
    });
}

async fn deliver_to_peer(node: &Node, peer: &str, items: Vec<crate::dm_p2p_store::Outgoing>) {
    let shared = shared();
    let mut acked: HashSet<String> = HashSet::new();
    if let Some(onion) = onion_of(peer) {
        if let Ok(stream) = shared.tor.connect(&onion).await {
            acked = node.deliver(stream, peer, &items).await.into_iter().collect();
        }
    }
    // Not reachable: leave the messages in the peer's mailbox when it has one (sealed to the peer's device, unreadable there).
    let rest: Vec<crate::dm_p2p_store::Outgoing> = items.iter().filter(|item| !acked.contains(&item.id)).cloned().collect();
    if !rest.is_empty() {
        let dial = |onion: String| async move { shared.tor.connect(&onion).await.ok() };
        acked.extend(node.deposit_messages(&dial, peer, &rest).await);
    }
    let now = proto::now_ms();
    for item in items.iter().filter(|item| !acked.contains(&item.id)) {
        let _ = node.store.outbox_failed_attempt(&item.id, now, proto::backoff_ms(item.attempts));
    }
}

async fn send_read_marks(node: Arc<Node>, peer: String, ids: Vec<String>) {
    let Some(onion) = onion_of(&peer) else { return };
    if let Ok(stream) = shared().tor.connect(&onion).await {
        node.send_read(stream, &peer, ids).await;
    }
}

// ---------------------------------------------------------------------------
// Commands (DESIGN section 7)
// ---------------------------------------------------------------------------

async fn status_value() -> CmdResult {
    let store = store()?;
    let run = shared().run.lock().await;
    let enabled = store.meta_get("enabled").ok().flatten().as_deref() == Some("1");
    let (tor_ready, onion) = match run.as_ref() {
        Some(active) => (true, Some(active.running.onion.clone())),
        None => (false, None),
    };
    Ok(json!({
        "enabled": enabled,
        "torReady": tor_ready,
        "connecting": enabled && !tor_ready,
        "onion": onion,
        "visibility": visibility_of(&store),
        "mailboxRole": match run.as_ref() {
            Some(active) if active.node.multi.mailbox_role().is_some() => "mailbox",
            Some(active) if active.node.mailbox_key().is_some() => "owner",
            _ => "none",
        },
        "linked": run.as_ref().map(|active| active.node.is_linked()).unwrap_or(false),
        "pending": store.pending_count()?,
    }))
}

#[tauri::command]
pub async fn dm_status(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    status_value().await
}

#[tauri::command]
pub async fn dm_enable(window: tauri::Webview, visibility: String) -> CmdResult {
    main_only(&window)?;
    if !valid_visibility(&visibility) {
        return Err("bad_visibility".into());
    }
    let store = store()?;
    store.meta_set("visibility", &visibility)?;
    shared().wanted.store(true, Ordering::SeqCst);
    if let Err(error) = start(true).await {
        shared().wanted.store(false, Ordering::SeqCst);
        return Err(error);
    }
    store.meta_set("enabled", "1")?;
    status_value().await
}

#[tauri::command]
pub async fn dm_disable(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let store = store()?;
    shared().wanted.store(false, Ordering::SeqCst);
    store.meta_set("enabled", "0")?;
    // The Hub copy goes first; if it cannot be reached it is retried at the next start (the card also expires in 30 days).
    let removed = delete_card().await.is_ok();
    store.meta_set("card_delete_pending", if removed { "0" } else { "1" })?;
    stop().await;
    let mut status = status_value().await?;
    status["cardRemoved"] = json!(removed);
    Ok(status)
}

#[tauri::command]
pub async fn dm_set_visibility(window: tauri::Webview, visibility: String) -> CmdResult {
    main_only(&window)?;
    if !valid_visibility(&visibility) {
        return Err("bad_visibility".into());
    }
    let store = store()?;
    store.meta_set("visibility", &visibility)?;
    let node = shared().run.lock().await.as_ref().map(|active| active.node.clone());
    if let Some(node) = node {
        publish(&node, &store).await?;
    }
    status_value().await
}

/// New DM key: the old onion stops, the card is published again under the new key. Existing conversations stay; peers see
/// a key change the next time they fetch the card.
#[tauri::command]
pub async fn dm_rotate_key(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let store = store()?;
    let was_running = shared().run.lock().await.is_some();
    let node = running_node().await;
    stop().await;
    // Groups, linked devices and the mailbox belong to the old key.
    match node {
        Some(node) => node.reset_multi(),
        None => {
            let _ = std::fs::remove_file(dm_dir().join("groups.mls"));
            let _ = open_groups(&load_or_create_key()?).map(|g| g.reset());
            for key in ["own_primary", "own_card", "role", "mailbox_onion", "mailbox_dirty"] {
                let _ = store.meta_set(key, "");
            }
        }
    }
    let mut seed = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
    put_secret(KEY_ACCOUNT_DM, &seed)?;
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
    put_secret(KEY_ACCOUNT_ENC, &seed)?;
    if was_running {
        start(true).await?;
    }
    drop(store);
    status_value().await
}

#[tauri::command]
pub async fn dm_conversations(window: tauri::Webview) -> Result<Vec<crate::dm_p2p_store::Conversation>, String> {
    main_only(&window)?;
    Ok(store()?.conversations()?)
}

#[tauri::command]
pub async fn dm_thread(window: tauri::Webview, peer_key: String, before: Option<i64>, limit: Option<usize>) -> Result<Vec<crate::dm_p2p_store::ThreadMessage>, String> {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    Ok(store()?.thread(&peer_key, before, limit.unwrap_or(50))?)
}

/// Fetches a profile's card from the Hub, verifies it and pins it (trust on first use).
#[tauri::command]
pub async fn dm_open(window: tauri::Webview, profile_id: String) -> CmdResult {
    main_only(&window)?;
    open_profile(&profile_id).await
}

/// This device's own DM public key (the `from` a peer sees on a message this device sends). A linked device writes through its
/// primary under the primary's key, so it has no key of its own to name and refuses.
pub(crate) async fn own_dm_key() -> Result<String, String> {
    let run = shared().run.lock().await;
    let active = run.as_ref().ok_or_else(|| "dm_disabled".to_owned())?;
    if active.node.is_linked() {
        return Err("p2p_dm_linked".into());
    }
    Ok(active.node.key.public_b64())
}

/// The DM key of a Hub profile (card fetched, verified and pinned as `dm_open` does). The P2P market uses it to address a seller.
pub(crate) async fn peer_key_for_profile(profile_id: &str) -> Result<String, String> {
    let opened = open_profile(profile_id).await?;
    opened.get("peerKey").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| "p2p_dm_unresolved".to_owned())
}

async fn open_profile(profile_id: &str) -> CmdResult {
    let profile_id = profile_id.to_owned();
    if !profile_id_ok(&profile_id) {
        return Ok(json!({ "error": "no_card" }));
    }
    let (status, body) = match hub_call(reqwest::Method::GET, &format!("/api/client/dm-card/{profile_id}"), None).await {
        Ok(reply) => reply,
        Err(code) if code == "tor_unavailable" => return Ok(json!({ "error": "tor_unavailable" })),
        Err(code) => return Err(code),
    };
    match status {
        200 => {}
        403 => return Ok(json!({ "error": "not_allowed" })),
        404 => return Ok(json!({ "error": "no_card" })),
        _ => return Err("hub_unavailable".into()),
    }
    let card: proto::Card = match body.get("card").cloned().and_then(|c| serde_json::from_value(c).ok()) {
        Some(card) => card,
        None => return Ok(json!({ "error": "card_invalid" })),
    };
    let now = proto::now_ms();
    if proto::validate_card(&card, now).is_err() {
        return Ok(json!({ "error": "card_invalid" }));
    }
    let store = store()?;
    if let Some(pin) = store.get_pin(&card.dm_key)? {
        if pin.state == "blocked" {
            return Ok(json!({ "error": "not_allowed" }));
        }
    }
    let handle = body.get("handle").and_then(Value::as_str).filter(|v| v.len() <= 64);
    let display_name = body.get("displayName").and_then(Value::as_str).filter(|v| v.chars().count() <= 100);
    // A different key for a profile we pinned earlier: keep the old pin, add the new one as a request, tell the user.
    let changed = store.pin_by_profile(&profile_id)?.is_some_and(|pin| pin.peer_key != card.dm_key);
    let state = if changed { "request" } else { "ok" };
    store.upsert_pin(&card, Some(&profile_id), handle, display_name, state, now)?;
    if changed && store.get_pin(&card.dm_key)?.is_some_and(|pin| pin.state == "request") {
        TauriEvents.key_changed(&card.dm_key);
    }
    Ok(json!({ "peerKey": card.dm_key }))
}

#[tauri::command]
pub async fn dm_send(window: tauri::Webview, peer_key: String, body: String, reply_to: Option<String>) -> CmdResult {
    main_only(&window)?;
    send_to_peer(peer_key, body, reply_to).await
}

/// Messages this device received (not its own) whose text contains `needle`, as (peer key, text), newest conversations first.
/// The AI delivery step uses it to find a buyer's delivery proof; it reads the same encrypted store the DM window reads.
pub(crate) fn received_containing(needle: &str, max_conversations: usize) -> Result<Vec<(String, String)>, String> {
    let store = store()?;
    let mut found = Vec::new();
    for conversation in store.conversations()?.into_iter().take(max_conversations) {
        if conversation.state != "ok" {
            continue;
        }
        for message in store.thread(&conversation.peer_key, None, 50)? {
            if !message.mine && message.body.contains(needle) {
                found.push((conversation.peer_key.clone(), message.body));
            }
        }
    }
    Ok(found)
}

/// Like [`received_containing`], for the conversations held as requests (the first message from a contact the user has not accepted).
/// Read-only: the contact is not accepted, its state does not change, and nothing is marked read. The AI delivery step uses it only
/// to look for a delivery proof, which it verifies itself before it trusts anything.
pub(crate) fn received_requests_containing(needle: &str, max_conversations: usize) -> Result<Vec<(String, String)>, String> {
    Ok(store()?.held_containing(needle, max_conversations, "request")?)
}

/// The send behind the AI delivery step: the contact is one whose delivery proof for the order was verified, so it may still be a
/// request. A blocked or unknown contact is refused as in [`send_to_peer`]; the contact's state is left as it is.
pub(crate) async fn send_to_order_peer(peer_key: String, body: String) -> CmdResult {
    send_inner(peer_key, body, None, true).await
}

/// The device-to-device send behind `dm_send` (and the AI delivery step): the peer must be pinned and accepted.
pub(crate) async fn send_to_peer(peer_key: String, body: String, reply_to: Option<String>) -> CmdResult {
    send_inner(peer_key, body, reply_to, false).await
}

async fn send_inner(peer_key: String, body: String, reply_to: Option<String>, allow_request: bool) -> CmdResult {
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    if !proto::valid_body(&body) {
        return Err("bad_body".into());
    }
    if reply_to.as_deref().is_some_and(|r| !proto::valid_message_id(r)) {
        return Err("bad_reply".into());
    }
    let node = shared().run.lock().await.as_ref().map(|active| active.node.clone()).ok_or_else(|| "dm_disabled".to_owned())?;
    let pin = node.store.get_pin(&peer_key)?.ok_or_else(|| "unknown_peer".to_owned())?;
    match pin.state.as_str() {
        "ok" => {}
        "request" if allow_request => {}
        "blocked" => return Err("blocked".into()),
        _ => return Err("not_accepted".into()),
    }
    if node.is_linked() {
        // A linked device writes in the person's name through the primary.
        let id = node.send_via_primary(&peer_key, &body, reply_to.as_deref()).map_err(str::to_owned)?;
        shared().kick.notify_one();
        return Ok(json!({ "id": id, "status": "pending" }));
    }
    let id = proto::new_message_id();
    let ts = proto::now_ms();
    node.store.insert_message(&id, &peer_key, true, ts, &body, reply_to.as_deref(), "pending", false)?;
    node.store.outbox_add(&id, ts)?;
    shared().kick.notify_one();
    Ok(json!({ "id": id, "status": "pending" }))
}

#[tauri::command]
pub async fn dm_mark_read(window: tauri::Webview, peer_key: String) -> Result<(), String> {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    let store = store()?;
    let ids = store.mark_read(&peer_key)?;
    let legacy_on = store.meta_get("read_receipts").ok().flatten().as_deref() != Some("0");
    let node = shared().run.lock().await.as_ref().map(|active| active.node.clone());
    let prefs_on = node.as_ref().map(|node| node.multi.receipts().may_send_read(crate::dm_files::ChatKind::OneToOne)).unwrap_or(true);
    if legacy_on && prefs_on && !ids.is_empty() {
        if let Some(node) = node {
            tokio::spawn(send_read_marks(node, peer_key, ids));
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn dm_accept(window: tauri::Webview, peer_key: String) -> Result<(), String> {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    if store()?.set_state(&peer_key, "ok")? {
        Ok(())
    } else {
        Err("unknown_peer".into())
    }
}

#[tauri::command]
pub async fn dm_block(window: tauri::Webview, peer_key: String) -> Result<(), String> {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    if store()?.set_state(&peer_key, "blocked")? {
        // A call with a peer that was just blocked ends at once (the window hangs up).
        TauriEvents::emit("dm://call-abort", json!({ "peerKey": peer_key }));
        Ok(())
    } else {
        Err("unknown_peer".into())
    }
}

// ---------------------------------------------------------------------------
// Calls (docs/hub-calls/DESIGN.md): signalling rides the DM channel, the media is a direct WebRTC connection in the window
// ---------------------------------------------------------------------------

async fn running_node() -> Option<Arc<Node>> {
    shared().run.lock().await.as_ref().map(|active| active.node.clone())
}

/// Opens (or reuses) the signalling link to a peer and queues one payload on it.
fn call_send(node: Arc<Node>, peer: String, payload: String) -> Result<(), String> {
    let sh = shared();
    for _ in 0..2 {
        let tx = {
            let mut links = sh.links.lock().map_err(|_| "call_link".to_owned())?;
            match links.get(&peer) {
                Some(tx) if !tx.is_closed() => tx.clone(),
                _ => {
                    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                    links.insert(peer.clone(), tx.clone());
                    let (node, peer) = (node.clone(), peer.clone());
                    tokio::spawn(async move {
                        // A write that fails on a dead connection is repeated once on a new one (a hangup must not be lost).
                        let mut rx = rx;
                        let mut carry: Option<String> = None;
                        let mut reached = false;
                        for _ in 0..2 {
                            let Some(onion) = onion_of(&peer) else { break };
                            let Ok(stream) = shared().tor.connect(&onion).await else { break };
                            match node.call_link_with(stream, &peer, &mut rx, &mut carry).await {
                                Ok(()) => {
                                    reached = true;
                                    break;
                                }
                                Err(_) if carry.is_some() => continue,
                                Err(_) => break,
                            }
                        }
                        if let Ok(mut links) = shared().links.lock() {
                            if links.get(&peer).is_some_and(|tx| tx.is_closed()) {
                                links.remove(&peer);
                            }
                        }
                        if !reached {
                            TauriEvents::emit("dm://call-link-failed", json!({ "peerKey": peer }));
                        }
                    });
                    tx
                }
            }
        };
        if tx.send(payload.clone()).is_ok() {
            return Ok(());
        }
        if let Ok(mut links) = sh.links.lock() {
            links.remove(&peer);
        }
    }
    Err("call_link".into())
}

fn call_gate(node: &Node, peer_key: &str) -> Result<(), String> {
    let pin = node.store.get_pin(peer_key)?;
    crate::dm_call::call_allowed(pin.as_ref().map(|pin| pin.state.as_str()), crate::dm_call::anonymous_now()).map_err(str::to_owned)
}

/// Whether a call to this peer may be placed now. The window shows a short notice for a refusal.
#[tauri::command]
pub async fn dm_call_check(window: tauri::Webview, peer_key: String) -> CmdResult {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    if crate::dm_call::anonymous_now() {
        return Ok(json!({ "ok": false, "reason": "anonymous_mode" }));
    }
    let Some(node) = running_node().await else { return Ok(json!({ "ok": false, "reason": "dm_disabled" })) };
    match call_gate(&node, &peer_key) {
        Ok(()) => Ok(json!({ "ok": true })),
        Err(reason) => Ok(json!({ "ok": false, "reason": reason })),
    }
}

/// Sends one call signalling payload (offer, answer, candidate or end) to an accepted peer, sealed and signed like a DM.
#[tauri::command]
pub async fn dm_call_signal(window: tauri::Webview, peer_key: String, body: String) -> CmdResult {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    let node = running_node().await.ok_or_else(|| "dm_disabled".to_owned())?;
    call_gate(&node, &peer_key)?;
    crate::dm_call::parse_call_payload(&body).map_err(str::to_owned)?;
    call_send(node, peer_key, body)?;
    Ok(json!({ "ok": true }))
}

/// The window may use the microphone and camera only between `open: true` and `open: false` (the length of a call).
#[tauri::command]
pub async fn dm_call_media(window: tauri::Webview, open: bool) -> Result<(), String> {
    main_only(&window)?;
    if open && crate::dm_call::anonymous_now() {
        return Err("anonymous_mode".into());
    }
    crate::dm_call::set_media_open(open);
    Ok(())
}

/// The one-time notice before the first call. `ack: true` records that it was shown and accepted; returns whether it was.
#[tauri::command]
pub async fn dm_call_notice(window: tauri::Webview, ack: bool) -> Result<bool, String> {
    main_only(&window)?;
    let store = store()?;
    if ack {
        store.meta_set("call_notice_seen", "1")?;
        return Ok(true);
    }
    Ok(store.meta_get("call_notice_seen")?.as_deref() == Some("1"))
}

/// One history line for the conversation: direction, time (taken here) and `missed` or `ended`.
#[tauri::command]
pub async fn dm_call_log(window: tauri::Webview, peer_key: String, call_id: String, mine: bool, outcome: String) -> Result<(), String> {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) || !proto::valid_message_id(&call_id) || !crate::dm_call::valid_outcome(&outcome) {
        return Err("bad_call".into());
    }
    store()?.insert_call(&call_id, &peer_key, mine, proto::now_ms(), &outcome)?;
    Ok(())
}

#[tauri::command]
pub async fn dm_call_history(window: tauri::Webview, peer_key: String) -> Result<Vec<crate::dm_p2p_store::CallLine>, String> {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    Ok(store()?.calls_of(&peer_key, 100)?)
}

// ---------------------------------------------------------------------------
// Own devices and the mailbox (lane L3)
// ---------------------------------------------------------------------------

fn code_of(code: &'static str) -> String {
    code.to_owned()
}

async fn the_node() -> Result<Arc<Node>, String> {
    running_node().await.ok_or_else(|| "dm_disabled".to_owned())
}

/// New device: make an offer (text and QR code). `as_mailbox`: this device becomes the person's always-on mailbox.
#[tauri::command]
pub async fn dm_link_offer(window: tauri::Webview, as_mailbox: Option<bool>) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let text = node.link_offer(as_mailbox.unwrap_or(false)).map_err(code_of)?;
    Ok(json!({ "offer": text }))
}

/// New device: the six digits to compare, once the primary's request arrived.
#[tauri::command]
pub async fn dm_link_code(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    // The new device's digits, or (on the primary) the primary's: whichever side has them.
    let code = node.link_code_new().or_else(|_| node.link_code_primary()).map_err(code_of)?;
    Ok(json!({ "code": code }))
}

/// New device: the person typed the code shown on the primary.
#[tauri::command]
pub async fn dm_link_accept(window: tauri::Webview, code: String) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    node.link_accept(&code).map_err(code_of)?;
    shared().kick.notify_one();
    status_value().await
}

/// Primary: read an offer. Returns the six digits to show.
#[tauri::command]
pub async fn dm_link_begin(window: tauri::Webview, offer: String) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    node.link_begin(&offer).map_err(code_of)?;
    shared().kick.notify_one();
    // The digits follow once the new device answered: event `link:code`, then `dm_link_code`.
    Ok(json!({ "code": null, "pending": true }))
}

/// Primary: the person typed the code the new device shows. `history`: "none", "week", "month" or "all".
#[tauri::command]
pub async fn dm_link_confirm(window: tauri::Webview, code: String, history: Option<String>, as_mailbox: Option<bool>) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let policy = crate::dm_p2p_proto::device_link::HistoryPolicy::parse(history.as_deref().unwrap_or("none"));
    let key = node.link_confirm(&code, policy, as_mailbox.unwrap_or(false)).map_err(code_of)?;
    if as_mailbox.unwrap_or(false) {
        // The card now names the mailbox: publish it again.
        let store = store()?;
        let _ = publish(&node, &store).await;
    }
    shared().kick.notify_one();
    Ok(json!({ "deviceKey": key }))
}

#[tauri::command]
pub async fn dm_link_deny(window: tauri::Webview) -> Result<(), String> {
    main_only(&window)?;
    the_node().await?.link_deny().map_err(code_of)?;
    shared().kick.notify_one();
    Ok(())
}

#[tauri::command]
pub async fn dm_devices(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let devices: Vec<Value> = node.own_device_list().into_iter().map(|(key, added_at, mailbox)| json!({ "deviceKey": key, "addedAt": added_at, "mailbox": mailbox })).collect();
    Ok(json!({ "linked": node.is_linked(), "devices": devices }))
}

/// Primary: remove an own device (a linked device or the mailbox). It leaves every group this device may commit in.
#[tauri::command]
pub async fn dm_device_remove(window: tauri::Webview, device_key: String) -> CmdResult {
    main_only(&window)?;
    if !peer_key_ok(&device_key) {
        return Err("bad_peer".into());
    }
    let node = the_node().await?;
    let was_mailbox = node.mailbox_key().as_deref() == Some(device_key.as_str());
    let others = node.link_remove(&device_key).map_err(code_of)?;
    if was_mailbox {
        let store = store()?;
        let _ = publish(&node, &store).await;
    }
    shared().kick.notify_one();
    Ok(json!({ "removed": true, "otherAdminNeeded": others }))
}

/// On the second device: start as this person's mailbox (returns the offer to show to the primary). The primary completes
/// it with `dm_link_confirm(..., as_mailbox: true)`.
#[tauri::command]
pub async fn dm_mailbox_enable(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let text = node.link_offer(true).map_err(code_of)?;
    Ok(json!({ "offer": text }))
}

/// On the primary: remove the mailbox device. On a mailbox device: stop being one and forget the owner.
#[tauri::command]
pub async fn dm_mailbox_disable(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    if node.multi.mailbox_role().is_some() {
        node.reset_multi();
        return status_value().await;
    }
    let Some(key) = node.mailbox_key() else { return status_value().await };
    node.link_remove(&key).map_err(code_of)?;
    let store = store()?;
    let _ = publish(&node, &store).await;
    shared().kick.notify_one();
    status_value().await
}

// ---------------------------------------------------------------------------
// Groups and channels (lane L3 over lane L1)
// ---------------------------------------------------------------------------

fn group_gref_ok(gref: &str) -> bool {
    proto::valid_group_id(gref)
}

fn group_cmd<T>(result: Result<T, &'static str>) -> Result<T, String> {
    result.map_err(str::to_owned)
}

#[tauri::command]
pub async fn dm_group_create(window: tauri::Webview, kind: String, name: String) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    if node.is_linked() {
        return Err("link_not_primary".into());
    }
    let gref = group_cmd(node.groups.create(&kind, &name, &[], proto::now_ms()))?;
    Ok(json!({ "gref": gref }))
}

#[tauri::command]
pub async fn dm_channel_create(window: tauri::Webview, name: String) -> CmdResult {
    dm_group_create(window, "channel".into(), name).await
}

#[tauri::command]
pub async fn dm_group_list(window: tauri::Webview) -> Result<Vec<crate::dm_groups::GroupInfo>, String> {
    main_only(&window)?;
    group_cmd(the_node().await?.groups.list())
}

#[tauri::command]
pub async fn dm_group_members(window: tauri::Webview, gref: String) -> Result<Vec<crate::dm_groups::MemberView>, String> {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    group_cmd(the_node().await?.groups.members(&gref))
}

#[tauri::command]
pub async fn dm_group_thread(window: tauri::Webview, gref: String, before: Option<i64>, limit: Option<usize>) -> Result<Vec<crate::dm_groups::GroupMessage>, String> {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    group_cmd(the_node().await?.groups.thread(&gref, before, limit.unwrap_or(50)))
}

#[tauri::command]
pub async fn dm_group_mark_read(window: tauri::Webview, gref: String) -> Result<(), String> {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    group_cmd(the_node().await?.groups.mark_read(&gref))
}

#[tauri::command]
pub async fn dm_group_send(window: tauri::Webview, gref: String, text: String) -> CmdResult {
    main_only(&window)?;
    if !group_gref_ok(&gref) || !proto::valid_body(&text) {
        return Err("bad_body".into());
    }
    let node = the_node().await?;
    let id = group_cmd(node.groups.send_text(&gref, &text, proto::now_ms()))?;
    shared().kick.notify_one();
    Ok(json!({ "id": id }))
}

/// A channel post is a group message from an admin; the group engine refuses it for anybody else.
#[tauri::command]
pub async fn dm_channel_post(window: tauri::Webview, gref: String, text: String) -> CmdResult {
    dm_group_send(window, gref, text).await
}

/// Admin: invite an accepted contact. The invitation travels as a sealed `link` frame to that person's primary device.
#[tauri::command]
pub async fn dm_group_invite(window: tauri::Webview, gref: String, peer_key: String) -> CmdResult {
    main_only(&window)?;
    if !group_gref_ok(&gref) || !peer_key_ok(&peer_key) {
        return Err("bad_group".into());
    }
    let node = the_node().await?;
    if node.is_linked() {
        return Err("link_not_primary".into());
    }
    let pin = node.store.get_pin(&peer_key)?.ok_or_else(|| "unknown_peer".to_owned())?;
    if pin.state != "ok" {
        return Err("not_accepted".into());
    }
    let now = proto::now_ms();
    let ctl = group_cmd(node.groups.invite_begin(&gref, &peer_key, now))?;
    let frame = group_cmd(crate::dm_groups::seal_ctl(&node.key, &peer_key, &pin.card.enc_key, &ctl, now))?;
    group_cmd(node.groups.enqueue(&peer_key, "link", &frame, now))?;
    shared().kick.notify_one();
    Ok(json!({ "invited": true }))
}

#[tauri::command]
pub async fn dm_group_remove(window: tauri::Webview, gref: String, peer_key: String) -> CmdResult {
    main_only(&window)?;
    if !group_gref_ok(&gref) || !peer_key_ok(&peer_key) {
        return Err("bad_group".into());
    }
    let node = the_node().await?;
    group_cmd(node.groups.remove_person(&gref, &peer_key, proto::now_ms()))?;
    shared().kick.notify_one();
    Ok(json!({ "removed": true }))
}

#[tauri::command]
pub async fn dm_group_leave(window: tauri::Webview, gref: String) -> CmdResult {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    let node = the_node().await?;
    group_cmd(node.groups.leave(&gref, proto::now_ms()))?;
    shared().kick.notify_one();
    Ok(json!({ "left": true }))
}

/// Erases this device's copy of a group (nobody else is told).
#[tauri::command]
pub async fn dm_group_forget(window: tauri::Webview, gref: String) -> Result<(), String> {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    group_cmd(the_node().await?.groups.forget(&gref))
}

// ---------------------------------------------------------------------------
// Files, stickers and receipts (lane L4 over the L3 transport)
// ---------------------------------------------------------------------------

fn spawn_file_send(node: Arc<Node>, peer: String, outgoing: crate::dm_files::Outgoing) {
    let transfer = outgoing.transfer_id().to_string();
    tokio::spawn(async move {
        let result = match onion_of(&peer) {
            Some(onion) => match shared().tor.connect(&onion).await {
                Ok(stream) => node.send_file(stream, &peer, outgoing).await,
                Err(_) => Err("peer_unreachable"),
            },
            None => Err("bad_peer"),
        };
        TauriEvents.file(&peer, &transfer, if result.is_ok() { "sent" } else { "send_failed" });
    });
}

/// Sends a file to an accepted contact. Images lose their metadata first; the receiver sees only the file name given here.
#[tauri::command]
pub async fn dm_file_send(window: tauri::Webview, peer_key: String, path: String, display_name: Option<String>) -> CmdResult {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    let node = the_node().await?;
    let source = std::path::PathBuf::from(&path);
    let name = display_name.or_else(|| source.file_name().map(|n| n.to_string_lossy().into_owned())).ok_or_else(|| "bad_file".to_owned())?;
    // An image is re-written without its metadata (location, camera, time) in the staging area and sent from there.
    let lower = name.to_ascii_lowercase();
    let is_image = [".png", ".jpg", ".jpeg", ".webp"].iter().any(|ext| lower.ends_with(ext));
    let (open_path, cleaned) = if is_image {
        let bytes = std::fs::read(&source).map_err(|_| "file_read".to_owned())?;
        let clean = group_cmd(crate::dm_files::strip_image_metadata(&bytes))?;
        let dir = dm_dir().join("files-out");
        std::fs::create_dir_all(&dir).map_err(|_| "file_staging".to_owned())?;
        let temp = dir.join(format!("{}.tmp", proto::new_message_id()));
        std::fs::write(&temp, clean).map_err(|_| "file_staging".to_owned())?;
        (temp.clone(), Some(temp))
    } else {
        (source, None)
    };
    let outgoing = group_cmd(crate::dm_files::Outgoing::open(&open_path, &name, crate::dm_files::Scope::OneToOne, None));
    if let Some(temp) = cleaned {
        // The sender keeps the file open; the temporary copy can go (on Windows the handle keeps it readable until closed).
        let _ = std::fs::remove_file(temp);
    }
    let outgoing = outgoing?;
    let transfer = outgoing.transfer_id().to_string();
    spawn_file_send(node, peer_key, outgoing);
    Ok(json!({ "transfer": transfer }))
}

#[tauri::command]
pub async fn dm_sticker_send(window: tauri::Webview, peer_key: String, pack: String, sticker: String) -> CmdResult {
    main_only(&window)?;
    if !peer_key_ok(&peer_key) {
        return Err("bad_peer".into());
    }
    let node = the_node().await?;
    let outgoing = group_cmd(crate::dm_stickers::StickerStore::new(&dm_dir().join("stickers")).open_for_send(&pack, &sticker))?;
    let transfer = outgoing.transfer_id().to_string();
    spawn_file_send(node, peer_key, outgoing);
    Ok(json!({ "transfer": transfer }))
}

/// Received files that passed every check and wait for a place to be saved.
#[tauri::command]
pub async fn dm_file_received(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let list: Vec<Value> = node.multi.received_files().into_iter().map(|(transfer, peer, name, size, gref)| json!({ "transfer": transfer, "peerKey": peer, "name": name, "size": size, "gref": gref })).collect();
    Ok(json!({ "files": list }))
}

/// The person picked a place. Nothing is saved before this.
#[tauri::command]
pub async fn dm_file_save(window: tauri::Webview, transfer: String, dest: String, overwrite: Option<bool>) -> Result<(), String> {
    main_only(&window)?;
    if !proto::valid_message_id(&transfer) {
        return Err("bad_file".into());
    }
    group_cmd(the_node().await?.file_save(&transfer, std::path::Path::new(&dest), overwrite.unwrap_or(false)))
}

#[tauri::command]
pub async fn dm_file_discard(window: tauri::Webview, transfer: String) -> Result<(), String> {
    main_only(&window)?;
    if !proto::valid_message_id(&transfer) {
        return Err("bad_file".into());
    }
    the_node().await?.file_discard(&transfer);
    Ok(())
}

/// Read receipts and typing: one set of switches per device. 1:1 receipts are mutual and on by default; group receipts and
/// typing are off by default.
#[tauri::command]
pub async fn dm_receipts(window: tauri::Webview, set: Option<Value>) -> CmdResult {
    main_only(&window)?;
    let store = store()?;
    let current = store.meta_get("receipt_prefs").ok().flatten().map(|j| crate::dm_files::ReceiptPrefs::from_json(&j)).unwrap_or_default();
    let prefs = match set {
        Some(value) => {
            let next = crate::dm_files::ReceiptPrefs::from_json(&value.to_string());
            store.meta_set("receipt_prefs", &next.to_json())?;
            if let Some(node) = running_node().await {
                node.set_receipts(next.clone());
            }
            next
        }
        None => current,
    };
    Ok(serde_json::to_value(&prefs).unwrap_or(Value::Null))
}

#[cfg(test)]
mod dm_p2p_tests {
    use super::*;

    #[test]
    fn dm_visibility_and_id_shapes() {
        assert!(valid_visibility("mutuals") && valid_visibility("followers") && valid_visibility("everyone"));
        assert!(!valid_visibility("public") && !valid_visibility(""));
        assert!(profile_id_ok("abc_DEF-123"));
        assert!(!profile_id_ok("../x") && !profile_id_ok("") && !profile_id_ok(&"a".repeat(129)));
        assert!(peer_key_ok(&DmKey::from_seed(&[1; 32]).public_b64()));
        assert!(!peer_key_ok("nope"));
    }
}

// ---------------------------------------------------------------------------
// Native dialogs, sticker packs, group files and the member relay (lane L3b)
// ---------------------------------------------------------------------------

/// The file dialog of the DM screen. The dialog plugin is not exposed to the webview, so the window asks here. Returns the
/// chosen path, or null when the person cancelled.
#[tauri::command]
pub async fn dm_pick_file(window: tauri::Webview, app: tauri::AppHandle) -> CmdResult {
    use tauri_plugin_dialog::DialogExt;
    main_only(&window)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_file(move |chosen| {
        let _ = tx.send(chosen);
    });
    let Some(chosen) = rx.await.map_err(|_| "dm_dialog_failed".to_owned())? else { return Ok(Value::Null) };
    let path = chosen.as_path().ok_or("dm_dialog_failed")?;
    Ok(Value::String(path.to_string_lossy().into_owned()))
}

/// The save dialog for a received file. `name` is only the suggested name (it is a received name: it is checked again
/// when the file is saved). Returns the chosen path, or null.
#[tauri::command]
pub async fn dm_pick_save(window: tauri::Webview, app: tauri::AppHandle, name: String) -> CmdResult {
    use tauri_plugin_dialog::DialogExt;
    main_only(&window)?;
    group_cmd(crate::dm_files::check_file_name(&name))?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_file_name(&name).save_file(move |chosen| {
        let _ = tx.send(chosen);
    });
    let Some(chosen) = rx.await.map_err(|_| "dm_dialog_failed".to_owned())? else { return Ok(Value::Null) };
    let path = chosen.as_path().ok_or("dm_dialog_failed")?;
    Ok(Value::String(path.to_string_lossy().into_owned()))
}

fn sticker_store() -> crate::dm_stickers::StickerStore {
    crate::dm_stickers::StickerStore::new(&dm_dir().join("stickers"))
}

/// Our sticker packs, each as the signed pack JSON (id, name, author, licence, stickers with their images).
#[tauri::command]
pub async fn dm_sticker_packs(window: tauri::Webview) -> Result<Vec<Value>, String> {
    main_only(&window)?;
    let store = sticker_store();
    Ok(store
        .list_pack_ids()
        .into_iter()
        .filter_map(|id| store.load_pack(&id).ok())
        .filter_map(|pack| serde_json::to_value(pack).ok())
        .collect())
}

/// Imports a pack from its JSON text. The licence field ("own" or "licensed" with holder and scope) is required, and the
/// author's signature must verify. A pack of a LINE or Telegram set is not a thing this accepts.
#[tauri::command]
pub async fn dm_sticker_import(window: tauri::Webview, pack: String) -> CmdResult {
    main_only(&window)?;
    if pack.len() > 40 * 1024 * 1024 {
        return Err("pack_format".into());
    }
    let parsed: crate::dm_stickers::StickerPack = serde_json::from_str(&pack).map_err(|_| "license_required".to_owned())?;
    group_cmd(sticker_store().save_pack(&parsed))?;
    Ok(json!({ "id": parsed.id }))
}

#[tauri::command]
pub async fn dm_sticker_delete(window: tauri::Webview, pack: String) -> Result<(), String> {
    main_only(&window)?;
    group_cmd(sticker_store().delete_pack(&pack))
}

fn spawn_group_file_send(node: Arc<Node>, gref: String, outgoing: crate::dm_files::Outgoing) -> Result<String, String> {
    let transfer = outgoing.transfer_id().to_string();
    let id = transfer.clone();
    tokio::task::spawn_blocking(move || {
        let mut outgoing = outgoing;
        let result = node.groups.send_file(&gref, &mut outgoing, proto::now_ms());
        shared().kick.notify_one();
        TauriEvents.file(&gref, &id, if result.is_ok() { "sent" } else { "send_failed" });
    });
    Ok(transfer)
}

/// Sends a file to a group or channel (32 MiB at most; every device of every member gets one copy). Images lose their
/// metadata first, as in a 1:1 chat.
#[tauri::command]
pub async fn dm_group_file_send(window: tauri::Webview, gref: String, path: String, display_name: Option<String>) -> CmdResult {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    let node = the_node().await?;
    let source = std::path::PathBuf::from(&path);
    let name = display_name.or_else(|| source.file_name().map(|n| n.to_string_lossy().into_owned())).ok_or_else(|| "bad_file".to_owned())?;
    let lower = name.to_ascii_lowercase();
    let is_image = [".png", ".jpg", ".jpeg", ".webp"].iter().any(|ext| lower.ends_with(ext));
    let (open_path, cleaned) = if is_image {
        let bytes = std::fs::read(&source).map_err(|_| "file_read".to_owned())?;
        let clean = group_cmd(crate::dm_files::strip_image_metadata(&bytes))?;
        let dir = dm_dir().join("files-out");
        std::fs::create_dir_all(&dir).map_err(|_| "file_staging".to_owned())?;
        let temp = dir.join(format!("{}.tmp", proto::new_message_id()));
        std::fs::write(&temp, clean).map_err(|_| "file_staging".to_owned())?;
        (temp.clone(), Some(temp))
    } else {
        (source, None)
    };
    let outgoing = group_cmd(crate::dm_files::Outgoing::open(&open_path, &name, crate::dm_files::Scope::Group, None));
    if let Some(temp) = cleaned {
        let _ = std::fs::remove_file(temp);
    }
    let transfer = spawn_group_file_send(node, gref, outgoing?)?;
    Ok(json!({ "transfer": transfer }))
}

#[tauri::command]
pub async fn dm_group_sticker_send(window: tauri::Webview, gref: String, pack: String, sticker: String) -> CmdResult {
    main_only(&window)?;
    if !group_gref_ok(&gref) {
        return Err("bad_group".into());
    }
    let node = the_node().await?;
    let outgoing = group_cmd(sticker_store().open_for_send(&pack, &sticker))?;
    let transfer = spawn_group_file_send(node, gref, outgoing)?;
    Ok(json!({ "transfer": transfer }))
}

/// How much of this group's ciphertext this device may hold for other members, and for how long. Off (0) by default.
#[tauri::command]
pub async fn dm_relay_get(window: tauri::Webview) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let s = group_cmd(node.groups.relay_get())?;
    Ok(json!({ "quotaBytes": s.quota_bytes, "ttlMs": s.ttl_ms, "usedBytes": group_cmd(node.groups.db.relay_used())? }))
}

#[tauri::command]
pub async fn dm_relay_set(window: tauri::Webview, quota_bytes: i64, ttl_ms: i64) -> CmdResult {
    main_only(&window)?;
    let node = the_node().await?;
    let s = group_cmd(node.groups.relay_set(crate::dm_groups::RelaySettings { quota_bytes, ttl_ms }))?;
    Ok(json!({ "quotaBytes": s.quota_bytes, "ttlMs": s.ttl_ms }))
}
