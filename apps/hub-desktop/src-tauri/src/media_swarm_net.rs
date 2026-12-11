//! 端末どうしの音声の受け渡しの本物の通信（docs/hub-distributed-media/DESIGN.md §4.2・§5・§5.3、
//! docs/hub-p2p-redesign/DESIGN.md §14 の残り (1)-(3)）。
//!
//! - `HttpTracker`: 群れの Worker（`<origin>/swarm/api/v1/*`）への HTTP と受信箱の WebSocket。窓の CSP は外向きの
//!   fetch を許さないので、群れの Worker との通信は全部ここ（Rust）で行う。呼ぶ前に `gate`（`MediaCache::tracker_connect`）を通す。
//! - `Bridge`: 窓の WebRTC（`hub-media-v1`）との橋。窓へは Tauri のイベント、窓からは Tauri のコマンドで渡す。
//!   SDP は窓に渡す前と群れの Worker に出す前に、ここでも検査する（48,000 字以下・`m=application` だけ・
//!   sha-256 の指紋がちょうど1つ）。中継のみ（TURN）は既定で、TURN が無ければ接続しない（直接接続へ落とさない）。
//! - 受け取った断片は窓から生バイトで Rust へ戻り、`media_swarm::Swarm::play` が確認書の SHA-256 で照合して保存する。
//!   合わなければ捨て、その相手との接続を閉じる。配る側は `Seeder::serve` を呼び、上り速度と同時接続数を絞る。
//!
//! 何も永続しない。アプリを閉じれば告知も接続も終わる（`shutdown`）。

use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

use crate::anon_pass::{pass_for, PassCache, PASS_HEADER};
use crate::media_cache::{GlobalSender, MediaCache, MediaP2pSettings};
use crate::media_manifest::normalize_origin;
use crate::tor_net::{Dest, Method, Route, Sender, WireRequest};
use crate::media_swarm::{seeder, session, AnnounceItem, PeerStore, PeerTransport, Seeder, SwarmKey, Tracker};

type Check<T> = Result<T, &'static str>;

/// SDP の字数の上限（DESIGN §5.1 の 4）。
pub const MAX_SDP_CHARS: usize = 48_000;
/// 群れの Worker への本文の上限（DESIGN §4.2）。
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// 告知だけの本文の上限（DESIGN §4.2）。確認書 50 件（1 件は最大約 9.5 KiB）が収まる。ほかの経路は MAX_BODY_BYTES のまま。
pub const MAX_ANNOUNCE_BODY_BYTES: usize = 512 * 1024;
/// 1 回の告知に載せる最大件数（Worker の MAX_ANNOUNCE_ITEMS と同じ）。
pub const MAX_ANNOUNCE_ITEMS: usize = 50;
/// Worker が確認書の要約を覚えている上限は 6 時間。端末は少し短く見て、要約だけで告知してよい期間にする。
const DIGEST_FRESH: Duration = Duration::from_secs(5 * 3600);
/// 429 のあと Retry-After だけ待って再送する回数と、待ちの上限（秒）。窓は 60 秒。
const RATE_RETRIES: u32 = 3;
const RETRY_AFTER_MAX_SECS: u64 = 70;
const MAX_REPLY_BYTES: usize = 64 * 1024;
const MAX_ANNOUNCE_REPLY_BYTES: usize = 256 * 1024;
const MAX_INBOX_BYTES: usize = 96 * 1024;
/// 配る側の同時接続（全曲合計。DESIGN §5.3）。
pub const MAX_SERVE_LINKS: usize = 4;
/// 1曲あたりの同時接続（受け取り）。
pub const MAX_FETCH_LINKS_PER_SWARM: usize = 4;
pub const PIECE_BYTES_MAX: usize = 524_288;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub connect: Duration,
    pub piece: Duration,
    pub lifetime: Duration,
    pub idle: Duration,
    pub serve_links: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { connect: Duration::from_secs(30), piece: Duration::from_secs(25), lifetime: Duration::from_secs(15 * 60), idle: Duration::from_secs(60), serve_links: MAX_SERVE_LINKS }
    }
}

// ---------------------------------------------------------------------------
// 検査（窓にも群れの Worker にも出す前に Rust で見る）
// ---------------------------------------------------------------------------

/// SDP の検査。指紋（大文字）を返す。
pub fn check_sdp(sdp: &str) -> Check<String> {
    if sdp.chars().count() > MAX_SDP_CHARS {
        return Err("sdp_too_large");
    }
    let mut prints: BTreeSet<String> = BTreeSet::new();
    let mut sections = 0usize;
    for line in sdp.split('\n') {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("m=") {
            if !rest.starts_with("application ") {
                return Err("sdp_media_section");
            }
            sections += 1;
        }
        if let Some(rest) = line.strip_prefix("a=fingerprint:") {
            let (algorithm, value) = rest.split_once(' ').ok_or("sdp_fingerprint")?;
            if !algorithm.eq_ignore_ascii_case("sha-256") {
                return Err("sdp_fingerprint");
            }
            let value = value.trim().to_ascii_uppercase();
            let pairs: Vec<&str> = value.split(':').collect();
            if pairs.len() != 32 || !pairs.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())) {
                return Err("sdp_fingerprint");
            }
            prints.insert(value);
        }
    }
    if sections == 0 {
        return Err("sdp_media_section");
    }
    if prints.len() != 1 {
        return Err("sdp_fingerprint");
    }
    Ok(prints.into_iter().next().unwrap_or_default())
}

