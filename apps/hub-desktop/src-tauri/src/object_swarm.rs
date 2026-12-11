//! 公開投稿を端末どうしで受け渡す本物の通信（データチャネル `hub-object-v1`。docs/hub-world-network/DESIGN.md §9 の段階 4）。
//!
//! 音楽の受け渡し（media_swarm*.rs）と同じ決まりで、別の仕組み：
//! - 群れは作者ごと（`object_post::feed_swarm_id`＝作者の公開鍵の要約）。群れの Worker に見えるのはその要約と、毎回作り直す乱数の peer ID だけ。
//!   告知には、その作者の署名つき投稿を1件（群れの先頭）添える。Worker は署名と公開であることだけを見て、中身は保存しない。
//! - 受け渡しは作者の投稿の一式（投稿と、その作者の署名つき取り消し）。受け取った物は `object_post::Store::absorb` が
//!   署名・公開・フォロー・ブロック・取り消しを全部確かめ直し、通った物だけを保管する。通らない物は捨て、相手の接続を閉じる。
//! - 設定 `posts` は端末ごとの任意参加で既定オフ。オフの間は群れの Worker にも相手にも一切つながない（`tracker_connect_posts`）。
//!   中継のみ（TURN）は既定で、TURN が無ければ接続しない。アプリを閉じれば告知も接続も終わる。Web 版は何もしない（窓の橋が無い）。
//! - 配るのは自分の投稿とフォロー中の作者の投稿だけ。ブロックされた作者・Hub・CID、作者が取り消した投稿は告知も配布もせず、保管済みなら消す。
//! - 画像・動画・ファイルのバイトは運ばない。門つき・下書き・隠された・削除された投稿は、形の時点で通らない（object_post.rs）。

use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

use crate::media_cache::MediaCache;
use crate::media_swarm::session;
use crate::media_swarm_net::{check_ice, check_sdp, peer_id_ok, random_hex, swarm_ok, Emitter, HttpTracker, Limiter, Net, TauriEmitter};
use crate::object_post::{cid_of, feed_swarm_id, Absorbed, Blocklist, Post, Store};

type Check<T> = Result<T, &'static str>;

pub const LABEL: &str = "hub-object-v1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const SYNC_TIMEOUT: Duration = Duration::from_secs(25);
const LIFETIME: Duration = Duration::from_secs(5 * 60);
const MAX_SERVE_LINKS: usize = 3;
const MAX_PEERS_PER_SYNC: usize = 3;
const MAX_BUNDLE_DOCS: usize = 600;
const MAX_BUNDLE_BYTES: usize = 12 * 1024 * 1024;
const ANNOUNCE_BATCH: usize = 8;

/// 1つの作者の群れで受け渡す一式。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bundle {
    pub posts: Vec<Value>,
    pub tombs: Vec<Value>,
}

impl Bundle {
    fn bytes(&self) -> usize {
        self.posts.iter().chain(self.tombs.iter()).map(|d| d.to_string().len()).sum()
    }
}

// ---------------------------------------------------------------------------
// 窓との橋
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Fetch,
    Serve,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Connecting,
    Ready,
}

struct Link {
    role: Role,
    phase: Phase,
    peer: String,
    own_peer: String,
    origin: String,
    swarm: String,
    born: Instant,
    ready: Option<oneshot::Sender<Check<()>>>,
    pending: HashMap<u64, oneshot::Sender<Check<Bundle>>>,
}

struct Inner {
    links: HashMap<String, Link>,
    limiter: Limiter,
    posts: bool,
    relay_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub attached: bool,
    pub announced_feeds: usize,
    pub serving_links: usize,
    pub sent_bytes: u64,
    pub stored_posts: usize,
}

/// 窓へ出すイベントは `object-swarm:*`、窓から来る命令は `object_swarm_*`。
pub struct ObjBridge<E: Emitter, N: Net> {
    emitter: E,
    net: N,
    attached: AtomicBool,
    counter: AtomicU64,
    sent_bytes: AtomicU64,
    inner: Mutex<Inner>,
}