fn valid_ice_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else { return false };
    let (host_port, query) = rest.split_once('?').map_or((rest, ""), |(a, b)| (a, b));
    let (host, port) = host_port.rsplit_once(':').map_or((host_port, ""), |(a, b)| (a, b));
    matches!(scheme, "stun" | "stuns" | "turn" | "turns")
        && url.len() <= 256
        && !host.is_empty()
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && (port.is_empty() || (port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())))
        && (query.is_empty() || matches!(query, "transport=udp" | "transport=tcp"))
}

/// 群れの Worker が返した中継の資格情報を検査する。中継のみのときは TURN が1つも無ければ拒否（直接接続へ落とさない）。
pub fn check_ice(servers: &[Value], relay_only: bool) -> Check<Vec<Value>> {
    let mut out = Vec::new();
    let mut has_turn = false;
    for server in servers.iter().take(8) {
        let urls: Vec<&str> = match server.get("urls") {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
            _ => return Err("ice_invalid"),
        };
        if urls.is_empty() || !urls.iter().all(|u| valid_ice_url(u)) {
            return Err("ice_invalid");
        }
        let is_turn = urls.iter().any(|u| u.starts_with("turn"));
        let username = server.get("username").and_then(Value::as_str).unwrap_or("");
        let credential = server.get("credential").and_then(Value::as_str).unwrap_or("");
        if is_turn && (username.is_empty() || credential.is_empty() || username.len() > 512 || credential.len() > 512) {
            return Err("ice_invalid");
        }
        has_turn |= is_turn;
        let mut item = json!({ "urls": urls });
        if is_turn {
            item["username"] = json!(username);
            item["credential"] = json!(credential);
        }
        out.push(item);
    }
    if relay_only && !has_turn {
        return Err("relay_unavailable");
    }
    Ok(out)
}

pub(crate) fn swarm_ok(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn peer_id_ok(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ---------------------------------------------------------------------------
// 上り速度の制限
// ---------------------------------------------------------------------------

/// 送り終わる時刻を前へ送っていく単純な制限。1回目はすぐ出し、平均が設定の速さを超えないよう次を遅らせる。
#[derive(Debug)]
pub struct Limiter {
    bytes_per_sec: u64,
    free_at: Option<Instant>,
}

impl Limiter {
    pub fn new(kib_per_sec: u32) -> Self {
        Self { bytes_per_sec: u64::from(kib_per_sec.clamp(128, 8192)) * 1024, free_at: None }
    }
    pub fn set_rate(&mut self, kib_per_sec: u32) {
        self.bytes_per_sec = u64::from(kib_per_sec.clamp(128, 8192)) * 1024;
    }
    /// いま送ろうとする `bytes` のために、どれだけ待つか。
    pub fn reserve(&mut self, now: Instant, bytes: u64) -> Duration {
        let start = self.free_at.map_or(now, |free| free.max(now));
        self.free_at = Some(start + Duration::from_secs_f64(bytes as f64 / self.bytes_per_sec as f64));
        start.saturating_duration_since(now)
    }
}

// ---------------------------------------------------------------------------
// 窓との橋
// ---------------------------------------------------------------------------

/// 窓へイベントを出す口。偽なら窓に届いていない。
pub trait Emitter: Send + Sync + 'static {
    fn emit(&self, event: &str, payload: Value) -> bool;
}

/// 群れの Worker への信号と中継の資格情報の取得。
pub trait Net: Send + Sync + 'static {
    fn signal(&self, origin: &str, swarm: &str, from: &str, to: &str, kind: &str, sdp: &str) -> impl Future<Output = Check<()>> + Send;
    fn ice(&self, origin: &str) -> impl Future<Output = Check<Vec<Value>>> + Send;
}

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
    track_id: String,
    born: Instant,
    last: Instant,
    ready: Option<oneshot::Sender<Check<()>>>,
    pending: HashMap<u64, oneshot::Sender<Check<Vec<u8>>>>,
}

struct Inner {
    links: HashMap<String, Link>,
    limiter: Limiter,
    seed: bool,
    relay_only: bool,
    /// 匿名モード：窓の WebRTC・TURN・直接接続は使わない（段階1は Tor 経由の読み取りだけ）。
    anonymous: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub seeding_tracks: usize,
    pub serving_links: usize,
    pub sent_bytes: u64,
    pub attached: bool,
}

pub struct Bridge<E: Emitter, N: Net> {
    emitter: E,
    net: N,
    limits: Limits,
    attached: AtomicBool,
    counter: AtomicU64,
    sent_bytes: AtomicU64,
    inner: Mutex<Inner>,
}

pub(crate) fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

impl<E: Emitter, N: Net> Bridge<E, N> {
    pub fn new(emitter: E, net: N, limits: Limits) -> Self {
        Self {
            emitter,
            net,
            limits,
            attached: AtomicBool::new(false),
            counter: AtomicU64::new(0),
            sent_bytes: AtomicU64::new(0),
            inner: Mutex::new(Inner { links: HashMap::new(), limiter: Limiter::new(512), seed: false, relay_only: true, anonymous: false }),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 窓が橋につながったか。偽の間は群れの Worker にも触れない。
    pub fn is_attached(&self) -> bool {
        self.attached.load(Ordering::SeqCst)
    }
    pub fn attach(&self) {
        self.attached.store(true, Ordering::SeqCst);
    }
    pub fn detach(&self) {
        self.attached.store(false, Ordering::SeqCst);
        self.shutdown_all();
    }

    pub fn apply_policy(&self, settings: &MediaP2pSettings) {
        let (stop_serving, anonymous) = {
            let mut inner = self.inner();
            inner.seed = settings.seed;
            inner.relay_only = settings.relay_only;
            inner.anonymous = settings.route() == Route::Tor;
            inner.limiter.set_rate(settings.upload_kib_per_sec);
            (!settings.seed, inner.anonymous)
        };
        if anonymous {
            self.close_where(|_| true);
        } else if stop_serving {
            self.close_where(|l| l.role == Role::Serve);
        }
    }

    pub(crate) fn anonymous(&self) -> bool {
        self.inner().anonymous
    }

    pub fn status(&self) -> Status {
        let serving = self.inner().links.values().filter(|l| l.role == Role::Serve).count();
        Status { seeding_tracks: seeder().count(), serving_links: serving, sent_bytes: self.sent_bytes.load(Ordering::SeqCst), attached: self.is_attached() }
    }

    pub fn link_count(&self) -> usize {
        self.inner().links.len()
    }

    // ---- 接続の掃除と終了 ----

    fn take(&self, id: &str) -> Option<Link> {
        self.inner().links.remove(id)
    }

    fn finish(&self, id: &str, link: Link, notify_window: bool) {
        if let Some(ready) = link.ready {
            let _ = ready.send(Err("closed"));
        }
        for (_, waiting) in link.pending {
            let _ = waiting.send(Err("closed"));
        }
        if notify_window {
            self.emitter.emit("media-swarm:close", json!({ "conn": id }));
        }
    }

    pub fn close_link(&self, id: &str) {
        if let Some(link) = self.take(id) {
            self.finish(id, link, true);
        }
    }

    fn close_where(&self, test: impl Fn(&Link) -> bool) {
        let ids: Vec<String> = self.inner().links.iter().filter(|(_, l)| test(l)).map(|(k, _)| k.clone()).collect();
        for id in ids {
            self.close_link(&id);
        }
    }

    /// 寿命（15 分）と無通信（60 秒）を過ぎた接続を閉じる。
    pub fn sweep(&self, now: Instant) {
        let (lifetime, idle) = (self.limits.lifetime, self.limits.idle);
        self.close_where(|l| now.saturating_duration_since(l.born) >= lifetime || (l.pending.is_empty() && now.saturating_duration_since(l.last) >= idle));
    }

    /// アプリを閉じるとき、配布をやめるとき、両方オフにしたとき。
    pub fn shutdown_all(&self) {
        self.close_where(|_| true);
    }

    /// 合わない断片を送ってきた相手の接続を閉じる。
    pub fn drop_peer(&self, peer: &str, swarm: &str) {
        self.close_where(|l| l.peer == peer && l.swarm == swarm);
    }

    /// 中継の資格情報。取れなくても、利用者が直接接続を選んでいれば空で進む（直接接続は TURN に頼らない）。
    /// 中継のみのときは取れなければ終わる（直接接続へ落とさない）。
    async fn ice_servers(&self, origin: &str, relay_only: bool) -> Check<Vec<Value>> {
        // 匿名モードは ICE も TURN も呼ばない（普通の経路へ落とさない）。
        if self.anonymous() {
            return Err("anonymous_mode");
        }
        match self.net.ice(origin).await {
            Ok(servers) => Ok(servers),
            Err(_) if !relay_only => Ok(Vec::new()),
            Err(code) => Err(code),
        }
    }

    // ---- 受け取り側 ----

    async fn fetch_link(&self, peer: &str, key: &SwarmKey<'_>, relay_only: bool) -> Check<String> {
        {
            let inner = self.inner();
            if let Some((id, link)) = inner.links.iter().find(|(_, l)| l.role == Role::Fetch && l.peer == peer && l.swarm == key.swarm) {
                return if link.phase == Phase::Ready { Ok(id.clone()) } else { Err("busy") };
            }
            if inner.links.values().filter(|l| l.role == Role::Fetch && l.swarm == key.swarm).count() >= MAX_FETCH_LINKS_PER_SWARM {
                return Err("busy");
            }
        }
        // 中継の資格情報（失敗・TURN なしの中継のみは、直接接続へ落とさず終わる）
        let ice = check_ice(&self.ice_servers(key.origin, relay_only).await?, relay_only)?;
        let id = random_hex(16);
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner();
            let open = inner.links.values().filter(|l| l.role == Role::Fetch && l.swarm == key.swarm).count();
            if open >= MAX_FETCH_LINKS_PER_SWARM || inner.links.values().any(|l| l.role == Role::Fetch && l.peer == peer && l.swarm == key.swarm) {
                return Err("busy");
            }
            let now = Instant::now();
            inner.links.insert(
                id.clone(),
                Link { role: Role::Fetch, phase: Phase::Connecting, peer: peer.to_owned(), own_peer: session().peer_id(key.swarm), origin: key.origin.to_owned(), swarm: key.swarm.to_owned(), track_id: key.track_id.to_owned(), born: now, last: now, ready: Some(tx), pending: HashMap::new() },
            );
        }
        let delivered = self.emitter.emit(
            "media-swarm:connect",
            json!({ "conn": id, "role": "offer", "swarm": key.swarm, "revision": key.revision, "digest": key.digest, "relayOnly": relay_only, "iceServers": ice }),
        );
        if !delivered {
            self.take(&id);
            return Err("transport_unwired");
        }
        match tokio::time::timeout(self.limits.connect, rx).await {
            Ok(Ok(Ok(()))) => Ok(id),
            _ => {
                self.close_link(&id);
                Err("connect_failed")
            }
        }
    }

    pub async fn fetch(&self, peer: &str, key: &SwarmKey<'_>, index: usize, relay_only: bool) -> Check<Vec<u8>> {
        if self.anonymous() {
            return Err("anonymous_mode");
        }
        if !self.is_attached() {
            return Err("transport_unwired");
        }
        if !peer_id_ok(peer) {
            return Err("peer_invalid");
        }
        self.sweep(Instant::now());
        let conn = self.fetch_link(peer, key, relay_only).await?;
        let rid = self.counter.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner();
            let link = inner.links.get_mut(&conn).ok_or("closed")?;
            if link.phase != Phase::Ready {
                return Err("busy");
            }
            link.last = Instant::now();
            link.pending.insert(rid, tx);
        }
        if !self.emitter.emit("media-swarm:request", json!({ "conn": conn, "rid": rid, "index": index })) {
            self.close_link(&conn);
            return Err("transport_unwired");
        }
        match tokio::time::timeout(self.limits.piece, rx).await {
            Ok(Ok(result)) => result,
            _ => {
                if let Some(link) = self.inner().links.get_mut(&conn) {
                    link.pending.remove(&rid);
                }
                self.emitter.emit("media-swarm:cancel", json!({ "conn": conn, "rid": rid }));
                Err("timeout")
            }
        }
    }