impl<E: Emitter, N: Net> ObjBridge<E, N> {
    pub fn new(emitter: E, net: N) -> Self {
        Self { emitter, net, attached: AtomicBool::new(false), counter: AtomicU64::new(0), sent_bytes: AtomicU64::new(0), inner: Mutex::new(Inner { links: HashMap::new(), limiter: Limiter::new(512), posts: false, relay_only: true }) }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn is_attached(&self) -> bool {
        self.attached.load(Ordering::SeqCst)
    }
    pub fn attach(&self) {
        self.attached.store(true, Ordering::SeqCst);
    }

    pub fn apply_policy(&self, posts: bool, relay_only: bool, kib_per_sec: u32) {
        {
            let mut inner = self.inner();
            inner.posts = posts;
            inner.relay_only = relay_only;
            inner.limiter.set_rate(kib_per_sec);
        }
        if !posts {
            self.shutdown_all();
        }
    }

    pub fn link_count(&self) -> usize {
        self.inner().links.len()
    }

    pub fn serving_links(&self) -> usize {
        self.inner().links.values().filter(|l| l.role == Role::Serve).count()
    }

    pub fn sent_bytes(&self) -> u64 {
        self.sent_bytes.load(Ordering::SeqCst)
    }

    fn finish(&self, id: &str, link: Link, notify_window: bool) {
        if let Some(ready) = link.ready {
            let _ = ready.send(Err("closed"));
        }
        for (_, waiting) in link.pending {
            let _ = waiting.send(Err("closed"));
        }
        if notify_window {
            self.emitter.emit("object-swarm:close", json!({ "conn": id }));
        }
    }

    pub fn close_link(&self, id: &str) {
        let link = self.inner().links.remove(id);
        if let Some(link) = link {
            self.finish(id, link, true);
        }
    }

    pub fn closed_by_window(&self, id: &str) {
        let link = self.inner().links.remove(id);
        if let Some(link) = link {
            self.finish(id, link, false);
        }
    }

    pub fn shutdown_all(&self) {
        let ids: Vec<String> = self.inner().links.keys().cloned().collect();
        for id in ids {
            self.close_link(&id);
        }
    }

    fn sweep(&self) {
        let now = Instant::now();
        let ids: Vec<String> = self.inner().links.iter().filter(|(_, l)| now.saturating_duration_since(l.born) >= LIFETIME).map(|(k, _)| k.clone()).collect();
        for id in ids {
            self.close_link(&id);
        }
    }

    /// 合わない物を送ってきた相手の接続を閉じる。
    pub fn drop_peer(&self, peer: &str, swarm: &str) {
        let ids: Vec<String> = self.inner().links.iter().filter(|(_, l)| l.peer == peer && l.swarm == swarm).map(|(k, _)| k.clone()).collect();
        for id in ids {
            self.close_link(&id);
        }
    }

    // ---- 受け取り側：相手から1つの群れの一式を取る ----

    pub async fn fetch_bundle(&self, origin: &str, peer: &str, swarm: &str) -> Check<Bundle> {
        if !self.is_attached() {
            return Err("transport_unwired");
        }
        let (posts, relay_only) = {
            let inner = self.inner();
            (inner.posts, inner.relay_only)
        };
        if !posts {
            return Err("p2p_disabled");
        }
        if !peer_id_ok(peer) || !swarm_ok(swarm) {
            return Err("peer_invalid");
        }
        self.sweep();
        let ice = match self.net.ice(origin).await {
            Ok(servers) => check_ice(&servers, relay_only)?,
            Err(_) if !relay_only => Vec::new(),
            Err(code) => return Err(code),
        };
        let id = random_hex(16);
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner();
            if inner.links.values().any(|l| l.role == Role::Fetch && l.peer == peer && l.swarm == swarm) {
                return Err("busy");
            }
            inner.links.insert(id.clone(), Link { role: Role::Fetch, phase: Phase::Connecting, peer: peer.to_owned(), own_peer: session().peer_id(swarm), origin: origin.to_owned(), swarm: swarm.to_owned(), born: Instant::now(), ready: Some(tx), pending: HashMap::new() });
        }
        if !self.emitter.emit("object-swarm:connect", json!({ "conn": id, "role": "offer", "swarm": swarm, "relayOnly": relay_only, "iceServers": ice })) {
            self.inner().links.remove(&id);
            return Err("transport_unwired");
        }
        match tokio::time::timeout(CONNECT_TIMEOUT, rx).await {
            Ok(Ok(Ok(()))) => {}
            _ => {
                self.close_link(&id);
                return Err("connect_failed");
            }
        }
        let rid = self.counter.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner();
            let link = inner.links.get_mut(&id).ok_or("closed")?;
            link.pending.insert(rid, tx);
        }
        if !self.emitter.emit("object-swarm:request", json!({ "conn": id, "rid": rid })) {
            self.close_link(&id);
            return Err("transport_unwired");
        }
        let result = match tokio::time::timeout(SYNC_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            _ => Err("timeout"),
        };
        self.close_link(&id);
        result
    }

    // ---- 窓から来るもの ----

    pub async fn signal_out(&self, conn: &str, kind: &str, sdp: &str) -> Check<()> {
        let (origin, swarm, from, to) = {
            let inner = self.inner();
            let link = inner.links.get(conn).ok_or("unknown_link")?;
            let expected = if link.role == Role::Fetch { "offer" } else { "answer" };
            if link.phase != Phase::Connecting || kind != expected {
                return Err("signal_unexpected");
            }
            (link.origin.clone(), link.swarm.clone(), link.own_peer.clone(), link.peer.clone())
        };
        let outcome = match check_sdp(sdp) {
            Ok(_) => self.net.signal(&origin, &swarm, &from, &to, kind, sdp).await,
            Err(code) => Err(code),
        };
        if outcome.is_err() {
            self.close_link(conn);
        }
        outcome
    }

    pub fn ready(&self, conn: &str) -> Check<()> {
        let mut inner = self.inner();
        let link = inner.links.get_mut(conn).ok_or("unknown_link")?;
        link.phase = Phase::Ready;
        if let Some(ready) = link.ready.take() {
            let _ = ready.send(Ok(()));
        }
        Ok(())
    }

    /// 窓が相手から受け取った一式。大きさと件数をここでも絞る。中身の検査は呼び出し側（`Store::absorb`）。
    pub fn bundle_in(&self, conn: &str, rid: u64, bundle: Bundle) -> Check<()> {
        if bundle.posts.len() > MAX_BUNDLE_DOCS || bundle.tombs.len() > MAX_BUNDLE_DOCS || bundle.bytes() > MAX_BUNDLE_BYTES {
            self.close_link(conn);
            return Err("bundle_size");
        }
        let waiting = {
            let mut inner = self.inner();
            inner.links.get_mut(conn).ok_or("unknown_link")?.pending.remove(&rid)
        };
        waiting.ok_or("unknown_request")?.send(Ok(bundle)).map_err(|_| "unknown_request")
    }

    pub fn fail(&self, conn: &str, rid: Option<u64>, reason: &str) {
        let waiting = rid.and_then(|rid| self.inner().links.get_mut(conn).and_then(|l| l.pending.remove(&rid)));
        match (rid, waiting) {
            (Some(_), Some(waiting)) => {
                let _ = waiting.send(Err(match reason {
                    "missing" => "missing",
                    "revoked" => "revoked",
                    "rate" => "rate",
                    "busy" => "busy",
                    _ => "peer_failed",
                }));
            }
            _ => self.close_link(conn),
        }
    }

    // ---- 配る側 ----

    pub async fn on_message(&self, announced: &(dyn Fn(&str) -> bool + Sync), origin: &str, message: Value) {
        if message.get("type").and_then(Value::as_str) != Some("signal") {
            return;
        }
        let field = |name: &str| message.get(name).and_then(Value::as_str);
        let (Some(swarm), Some(from), Some(kind), Some(sdp)) = (field("swarm"), field("from"), field("kind"), field("sdp")) else { return };
        if !swarm_ok(swarm) || !peer_id_ok(from) || check_sdp(sdp).is_err() {
            return;
        }
        match kind {
            "answer" => {
                let id = {
                    let inner = self.inner();
                    inner.links.iter().find(|(_, l)| l.role == Role::Fetch && l.phase == Phase::Connecting && l.peer == from && l.swarm == swarm && l.origin == origin).map(|(k, _)| k.clone())
                };
                if let Some(id) = id {
                    self.emitter.emit("object-swarm:signal", json!({ "conn": id, "kind": "answer", "sdp": sdp }));
                }
            }
            "offer" => self.on_offer(announced, origin, swarm, from, sdp).await,
            _ => {}
        }
    }

    async fn on_offer(&self, announced: &(dyn Fn(&str) -> bool + Sync), origin: &str, swarm: &str, from: &str, sdp: &str) {
        let (relay_only, accepting) = {
            let inner = self.inner();
            (inner.relay_only, inner.posts)
        };
        // 告知していない群れ・配布オフ・窓がつながっていないときは答えない。
        if !self.is_attached() || !accepting || !announced(swarm) {
            return;
        }
        // 中継の資格情報。取れなくても、利用者が直接接続を選んでいれば空で進む。中継のみのときは取れなければ答えない。
        let servers = match self.net.ice(origin).await {
            Ok(servers) => servers,
            Err(_) if !relay_only => Vec::new(),
            Err(_) => return,
        };
        let Ok(ice) = check_ice(&servers, relay_only) else { return };
        let id = random_hex(16);
        {
            let mut inner = self.inner();
            let serving = inner.links.values().filter(|l| l.role == Role::Serve).count();
            if serving >= MAX_SERVE_LINKS || inner.links.values().any(|l| l.role == Role::Serve && l.peer == from && l.swarm == swarm) {
                return;
            }
            inner.links.insert(id.clone(), Link { role: Role::Serve, phase: Phase::Connecting, peer: from.to_owned(), own_peer: session().peer_id(swarm), origin: origin.to_owned(), swarm: swarm.to_owned(), born: Instant::now(), ready: None, pending: HashMap::new() });
        }
        if !self.emitter.emit("object-swarm:connect", json!({ "conn": id, "role": "answer", "swarm": swarm, "relayOnly": relay_only, "iceServers": ice, "offer": sdp })) {
            self.inner().links.remove(&id);
        }
    }

    /// 窓の相手が一式を求めた。`provide`（群れ → 配ってよい一式）が答えないときは missing。上り速度を絞る。
    pub async fn serve(&self, conn: &str, provide: &(dyn Fn(&str) -> Option<Bundle> + Sync)) -> Check<Bundle> {
        let swarm = {
            let inner = self.inner();
            if !inner.posts {
                return Err("missing");
            }
            let link = inner.links.get(conn).ok_or("missing")?;
            if link.role != Role::Serve || link.phase != Phase::Ready {
                return Err("missing");
            }
            link.swarm.clone()
        };
        let bundle = provide(&swarm).ok_or("missing")?;
        let wait = self.inner().limiter.reserve(Instant::now(), bundle.bytes() as u64);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        self.sent_bytes.fetch_add(bundle.bytes() as u64, Ordering::SeqCst);
        Ok(bundle)
    }
}