    // ---- 窓から来るもの ----

    /// 窓が作った offer / answer を群れの Worker へ出す。出す前に検査する。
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
        link.last = Instant::now();
        if let Some(ready) = link.ready.take() {
            let _ = ready.send(Ok(()));
        }
        Ok(())
    }

    /// 窓が相手から受け取った断片（1つ分）。照合は呼び出し側（`Swarm::play`）。
    pub fn piece_in(&self, conn: &str, rid: u64, bytes: Vec<u8>) -> Check<()> {
        if bytes.is_empty() || bytes.len() > PIECE_BYTES_MAX {
            self.close_link(conn);
            return Err("piece_size");
        }
        let waiting = {
            let mut inner = self.inner();
            let link = inner.links.get_mut(conn).ok_or("unknown_link")?;
            link.last = Instant::now();
            link.pending.remove(&rid)
        };
        waiting.ok_or("unknown_request")?.send(Ok(bytes)).map_err(|_| "unknown_request")
    }

    /// 窓が失敗を知らせる。`rid` があればその要求だけ、無ければ接続ごと。
    pub fn fail(&self, conn: &str, rid: Option<u64>, reason: &str) {
        let waiting = rid.and_then(|rid| self.inner().links.get_mut(conn).and_then(|l| l.pending.remove(&rid)));
        match (rid, waiting) {
            (Some(_), Some(waiting)) => {
                let _ = waiting.send(Err(match reason {
                    "busy" => "busy",
                    "missing" => "missing",
                    "revoked" => "revoked",
                    "rate" => "rate",
                    "timeout" => "timeout",
                    _ => "peer_failed",
                }));
            }
            _ => self.close_link(conn),
        }
    }

    /// 窓側で接続が終わった。
    pub fn closed_by_window(&self, conn: &str) {
        if let Some(link) = self.take(conn) {
            self.finish(conn, link, false);
        }
    }

    // ---- 配る側 ----

    /// 群れの Worker の受信箱から来た1通。`signal` だけを扱う。
    pub async fn on_message(&self, seeder: &Seeder, origin: &str, message: Value) {
        if message.get("type").and_then(Value::as_str) != Some("signal") {
            return; // tombstone の押し込みは使わない（失効一覧のポーリングが担う。DESIGN §3.4）
        }
        let field = |name: &str| message.get(name).and_then(Value::as_str);
        // 群れの Worker が転送する形: {v:1, type:"signal", swarm, kind, from, sdp?}（宛先は受信箱そのもの）。
        let (Some(swarm), Some(from), Some(kind), Some(sdp)) = (field("swarm"), field("from"), field("kind"), field("sdp")) else { return };
        if !swarm_ok(swarm) || !peer_id_ok(from) {
            return;
        }
        match kind {
            "answer" => self.on_answer(origin, swarm, from, sdp),
            "offer" => self.on_offer(seeder, origin, swarm, from, sdp).await,
            _ => {}
        }
    }

    fn on_answer(&self, origin: &str, swarm: &str, from: &str, sdp: &str) {
        let Ok(_) = check_sdp(sdp) else { return };
        let id = {
            let inner = self.inner();
            inner.links.iter().find(|(_, l)| l.role == Role::Fetch && l.phase == Phase::Connecting && l.peer == from && l.swarm == swarm && l.origin == origin).map(|(k, _)| k.clone())
        };
        if let Some(id) = id {
            self.emitter.emit("media-swarm:signal", json!({ "conn": id, "kind": "answer", "sdp": sdp }));
        }
    }

    async fn on_offer(&self, seeder: &Seeder, origin: &str, swarm: &str, from: &str, sdp: &str) {
        if !self.is_attached() || self.anonymous() || check_sdp(sdp).is_err() {
            return;
        }
        let (relay_only, accepting) = {
            let inner = self.inner();
            (inner.relay_only, inner.seed)
        };
        // 告知していない曲・別の origin・宛先違い・配布オフには答えない。
        let Some(item) = seeder.find_swarm(swarm) else { return };
        if !accepting || item.origin != origin {
            return;
        }
        let Ok(ice) = self.ice_servers(origin, relay_only).await.and_then(|servers| check_ice(&servers, relay_only)) else { return };
        let id = random_hex(16);
        {
            let mut inner = self.inner();
            let serving = inner.links.values().filter(|l| l.role == Role::Serve).count();
            if serving >= self.limits.serve_links || inner.links.values().any(|l| l.role == Role::Serve && l.peer == from && l.swarm == swarm) {
                return; // 同時接続の上限。答えない（相手は待ち時間で諦める）
            }
            let now = Instant::now();
            inner.links.insert(
                id.clone(),
                Link { role: Role::Serve, phase: Phase::Connecting, peer: from.to_owned(), own_peer: item.peer_id.clone(), origin: origin.to_owned(), swarm: swarm.to_owned(), track_id: item.track_id.clone(), born: now, last: now, ready: None, pending: HashMap::new() },
            );
        }
        let delivered = self.emitter.emit(
            "media-swarm:connect",
            json!({ "conn": id, "role": "answer", "swarm": swarm, "revision": item.revision, "digest": item.digest, "relayOnly": relay_only, "iceServers": ice, "offer": sdp }),
        );
        if !delivered {
            self.take(&id);
        }
    }

    /// 窓が相手の要求に答えるために呼ぶ。告知していない・失効・無い断片には答えない。上り速度を絞る。
    pub async fn serve(&self, cache: &MediaCache, store: &PeerStore, seeder: &Seeder, conn: &str, index: usize) -> Check<Vec<u8>> {
        let swarm = {
            let mut inner = self.inner();
            if !inner.seed {
                return Err("missing");
            }
            let link = inner.links.get_mut(conn).ok_or("missing")?;
            if link.role != Role::Serve || link.phase != Phase::Ready {
                return Err("missing");
            }
            link.last = Instant::now();
            link.swarm.clone()
        };
        let bytes = crate::dev_p2p::tamper_served_piece(index, seeder.serve(cache, store, &swarm, index)?);
        let wait = self.inner().limiter.reserve(Instant::now(), bytes.len() as u64);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        self.sent_bytes.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// 群れの Worker への HTTP と受信箱
// ---------------------------------------------------------------------------

pub type Gate = Arc<dyn Fn(&str) -> Check<()> + Send + Sync>;
pub type Handler = Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// 要求ごとの経路（匿名モードなら Tor）。呼ぶたびに今の設定を読むので、途中でオンになっても普通の経路には出ない。
pub type RouteOf = Arc<dyn Fn() -> Route + Send + Sync>;

pub struct HttpTracker {
    sender: Arc<dyn Sender>,
    route: RouteOf,
    passes: PassCache,
    mailbox_id: String,
    gate: Gate,
    handler: Handler,
    boxes: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// 群れの id → Worker が確認書を丸ごと検証して受け入れた時刻。メモリだけ。新しい間は要約だけで告知する。
    verified: Mutex<HashMap<String, Instant>>,
}

/// Retry-After（秒）。無い・読めないときは窓 1 回分。1 から上限の間に収める。
pub fn retry_after_secs(header: Option<&str>) -> u64 {
    header.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60).clamp(1, RETRY_AFTER_MAX_SECS)
}

impl HttpTracker {
    pub fn new(gate: Gate, handler: Handler) -> Check<Self> {
        Self::with_route(gate, handler, Arc::new(GlobalSender), Arc::new(|| Route::Clear))
    }

    /// 送り口と経路を指定する版。アプリの本物は設定の経路（`app_route`）で、試験は偽の送り口を渡す。
    pub fn with_route(gate: Gate, handler: Handler, sender: Arc<dyn Sender>, route: RouteOf) -> Check<Self> {
        // 受信箱 ID は起動ごとの 32 バイトの乱数。群れの Worker の外へは出ない。
        Ok(Self { sender, route, passes: PassCache::default(), mailbox_id: random_hex(32), gate, handler, boxes: Mutex::new(HashMap::new()), verified: Mutex::new(HashMap::new()) })
    }

    fn anonymous(&self) -> bool {
        (self.route)() == Route::Tor
    }

    fn base(origin: &str) -> Check<String> {
        Ok(format!("{}/swarm/api/v1", normalize_origin(origin).map_err(|_| "origin_invalid")?))
    }

    async fn post(&self, origin: &str, path: &str, body: Value) -> Check<Value> {
        self.post_raw(origin, path, body, MAX_BODY_BYTES, MAX_REPLY_BYTES).await.map_err(|(code, _)| code)
    }

    /// 429 のときは Retry-After の秒数も返す。関門は毎回通す（待っている間に設定がオフになれば出ない）。
    async fn post_raw(&self, origin: &str, path: &str, body: Value, max_body: usize, max_reply: usize) -> Result<Value, (&'static str, Option<u64>)> {
        let base = Self::base(origin).map_err(|c| (c, None))?;
        let url = format!("{base}/{path}");
        (self.gate)(&url).map_err(|c| (c, None))?;
        let bytes = serde_json::to_vec(&body).map_err(|_| ("tracker_body", None))?;
        if bytes.len() > max_body {
            return Err(("tracker_body_too_large", None));
        }
        let route = (self.route)();
        let mut renewed = false;
        let response = loop {
            let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
            if route == Route::Tor {
                // Tor の出口は IP で数えられないので、proof-of-work の pass で数えてもらう。取れなければ止まる。
                let pass = pass_for(self.sender.as_ref(), &self.passes, &base).await.map_err(|_| ("anon_unavailable", None))?;
                headers.push((PASS_HEADER.to_owned(), pass));
            }
            let request = WireRequest { method: Method::Post, url: url.clone(), headers, body: bytes.clone(), timeout: Duration::from_secs(15), max_reply, dest: Dest::Tracker };
            let reply = self.sender.send(route, request).await.map_err(|code| match code {
                "reply_too_large" => ("tracker_reply_too_large", None),
                _ if route == Route::Tor => ("anon_unavailable", None),
                _ => ("tracker_network", None),
            })?;
            if route == Route::Tor && reply.status == 401 && !renewed {
                // pass が切れた・認められなかった。1 回だけ取り直す。
                renewed = true;
                self.passes.forget(&base);
                continue;
            }
            break reply;
        };
        let status = response.status;
        if status == 429 {
            let wait = retry_after_secs(response.header("retry-after"));
            return Err(("tracker_rate", Some(wait)));
        }
        if !(200..300).contains(&status) {
            return Err(("tracker_status", None));
        }
        Self::parse_reply(&response.body).map_err(|c| (c, None))
    }