// ---------------------------------------------------------------------------
// アプリに入れる本物（1つだけ）
// ---------------------------------------------------------------------------

struct Context {
    storage: String,
    hub: String,
    own: Option<String>,
    followed: BTreeSet<String>,
}

static CONTEXT: Mutex<Option<Context>> = Mutex::new(None);

fn context<T>(f: impl FnOnce(&Context) -> T) -> Option<T> {
    CONTEXT.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(f)
}

fn allowed_set(c: &Context) -> BTreeSet<String> {
    c.followed.iter().cloned().chain(c.own.iter().cloned()).collect()
}

fn storage() -> Option<String> {
    context(|c| c.storage.clone())
}

/// 設定を読む。読めなければ既定（オフ）。
fn settings_of(storage: &str) -> crate::media_cache::MediaP2pSettings {
    MediaCache::open(storage).map(|c| c.settings()).unwrap_or_default()
}

fn posts_gate(url: &str) -> Check<()> {
    let path = storage().ok_or("p2p_disabled")?;
    MediaCache::open(&path)?.tracker_connect_posts(url)
}

#[derive(Default)]
struct Seeder {
    announced: Mutex<HashMap<String, (String, String)>>, // 群れ → (作者, peer ID)
}

fn seeder() -> &'static Seeder {
    static SEEDER: OnceLock<Seeder> = OnceLock::new();
    SEEDER.get_or_init(Seeder::default)
}