    fn parse_reply(reply: &[u8]) -> Check<Value> {
        if reply.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(reply).map_err(|_| "tracker_reply")
    }

    /// 429 は Retry-After だけ待って再送する（最大 RATE_RETRIES 回）。次の定期整理を待たない。
    async fn post_retrying(&self, origin: &str, path: &str, body: &Value, max_body: usize, max_reply: usize) -> Check<Value> {
        let mut attempt = 0;
        loop {
            match self.post_raw(origin, path, body.clone(), max_body, max_reply).await {
                Err(("tracker_rate", Some(wait))) if attempt < RATE_RETRIES => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                other => return other.map_err(|(code, _)| code),
            }
        }
    }

    /// 告知 1 件分の JSON。群れの Worker が最近この確認書を検証済みなら要約だけ、そうでなければ確認書そのもの。
    fn announce_item(&self, item: &AnnounceItem<'_>, force_full: bool) -> (Value, bool) {
        let fresh = !force_full && self.verified.lock().unwrap_or_else(|p| p.into_inner()).get(item.key.swarm).is_some_and(|at| at.elapsed() < DIGEST_FRESH);
        if fresh {
            (json!({ "swarm": item.key.swarm, "peerId": item.peer, "digest": item.key.digest }), true)
        } else {
            (json!({ "swarm": item.key.swarm, "peerId": item.peer, "attestation": item.manifest }), false)
        }
    }

    /// 1 つの origin の分を束ねて送る。件数 50・本文 512 KiB ごとに区切り、要約を拒まれた分だけ確認書で送り直す。
    async fn announce_origin(&self, origin: &str, items: &[AnnounceItem<'_>], idxs: Vec<usize>, out: &mut [Check<()>]) {
        let mut forced: HashSet<usize> = HashSet::new();
        let mut queue: VecDeque<usize> = idxs.into();
        while !queue.is_empty() {
            let mut batch: Vec<(usize, Value, bool)> = Vec::new();
            let mut bytes = 256usize;
            while let Some(&i) = queue.front() {
                let (value, digest) = self.announce_item(&items[i], forced.contains(&i));
                let size = value.to_string().len() + 1;
                if !batch.is_empty() && (batch.len() >= MAX_ANNOUNCE_ITEMS || bytes + size > MAX_ANNOUNCE_BODY_BYTES) {
                    break;
                }
                bytes += size;
                batch.push((i, value, digest));
                queue.pop_front();
            }
            let body = json!({ "mailboxId": self.mailbox_id, "items": batch.iter().map(|(_, v, _)| v.clone()).collect::<Vec<_>>() });
            match self.post_retrying(origin, "announce", &body, MAX_ANNOUNCE_BODY_BYTES, MAX_ANNOUNCE_REPLY_BYTES).await {
                Err(code) => {
                    for (i, _, _) in &batch {
                        out[*i] = Err(code);
                    }
                }
                Ok(reply) => {
                    let accepted: HashSet<&str> = reply.get("accepted").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                    let unknown: HashSet<&str> = reply
                        .get("rejected")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter(|r| r.get("reason").and_then(Value::as_str) == Some("digest_unknown")).filter_map(|r| r.get("swarm").and_then(Value::as_str)).collect())
                        .unwrap_or_default();
                    for (i, _, digest) in batch {
                        let swarm = items[i].key.swarm;
                        if accepted.contains(swarm) {
                            out[i] = Ok(());
                            if !digest {
                                self.verified.lock().unwrap_or_else(|p| p.into_inner()).insert(swarm.to_owned(), Instant::now());
                            }
                        } else if digest && unknown.contains(swarm) && forced.insert(i) {
                            self.verified.lock().unwrap_or_else(|p| p.into_inner()).remove(swarm);
                            queue.push_back(i);
                        } else {
                            out[i] = Err("announce_rejected");
                        }
                    }
                }
            }
        }
    }

    /// 投稿の群れ（object_swarm.rs）用：関門を通して本文をそのまま送る。429 は Retry-After の後に再送する。
    pub async fn post_object(&self, origin: &str, path: &str, body: &Value) -> Check<Value> {
        // 段階1の匿名モードは受け取りだけ。告知は出さない（応えられない端末を群れに載せない）。
        if path == "announce" && self.anonymous() {
            return Err("anonymous_receive_only");
        }
        self.post_retrying(origin, path, body, MAX_ANNOUNCE_BODY_BYTES, MAX_ANNOUNCE_REPLY_BYTES).await
    }

    pub fn mailbox_id(&self) -> &str {
        &self.mailbox_id
    }