pub fn tracker() -> &'static HttpTracker {
    static TRACKER: OnceLock<HttpTracker> = OnceLock::new();
    TRACKER.get_or_init(|| {
        let handler: crate::media_swarm_net::Handler = Arc::new(|origin, value| {
            Box::pin(async move {
                let announced = |swarm: &str| seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).contains_key(swarm);
                bridge().on_message(&announced, &origin, value).await
            })
        });
        HttpTracker::with_route(Arc::new(posts_gate), handler, Arc::new(crate::media_cache::GlobalSender), Arc::new(crate::media_swarm_net::app_route)).expect("object tracker client")
    })
}

pub struct ObjectNet;

impl Net for ObjectNet {
    async fn signal(&self, origin: &str, swarm: &str, from: &str, to: &str, kind: &str, sdp: &str) -> Check<()> {
        tracker().signal(origin, swarm, from, to, kind, sdp).await
    }
    async fn ice(&self, origin: &str) -> Check<Vec<Value>> {
        tracker().ice(origin).await
    }
}

/// 窓へのイベントは音楽の橋と同じ主窓。
pub struct ObjectEmitter;

impl Emitter for ObjectEmitter {
    fn emit(&self, event: &str, payload: Value) -> bool {
        TauriEmitter.emit(event, payload)
    }
}

pub fn bridge() -> &'static ObjBridge<ObjectEmitter, ObjectNet> {
    static BRIDGE: OnceLock<ObjBridge<ObjectEmitter, ObjectNet>> = OnceLock::new();
    BRIDGE.get_or_init(|| ObjBridge::new(ObjectEmitter, ObjectNet))
}

fn provide(swarm: &str) -> Option<Bundle> {
    let author = seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).get(swarm).map(|(a, _)| a.clone())?;
    let (storage, allowed) = context(|c| (c.storage.clone(), allowed_set(c)))?;
    let (posts, tombs) = Store::load(&storage).bundle_for(&author, &allowed)?;
    let mut posts: Vec<Value> = posts.into_iter().take(MAX_BUNDLE_DOCS).collect();
    crate::dev_p2p::tamper_served_posts(&mut posts);
    Some(Bundle { posts, tombs: tombs.into_iter().take(MAX_BUNDLE_DOCS).collect() })
}

pub async fn serve(conn: &str) -> Check<Bundle> {
    bridge().serve(conn, &provide).await
}

pub fn status() -> Status {
    let stored = context(|c| Store::load(&c.storage).live(&allowed_set(c)).len()).unwrap_or(0);
    Status { attached: bridge().is_attached(), announced_feeds: seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).len(), serving_links: bridge().serving_links(), sent_bytes: bridge().sent_bytes(), stored_posts: stored }
}

pub fn attach(storage_path: &str) {
    configure(storage_path);
    bridge().attach();
}

/// 置き場を覚え、設定を橋へ反映する。
pub fn configure(storage_path: &str) {
    {
        let mut guard = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_mut() {
            Some(c) => c.storage = storage_path.to_owned(),
            None => *guard = Some(Context { storage: storage_path.to_owned(), hub: String::new(), own: None, followed: BTreeSet::new() }),
        }
    }
    let s = settings_of(storage_path);
    bridge().apply_policy(s.posts, s.relay_only, s.upload_kib_per_sec);
}

/// 設定が変わったとき。オフにしたら接続と受信箱を閉じる（受信箱が閉じれば群れの Worker は告知を消す）。
pub async fn apply_settings(storage_path: &str) {
    configure(storage_path);
    if !settings_of(storage_path).posts {
        seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).clear();
        bridge().shutdown_all();
        tracker().close_all();
    }
}

/// アプリを閉じるとき。許されていれば告知を取り下げ、接続と受信箱を閉じる。
pub async fn shutdown() {
    let swarms: Vec<(String, String)> = seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|(s, (_, p))| (s.clone(), p.clone())).collect();
    if let Some(hub) = context(|c| c.hub.clone()).filter(|h| !h.is_empty()) {
        for (swarm, peer) in swarms {
            let _ = tracker().post_object(&hub, "withdraw", &json!({ "swarm": swarm, "peerId": peer, "mailboxId": tracker().mailbox_id() })).await;
        }
    }
    seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).clear();
    bridge().shutdown_all();
    tracker().close_all();
}