    /// 受信箱（WebSocket）を開いておく。開いていれば何もしない。
    pub async fn ensure_mailbox(&self, origin: &str) -> Check<()> {
        let origin = normalize_origin(origin).map_err(|_| "origin_invalid")?;
        let url = format!("{}/mailbox", Self::base(&origin)?).replacen("http", "ws", 1);
        (self.gate)(&url)?;
        if self.boxes.lock().unwrap_or_else(|p| p.into_inner()).get(&origin).is_some_and(|h| !h.is_finished()) {
            return Ok(());
        }
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        // 受信箱 ID は登録の本文ではなく、WebSocket のサブプロトコル `hub-mailbox.v1.<64桁の16進>` で渡す。
        let route = (self.route)();
        let mut headers: Vec<(&'static str, String)> = vec![("Sec-WebSocket-Protocol", format!("hub-mailbox.v1.{}", self.mailbox_id))];
        if route == Route::Tor {
            let pass = pass_for(self.sender.as_ref(), &self.passes, &Self::base(&origin)?).await.map_err(|_| "mailbox_unavailable")?;
            headers.push((PASS_HEADER, pass));
        }
        // 匿名モードでは Tor の回線の上だけ。つながらなければ止まり、普通の WebSocket には落とさない。
        let mut stream = crate::tor_net::ws_connect(route, &url, &headers, Dest::Tracker).await.map_err(|_| "mailbox_unavailable")?;
        let handler = self.handler.clone();
        let from = origin.clone();
        let task = tokio::spawn(async move {
            while let Some(frame) = stream.next().await {
                match frame {
                    Ok(Message::Text(text)) if text.len() <= MAX_INBOX_BYTES => {
                        if let Ok(value) = serde_json::from_str::<Value>(text.as_str()) {
                            handler(from.clone(), value).await;
                        }
                    }
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
        });
        if let Some(old) = self.boxes.lock().unwrap_or_else(|p| p.into_inner()).insert(origin, task) {
            old.abort();
        }
        Ok(())
    }

    /// 受信箱を全部閉じる（アプリを閉じるとき・両方オフにしたとき）。
    pub fn close_all(&self) {
        for (_, task) in self.boxes.lock().unwrap_or_else(|p| p.into_inner()).drain() {
            task.abort();
        }
    }

    pub fn mailbox_open(&self, origin: &str) -> bool {
        normalize_origin(origin).ok().is_some_and(|o| self.boxes.lock().unwrap_or_else(|p| p.into_inner()).get(&o).is_some_and(|h| !h.is_finished()))
    }
}

impl Tracker for HttpTracker {
    async fn peers(&self, key: &SwarmKey<'_>, own_peer: &str) -> Check<Vec<String>> {
        self.ensure_mailbox(key.origin).await?;
        let reply = self.post(key.origin, "peers", json!({ "swarm": key.swarm, "peerId": own_peer, "mailboxId": self.mailbox_id })).await?;
        let mut out: Vec<String> = Vec::new();
        for item in reply.get("peers").and_then(Value::as_array).ok_or("tracker_reply")? {
            if let Some(id) = item.as_str() {
                if peer_id_ok(id) && id != own_peer && !out.iter().any(|o| o == id) && out.len() < 8 {
                    out.push(id.to_owned());
                }
            }
        }
        Ok(out)
    }

    async fn announce(&self, key: &SwarmKey<'_>, own_peer: &str, manifest: &Value) -> Check<()> {
        let item = AnnounceItem { key: *key, peer: own_peer.to_owned(), manifest };
        self.announce_many(std::slice::from_ref(&item)).await.pop().unwrap_or(Err("announce_rejected"))
    }

    /// 全曲を件数 50・本文 512 KiB まで束ねて送る。Worker は 1 件ごとに Music の鍵集合と失効表で確かめる。
    async fn announce_many<'a>(&'a self, items: &'a [AnnounceItem<'a>]) -> Vec<Check<()>> {
        if self.anonymous() {
            return items.iter().map(|_| Err("anonymous_receive_only")).collect();
        }
        let mut out: Vec<Check<()>> = items.iter().map(|_| Err("announce_rejected")).collect();
        let mut origins: Vec<&str> = Vec::new();
        for item in items {
            if !origins.contains(&item.key.origin) {
                origins.push(item.key.origin);
            }
        }
        for origin in origins {
            let idxs: Vec<usize> = (0..items.len()).filter(|&i| items[i].key.origin == origin).collect();
            if let Err(code) = self.ensure_mailbox(origin).await {
                for i in idxs {
                    out[i] = Err(code);
                }
                continue;
            }
            self.announce_origin(origin, items, idxs, &mut out).await;
        }
        out
    }

    async fn withdraw(&self, origin: &str, swarm: &str, own_peer: &str) -> Check<()> {
        self.post(origin, "withdraw", json!({ "swarm": swarm, "peerId": own_peer, "mailboxId": self.mailbox_id })).await.map(|_| ())
    }
}

impl Net for HttpTracker {
    async fn signal(&self, origin: &str, swarm: &str, from: &str, to: &str, kind: &str, sdp: &str) -> Check<()> {
        if self.anonymous() {
            return Err("anonymous_mode");
        }
        self.post(origin, "signal", json!({ "swarm": swarm, "from": from, "to": to, "mailboxId": self.mailbox_id, "kind": kind, "sdp": sdp })).await.map(|_| ())
    }