// ---------------------------------------------------------------------------
// 手順（告知・取り戻し・整理）
// ---------------------------------------------------------------------------

/// 文脈（自分の鍵、フォロー中の作者、Hub の origin）を更新する。フォロー中の作者は Hub に尋ねる（取れなければ前回の値のまま）。
pub async fn refresh_context(storage_path: &str, hub: &str, own: Option<String>) {
    let followed = match crate::dev_p2p::object_followed_authors() {
        Some(set) => Some(set),
        None => crate::media_declaration_net::followed_keys(hub, false).await.ok(),
    };
    let mut guard = CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
    let c = guard.get_or_insert_with(|| Context { storage: storage_path.to_owned(), hub: String::new(), own: None, followed: BTreeSet::new() });
    c.storage = storage_path.to_owned();
    c.hub = hub.to_owned();
    c.own = own.or(c.own.take());
    if let Some(followed) = followed {
        c.followed = followed;
    }
}

pub fn allowed_authors() -> BTreeSet<String> {
    context(allowed_set).unwrap_or_default()
}

/// Hub から、フォロー中の作者の署名つき公開投稿と取り消しを取り、ブロックリストを更新する。取れなければ前回の保管のまま。
async fn pull_from_hub(storage_path: &str, hub: &str) -> usize {
    let allowed = allowed_authors();
    let mut store = Store::load(storage_path);
    if let Ok(body) = crate::object_feed_net::fetch_blocklist(hub).await {
        store.blocklist = Blocklist::parse(&body);
    }
    let mut taken = 0;
    let authors: Vec<String> = allowed.iter().cloned().collect();
    for chunk in authors.chunks(100) {
        if let Ok(body) = crate::object_feed_net::fetch_posts(hub, chunk).await {
            let posts = body.get("posts").and_then(Value::as_array).cloned().unwrap_or_default();
            let tombs = body.get("tombstones").and_then(Value::as_array).cloned().unwrap_or_default();
            let out = store.absorb(&posts, &tombs, &allowed, None);
            taken += out.posts + out.tombstones;
        }
    }
    store.prune(&allowed);
    let _ = store.save(storage_path);
    taken
}

/// 配ってよい作者の群れを告知する。設定がオフなら何もしない（群れの Worker に触れない）。
pub async fn announce_feeds(storage_path: &str, hub: &str) -> Check<usize> {
    if !settings_of(storage_path).posts || hub.is_empty() {
        return Err("p2p_disabled");
    }
    let allowed = allowed_authors();
    let store = Store::load(storage_path);
    let live = store.live(&allowed);
    // いまは配れない群れ（作者の物が無くなった・ブロックされた）は取り下げる。
    // 投稿が無くても、署名つきの P2P マーケットの出品を持つ作者は群れに載せる（Media Tracker は hub.market.listing.p2p の先頭も同じ検査で受ける）。
    let listing_heads: Vec<(String, Value)> = store.listings.iter().filter_map(|d| { let a = d.get("author")?.as_str()?; allowed.contains(a).then(|| (a.to_owned(), d.clone())) }).collect();
    let current: BTreeSet<String> = live.iter().map(|p| feed_swarm_id(&p.author)).chain(listing_heads.iter().map(|(a, _)| feed_swarm_id(a))).collect();
    let gone: Vec<(String, String)> = {
        let mut announced = seeder().announced.lock().unwrap_or_else(|p| p.into_inner());
        let gone: Vec<String> = announced.keys().filter(|s| !current.contains(*s)).cloned().collect();
        gone.into_iter().filter_map(|s| announced.remove(&s).map(|(_, peer)| (s, peer))).collect()
    };
    tracker().ensure_mailbox(hub).await?;
    for (swarm, peer) in gone {
        let _ = tracker().post_object(hub, "withdraw", &json!({ "swarm": swarm, "peerId": peer, "mailboxId": tracker().mailbox_id() })).await;
    }
    // 先頭の投稿（群れの署名つきの印）を1作者につき1件。
    let mut heads: Vec<(String, &Value)> = Vec::new();
    for post in &live {
        if !heads.iter().any(|(a, _)| *a == post.author) {
            heads.push((post.author.clone(), &post.doc));
        }
    }
    for (author, doc) in &listing_heads {
        if !heads.iter().any(|(a, _)| a == author) {
            heads.push((author.clone(), doc));
        }
    }
    let mut accepted = 0;
    for chunk in heads.chunks(ANNOUNCE_BATCH) {
        let items: Vec<Value> = chunk.iter().map(|(author, head)| json!({ "swarm": feed_swarm_id(author), "peerId": session().peer_id(&feed_swarm_id(author)), "kind": "object", "head": head })).collect();
        let body = json!({ "mailboxId": tracker().mailbox_id(), "items": items });
        let reply = tracker().post_object(hub, "announce", &body).await?;
        let ok: BTreeSet<&str> = reply.get("accepted").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        for (author, _) in chunk {
            let swarm = feed_swarm_id(author);
            if ok.contains(swarm.as_str()) {
                seeder().announced.lock().unwrap_or_else(|p| p.into_inner()).insert(swarm.clone(), (author.clone(), session().peer_id(&swarm)));
                accepted += 1;
            }
        }
    }
    Ok(accepted)
}

/// 取り戻し：許された作者それぞれの群れから、仲間の端末に一式を求める。取り込んだ件数（投稿・取り消し）を返す。
/// 設定がオフなら、群れの Worker にも相手にも触れない。
pub async fn sync_from_peers(storage_path: &str, hub: &str) -> Check<usize> {
    if !settings_of(storage_path).posts || hub.is_empty() {
        return Err("p2p_disabled");
    }
    if !bridge().is_attached() {
        return Err("transport_unwired");
    }
    let allowed = allowed_authors();
    let own = context(|c| c.own.clone()).flatten();
    let mut taken = 0;
    for author in allowed.iter().filter(|a| Some(*a) != own.as_ref()) {
        let swarm = feed_swarm_id(author);
        let own_peer = session().peer_id(&swarm);
        let Ok(reply) = tracker().post_object(hub, "peers", &json!({ "swarm": swarm, "peerId": own_peer, "mailboxId": tracker().mailbox_id() })).await else { continue };
        let peers: Vec<String> = reply.get("peers").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).filter(|p| peer_id_ok(p) && *p != own_peer).take(MAX_PEERS_PER_SYNC).map(str::to_owned).collect()).unwrap_or_default();
        for peer in peers {
            let Ok(bundle) = bridge().fetch_bundle(hub, &peer, &swarm).await else { continue };
            let mut store = Store::load(storage_path);
            let before: BTreeSet<String> = store.posts.iter().map(cid_of).collect();
            let out: Absorbed = store.absorb(&bundle.posts, &bundle.tombs, &allowed, Some(author));
            // 合わない物を送ってきた相手は、今回は使わない。
            if out.refused.contains_key("bad_signature") || out.refused.contains_key("invalid") || out.refused.contains_key("blocked") {
                bridge().drop_peer(&peer, &swarm);
            }
            for doc in &store.posts {
                let cid = cid_of(doc);
                if !before.contains(&cid) {
                    store.via_peers.insert(cid);
                }
            }
            let _ = store.save(storage_path);
            taken += out.posts + out.tombstones;
            if out.posts + out.tombstones > 0 {
                break;
            }
        }
    }
    Ok(taken)
}

/// 定期の整理：文脈を更新し、Hub から取り戻して整理し、告知し直す。設定がオフなら何にも触れない。
pub async fn maintain(storage_path: &str, hub: &str, own: Option<String>) -> Value {
    if !settings_of(storage_path).posts {
        return json!({ "enabled": false });
    }
    refresh_context(storage_path, hub, own).await;
    let from_hub = pull_from_hub(storage_path, hub).await;
    let announced = if bridge().is_attached() { announce_feeds(storage_path, hub).await.ok() } else { None };
    json!({ "enabled": true, "fromHub": from_hub, "announced": announced })
}

// ---------------------------------------------------------------------------
// 試験
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