    async fn ice(&self, origin: &str) -> Check<Vec<Value>> {
        // 匿名モードは TURN の資格情報も取りに行かない。
        if self.anonymous() {
            return Err("anonymous_mode");
        }
        let reply = self.post(origin, "ice", json!({})).await?;
        Ok(reply.get("iceServers").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

// ---------------------------------------------------------------------------
// アプリに入れる本物（1つだけ）
// ---------------------------------------------------------------------------

static STORAGE: Mutex<Option<String>> = Mutex::new(None);

/// 手元キャッシュの置き場を覚える。設定（上り速度・中継のみ・配布）を橋にも反映する。
pub fn configure(storage: &str) {
    *STORAGE.lock().unwrap_or_else(|p| p.into_inner()) = Some(storage.to_owned());
    if let Ok(cache) = MediaCache::open(storage) {
        let settings = cache.settings();
        bridge().apply_policy(&settings);
        // Arti は、匿名モードがオンで受け取り・配布・投稿のどれかがオンのときだけ作る。
        crate::tor_net::apply_in_background(&settings);
    }
}

fn storage() -> Option<String> {
    STORAGE.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// 群れの Worker への要求の経路。「Tor を求めている」印が立っていれば、設定を読む前でも Tor。
pub(crate) fn app_route() -> Route {
    if crate::tor_net::anonymous_requested() {
        return Route::Tor;
    }
    storage().and_then(|path| MediaCache::open(&path).ok()).map(|cache| cache.route()).unwrap_or(Route::Clear)
}

/// 群れの Worker へ出る全部の通信の関門。両方オフなら何も出さない。
fn app_gate(url: &str) -> Check<()> {
    let path = storage().ok_or("p2p_disabled")?;
    MediaCache::open(&path)?.tracker_connect(url)
}

pub fn tracker() -> &'static HttpTracker {
    static TRACKER: OnceLock<HttpTracker> = OnceLock::new();
    TRACKER.get_or_init(|| {
        let handler: Handler = Arc::new(|origin, value| Box::pin(async move { bridge().on_message(seeder(), &origin, value).await }));
        HttpTracker::with_route(Arc::new(app_gate), handler, Arc::new(GlobalSender), Arc::new(app_route)).expect("tracker client")
    })
}

pub struct TauriEmitter;

impl Emitter for TauriEmitter {
    fn emit(&self, event: &str, payload: Value) -> bool {
        use tauri::Emitter as _;
        crate::hub_window::app_handle().is_some_and(|app| app.emit_to("main", event, payload).is_ok())
    }
}

/// 橋が使う群れの Worker への口は、アプリで1つの `tracker()`。
pub struct GlobalNet;

impl Net for GlobalNet {
    async fn signal(&self, origin: &str, swarm: &str, from: &str, to: &str, kind: &str, sdp: &str) -> Check<()> {
        tracker().signal(origin, swarm, from, to, kind, sdp).await
    }
    async fn ice(&self, origin: &str) -> Check<Vec<Value>> {
        tracker().ice(origin).await
    }
}

pub fn bridge() -> &'static Bridge<TauriEmitter, GlobalNet> {
    static BRIDGE: OnceLock<Bridge<TauriEmitter, GlobalNet>> = OnceLock::new();
    BRIDGE.get_or_init(|| Bridge::new(TauriEmitter, GlobalNet, Limits::default()))
}

/// `Swarm` に渡す本物の転送。窓が橋につながるまで `available()` は偽。
pub struct BridgeTransport;

impl PeerTransport for BridgeTransport {
    fn available(&self) -> bool {
        // 匿名モードでは窓の WebRTC を使わない。元から（Tor 経由で）取る。
        bridge().is_attached() && !bridge().anonymous()
    }
    async fn fetch_piece(&self, peer: &str, key: &SwarmKey<'_>, index: usize, relay_only: bool) -> Check<Vec<u8>> {
        bridge().fetch(peer, key, index, relay_only).await
    }
    fn drop_peer(&self, peer: &str, swarm: &str) {
        bridge().drop_peer(peer, swarm);
    }
}

/// 設定が変わったとき。配布をやめたら告知を取り下げて接続を閉じる。両方オフなら群れの Worker へは何も送らず、
/// 手元の状態と受信箱だけ閉じる（告知は 30 分の期限で消える）。
pub async fn apply_settings(storage_path: &str) {
    configure(storage_path);
    let Ok(cache) = MediaCache::open(storage_path) else { return };
    let settings = cache.settings();
    crate::tor_net::apply(&settings).await;
    if !settings.seed {
        seeder().shutdown(&cache, tracker()).await;
    }
    if !settings.tracker_allowed() {
        bridge().shutdown_all();
        tracker().close_all();
    }
}

/// アプリを閉じるとき。告知を取り下げ（設定で許されるときだけ）、接続と受信箱を閉じる。
pub async fn shutdown() {
    #[cfg(debug_assertions)]
    eprintln!("media_swarm shutdown: begin, announced={}", seeder().count());
    if let Some(path) = storage() {
        if let Ok(cache) = MediaCache::open(&path) {
            seeder().shutdown(&cache, tracker()).await;
        }
    }
    seeder().drain();
    bridge().shutdown_all();
    tracker().close_all();
    #[cfg(debug_assertions)]
    eprintln!("media_swarm shutdown: done");
}

pub fn status() -> Status {
    bridge().status()
}

pub fn attach(storage_path: &str) {
    configure(storage_path);
    bridge().attach();
}

pub async fn serve(storage_path: &str, conn: &str, index: usize) -> Check<Vec<u8>> {
    let cache = MediaCache::open(storage_path)?;
    let store = PeerStore::new(&cache);
    bridge().serve(&cache, &store, seeder(), conn, index).await
}

// ---------------------------------------------------------------------------
// 試験
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
