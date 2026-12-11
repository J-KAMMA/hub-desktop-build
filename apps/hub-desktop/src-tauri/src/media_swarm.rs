//! 端末どうしの音声の受け渡し（docs/hub-p2p-redesign/DESIGN.md §9–§14、docs/hub-distributed-media/DESIGN.md §4–§6）。
//!
//! 通すのは作者が宣言し、フォロー中の作者の集合が認めた曲だけ（`media_declaration::decide`）。
//! 通信の二つの口（群れの Worker = `Tracker`、相手との直接の転送 = `PeerTransport`）は特性にしてあり、
//! 試験では偽物に差し替える。アプリには `media_swarm_net` の本物（HTTP/WebSocket の Tracker と、窓の
//! WebRTC `hub-media-v1` への橋）が入る。窓がまだ橋につながっていない間は `available()` が偽で、
//! 群れの Worker にも一切つながず、断片は元 HTTP（Music の Range）から取って検証・保管するだけになる。
//!
//! 守ること（AGENTS.md）:
//! - 受け取り・配布は別々の任意参加で既定オフ。両方オフなら群れの Worker に触れない（`tracker_connect`）。
//! - 群れは確認書の要約で決まる。peer ID は (端末, 曲, 起動) ごとの乱数で、何からも導かない。
//! - 受け取った断片は確認書の SHA-256 で照合し、合わなければ捨てて、その相手を今回は使わない。
//! - 写しは `media-cache/peer/` に別に置く。Personal Node の原本には混ぜない。
//! - 作者・Music の取り消しで写しを消し、告知をやめる。アプリを閉じれば告知は終わる。

use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};

use crate::artifact_store::sha256_hex;
use crate::media_cache::{
    ensure_keyset, get, json_body, poll_revocations, write_atomic, HttpSource, MaintainReport, MediaCache, MediaError,
    MediaSource, MAX_JSON_BYTES,
};
use crate::media_declaration::{attestation_digest, decide, kind_limit, music_service, Admitted, Intake};
use crate::media_manifest::{
    normalize_origin, origin_key, track_uuid, verify_tombstone, Attestation, CHUNK_SIZE,
};

type Check<T> = Result<T, &'static str>;

// ---------------------------------------------------------------------------
// 通信の口
// ---------------------------------------------------------------------------

/// 群れを指す一式。`origin` は曲の持ち主の Hub（群れの Worker は `<origin>/swarm/api/v1`）、
/// `digest` は確認書の要約（hello の `manifestSha256`）。
#[derive(Debug, Clone, Copy)]
pub struct SwarmKey<'a> {
    pub origin: &'a str,
    pub swarm: &'a str,
    pub track_id: &'a str,
    pub revision: u64,
    pub digest: &'a str,
}

/// まとめて告知する1件分。`manifest` は固定済みの鍵で検証した確認書そのもの。
pub struct AnnounceItem<'a> {
    pub key: SwarmKey<'a>,
    pub peer: String,
    pub manifest: &'a Value,
}

/// 群れの Worker（Media Tracker）。呼ぶ前に必ず `MediaCache::tracker_connect` を通す。
pub trait Tracker: Sync {
    fn peers(&self, key: &SwarmKey<'_>, own_peer: &str) -> impl Future<Output = Check<Vec<String>>> + Send;
    /// `manifest` は固定済みの鍵で検証した確認書そのもの。
    fn announce(&self, key: &SwarmKey<'_>, own_peer: &str, manifest: &Value) -> impl Future<Output = Check<()>> + Send;
    /// 複数の曲を1回の呼び出しで告知する。結果は `items` と同じ順。既定は1件ずつ（HttpTracker は束ねて送り、
    /// 429 は Retry-After の後に再送する）。
    fn announce_many<'a>(&'a self, items: &'a [AnnounceItem<'a>]) -> impl Future<Output = Vec<Check<()>>> + Send {
        async move {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(self.announce(&item.key, &item.peer, item.manifest).await);
            }
            out
        }
    }
    fn withdraw(&self, origin: &str, swarm: &str, own_peer: &str) -> impl Future<Output = Check<()>> + Send;
}

/// 相手の端末との直接の転送（`hub-media-v1` のデータチャネル）。
pub trait PeerTransport: Sync {
    /// 実際に相手へ届く経路があるか。偽なら群れの Worker にも触れない。
    fn available(&self) -> bool;
    fn fetch_piece(&self, peer: &str, key: &SwarmKey<'_>, index: usize, relay_only: bool) -> impl Future<Output = Check<Vec<u8>>> + Send;
    /// 合わない断片を送ってきた相手との接続を閉じる。
    fn drop_peer(&self, _peer: &str, _swarm: &str) {}
}

/// 何も運ばず、何もしない入れ物（橋が無い構成と試験用）。
pub struct Unwired;

impl Tracker for Unwired {
    async fn peers(&self, _: &SwarmKey<'_>, _: &str) -> Check<Vec<String>> {
        Err("tracker_unwired")
    }
    async fn announce(&self, _: &SwarmKey<'_>, _: &str, _: &Value) -> Check<()> {
        Err("tracker_unwired")
    }
    async fn withdraw(&self, _: &str, _: &str, _: &str) -> Check<()> {
        Err("tracker_unwired")
    }
}

impl PeerTransport for Unwired {
    fn available(&self) -> bool {
        false
    }
    async fn fetch_piece(&self, _: &str, _: &SwarmKey<'_>, _: usize, _: bool) -> Check<Vec<u8>> {
        Err("transport_unwired")
    }
}

// ---------------------------------------------------------------------------
// 群れの識別子と peer ID
// ---------------------------------------------------------------------------

/// 群れは確認書の要約で決まる（曲 ID・版・断片の一覧がそのまま入っている）。origin や作者は入れない。
pub fn swarm_id(attestation: &Value) -> Check<String> {
    let digest = attestation_digest(attestation)?;
    Ok(sha256_hex(format!("hub.media.swarm.v1\n{digest}").as_bytes()))
}

/// 起動ごとの peer ID の表。群れごとに別の乱数で、永続しない。
#[derive(Default)]
pub struct Session {
    ids: Mutex<HashMap<String, String>>,
}

impl Session {
    pub fn peer_id(&self, swarm: &str) -> String {
        let mut ids = self.ids.lock().unwrap_or_else(|p| p.into_inner());
        ids.entry(swarm.to_owned())
            .or_insert_with(|| {
                let mut bytes = [0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut bytes);
                bytes.iter().map(|b| format!("{b:02x}")).collect()
            })
            .clone()
    }
}

pub fn session() -> &'static Session {
    static SESSION: OnceLock<Session> = OnceLock::new();
    SESSION.get_or_init(Session::default)
}

pub fn seeder() -> &'static Seeder {
    static SEEDER: OnceLock<Seeder> = OnceLock::new();
    SEEDER.get_or_init(Seeder::default)
}

// ---------------------------------------------------------------------------
// 別置きの写し（media-cache/peer/<originKey>/<trackId>/<revision>/）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StoredTrack {
    pub origin: String,
    pub raw: Value,
    pub attestation: Attestation,
}

#[derive(Serialize, Deserialize)]
struct StoredDoc {
    origin: String,
    attestation: Value,
}

pub struct PeerStore {
    root: PathBuf,
}

impl PeerStore {
    pub fn new(cache: &MediaCache) -> Self {
        Self { root: cache.root().join("peer") }
    }

    fn track_dir(&self, origin: &str, track_id: &str) -> PathBuf {
        self.root.join(origin_key(origin)).join(track_id)
    }

    fn rev_dir(&self, origin: &str, att: &Attestation) -> PathBuf {
        self.track_dir(origin, &att.track_id).join(att.revision.to_string())
    }

    /// 確認書を保存して曲の置き場を作る。別の版の写しは消す。
    pub fn begin(&self, origin: &str, raw: &Value, att: &Attestation, now: DateTime<Utc>) -> Check<()> {
        let dir = self.rev_dir(origin, att);
        if let Ok(read) = std::fs::read_dir(self.track_dir(origin, &att.track_id)) {
            for entry in read.flatten() {
                if entry.path() != dir {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        let bytes = serde_json::to_vec(&StoredDoc { origin: origin.to_owned(), attestation: raw.clone() }).map_err(|_| "cache_write")?;
        write_atomic(&dir.join("attestation.json"), &bytes)?;
        self.touch_verified(origin, &att.track_id, now)
    }

    /// Music が今この曲を配ってよいと答えた時刻。写しごとに残し、確かめられない時間を測る。
    pub fn touch_verified(&self, origin: &str, track_id: &str, now: DateTime<Utc>) -> Check<()> {
        write_atomic(&self.track_dir(origin, track_id).join("verified-at"), now.to_rfc3339().as_bytes())
    }

    /// 最後に確かめた時刻。記録が無い古い写しは、確認書の保存時刻（無ければ不明）。
    pub fn verified_at(&self, origin: &str, track_id: &str) -> Option<DateTime<Utc>> {
        let dir = self.track_dir(origin, track_id);
        if let Some(at) = std::fs::read_to_string(dir.join("verified-at")).ok().and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok()) {
            return Some(at.with_timezone(&Utc));
        }
        None
    }

    fn piece_path(&self, origin: &str, att: &Attestation, index: usize) -> PathBuf {
        self.rev_dir(origin, att).join("chunks").join(format!("{index:08}.bin"))
    }

    /// 確認書の SHA-256 に合う断片だけ保存する。
    pub fn put_piece(&self, origin: &str, att: &Attestation, index: usize, bytes: &[u8]) -> Check<()> {
        if !att.verify_piece(index, bytes) {
            return Err("piece_rejected");
        }
        write_atomic(&self.piece_path(origin, att, index), bytes)
    }

    /// 読み出しのたびに照合する。合わない断片は消す。
    pub fn read_piece(&self, origin: &str, att: &Attestation, index: usize) -> Option<Vec<u8>> {
        let path = self.piece_path(origin, att, index);
        let bytes = std::fs::read(&path).ok()?;
        if att.verify_piece(index, &bytes) {
            Some(bytes)
        } else {
            let _ = std::fs::remove_file(&path);
            None
        }
    }

    pub fn assemble(&self, origin: &str, att: &Attestation) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for index in 0..att.pieces.len() {
            out.extend_from_slice(&self.read_piece(origin, att, index)?);
        }
        Some(out)
    }

    pub fn is_complete(&self, origin: &str, att: &Attestation) -> bool {
        (0..att.pieces.len()).all(|index| self.read_piece(origin, att, index).is_some())
    }

    pub fn delete(&self, origin: &str, track_id: &str) -> Check<bool> {
        let dir = self.track_dir(origin, track_id);
        let existed = dir.exists();
        if existed {
            std::fs::remove_dir_all(&dir).map_err(|_| "cache_delete_failed")?;
            if dir.exists() {
                return Err("cache_delete_failed");
            }
        }
        Ok(existed)
    }

    pub fn tracks(&self) -> Vec<StoredTrack> {
        let mut out = Vec::new();
        let Ok(origins) = std::fs::read_dir(&self.root) else { return out };
        for origin_dir in origins.flatten() {
            let Ok(tracks) = std::fs::read_dir(origin_dir.path()) else { continue };
            for track_dir in tracks.flatten() {
                let Ok(revisions) = std::fs::read_dir(track_dir.path()) else { continue };
                for revision in revisions.flatten() {
                    let Some(doc) = std::fs::read(revision.path().join("attestation.json"))
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<StoredDoc>(&bytes).ok())
                    else {
                        continue;
                    };
                    if let Ok(attestation) = serde_json::from_value::<Attestation>(doc.attestation.clone()) {
                        out.push(StoredTrack { origin: doc.origin, raw: doc.attestation, attestation });
                    }
                }
            }
        }
        out
    }

    pub fn usage_bytes(&self) -> u64 {
        fn walk(dir: &std::path::Path) -> u64 {
            std::fs::read_dir(dir)
                .map(|rd| rd.flatten().map(|e| if e.path().is_dir() { walk(&e.path()) } else { e.metadata().map(|m| m.len()).unwrap_or(0) }).sum())
                .unwrap_or(0)
        }
        walk(&self.root)
    }
}

// ---------------------------------------------------------------------------
// 取り込みの入力と判定
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Documents {
    pub declarations: Vec<Value>,
    pub tombstones: Vec<Value>,
    pub followed: BTreeSet<String>,
}

/// 固定済みの鍵集合・購読する Music の tombstone・宣言・フォロー中の作者の鍵で `decide` に掛ける。
pub fn admit(cache: &MediaCache, origin: &str, raw: &Value, docs: &Documents, now: DateTime<Utc>) -> Check<Admitted> {
    let keys = cache.keyset(origin).ok_or("intake_no_keyset")?;
    let table = cache.tombstones();
    let service = music_service(origin);
    decide(&Intake {
        origin,
        kind: "audio",
        service: &service,
        max_bytes: kind_limit("audio"),
        keys: &keys,
        service_tombstones: &table,
        attestation: Some(raw),
        declarations: &docs.declarations,
        author_tombstones: &docs.tombstones,
        followed_keys: &docs.followed,
        now,
    })
}

/// 取り消し系の拒否（写しを消し、告知をやめる）。フォローを外した・宣言が無いだけなら消さず、告知だけやめる。
fn revokes(code: &str) -> bool {
    matches!(code, "intake_service_tombstone" | "intake_author_tombstone")
}

// ---------------------------------------------------------------------------
// 配る側の状態（メモリだけ。アプリを閉じれば終わる）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Announced {
    pub(crate) origin: String,
    pub(crate) track_id: String,
    pub(crate) peer_id: String,
    pub(crate) revision: u64,
    pub(crate) digest: String,
}

/// 再生の直後に告知を待たせておく1件（確認書そのものを持つ）。短い間にたまった分を1回の告知にまとめる。
#[derive(Debug, Clone)]
pub(crate) struct PendingAnnounce {
    pub(crate) origin: String,
    pub(crate) swarm: String,
    pub(crate) track_id: String,
    pub(crate) revision: u64,
    pub(crate) digest: String,
    pub(crate) manifest: Value,
}

#[derive(Default)]
pub struct Seeder {
    announced: Mutex<HashMap<String, Announced>>,
    /// 真なら再生の告知は送らず待たせる（アプリの口で有効にする）。偽なら従来どおりその場で送る。
    defer: AtomicBool,
    pending: Mutex<Vec<PendingAnnounce>>,
}

impl Seeder {
    pub fn count(&self) -> usize {
        self.announced.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 告知中の群れ（受信箱に来た offer の宛先の確認と hello の値に使う）。
    pub(crate) fn find_swarm(&self, swarm: &str) -> Option<Announced> {
        self.announced.lock().unwrap_or_else(|p| p.into_inner()).get(swarm).cloned()
    }

    /// アプリを閉じる・配布をやめるとき、告知の記録を空にして中身を返す。
    pub(crate) fn drain(&self) -> Vec<(String, Announced)> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).clear();
        self.announced.lock().unwrap_or_else(|p| p.into_inner()).drain().collect()
    }

    pub(crate) fn hold(&self, swarm: String, item: Announced) {
        self.announced.lock().unwrap_or_else(|p| p.into_inner()).insert(swarm, item);
    }

    pub(crate) fn set_defer(&self, on: bool) {
        self.defer.store(on, AtomicOrdering::SeqCst);
    }

    fn defers(&self) -> bool {
        self.defer.load(AtomicOrdering::SeqCst)
    }

    fn queue(&self, item: PendingAnnounce) {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        pending.retain(|p| p.swarm != item.swarm);
        pending.push(item);
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.lock().unwrap_or_else(|p| p.into_inner()).is_empty()
    }

    fn take_pending(&self) -> Vec<PendingAnnounce> {
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn holds(&self, swarm: &str) -> bool {
        self.announced.lock().unwrap_or_else(|p| p.into_inner()).contains_key(swarm)
    }

    /// 相手の要求に答える。告知していない群れ、失効した曲、無い断片には答えない。
    pub fn serve(&self, cache: &MediaCache, store: &PeerStore, swarm: &str, index: usize) -> Check<Vec<u8>> {
        let item = self.announced.lock().unwrap_or_else(|p| p.into_inner()).get(swarm).cloned().ok_or("missing")?;
        let stored = store
            .tracks()
            .into_iter()
            .find(|t| t.origin == item.origin && t.attestation.track_id == item.track_id)
            .ok_or("missing")?;
        if cache.tombstones().blocks(&stored.origin, &stored.attestation.track_id, stored.attestation.revision) {
            return Err("revoked");
        }
        store.read_piece(&stored.origin, &stored.attestation, index).ok_or("missing")
    }

    /// アプリを閉じるとき。設定で群れに触れない状態なら、メモリを空にするだけ。
    pub async fn shutdown<T: Tracker>(&self, cache: &MediaCache, tracker: &T) {
        for (swarm, item) in self.drain() {
            if cache.tracker_connect("swarm/withdraw").is_ok() {
                let _ = tracker.withdraw(&item.origin, &swarm, &item.peer_id).await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 本体
// ---------------------------------------------------------------------------

pub struct Swarm<'a, S, T, X> {
    pub source: &'a S,
    pub cache: &'a MediaCache,
    pub store: &'a PeerStore,
    pub tracker: &'a T,
    pub transport: &'a X,
    pub session: &'a Session,
    pub seeder: &'a Seeder,
}

enum Attested {
    Doc(Value),
    Gone,
    NotFound,
    Unreachable,
}

impl<S: MediaSource, T: Tracker, X: PeerTransport> Swarm<'_, S, T, X> {
    fn live(&self) -> bool {
        self.transport.available()
    }

    fn may_announce(&self) -> bool {
        self.cache.settings().seed && self.live() && self.cache.tracker_connect("swarm/announce").is_ok()
    }

    async fn announce(&self, key: &SwarmKey<'_>, manifest: &Value) {
        if self.seeder.defers() {
            // 続けて何曲か再生しても告知は1回にまとまる（IP あたり 1 分 6 回の枠を使い切らない）。
            if self.may_announce() && !self.seeder.holds(key.swarm) {
                self.seeder.queue(PendingAnnounce { origin: key.origin.to_owned(), swarm: key.swarm.to_owned(), track_id: key.track_id.to_owned(), revision: key.revision, digest: key.digest.to_owned(), manifest: manifest.clone() });
            }
            return;
        }
        self.announce_many(&[(*key, manifest)]).await;
    }

    /// 待たせていた告知をまとめて出す。そのあいだに消えた・失効した・欠けた曲は出さない。
    pub async fn flush_pending(&self) {
        let live: Vec<PendingAnnounce> = self
            .seeder
            .take_pending()
            .into_iter()
            .filter(|p| {
                !self.cache.tombstones().blocks(&p.origin, &p.track_id, p.revision)
                    && self.store.tracks().iter().any(|t| t.origin == p.origin && t.attestation.track_id == p.track_id && t.attestation.revision == p.revision && self.store.is_complete(&p.origin, &t.attestation))
            })
            .collect();
        let batch: Vec<(SwarmKey<'_>, &Value)> = live.iter().map(|p| (SwarmKey { origin: &p.origin, swarm: &p.swarm, track_id: &p.track_id, revision: p.revision, digest: &p.digest }, &p.manifest)).collect();
        self.announce_many(&batch).await;
    }

    /// 告知を束ねて出す。すでに告知中の曲は飛ばす。成功したものだけ `Seeder` に記録する。
    async fn announce_many(&self, items: &[(SwarmKey<'_>, &Value)]) {
        if items.is_empty() || !self.may_announce() {
            return;
        }
        let todo: Vec<AnnounceItem<'_>> = items
            .iter()
            .filter(|(key, _)| !self.seeder.holds(key.swarm))
            .map(|(key, manifest)| AnnounceItem { key: *key, peer: self.session.peer_id(key.swarm), manifest })
            .collect();
        if todo.is_empty() {
            return;
        }
        let results = self.tracker.announce_many(&todo).await;
        for (item, result) in todo.iter().zip(results) {
            if result.is_ok() {
                self.seeder.hold(
                    item.key.swarm.to_owned(),
                    Announced { origin: item.key.origin.to_owned(), track_id: item.key.track_id.to_owned(), peer_id: item.peer.clone(), revision: item.key.revision, digest: item.key.digest.to_owned() },
                );
            }
        }
    }

    /// 告知をやめる（メモリから外し、群れの Worker へ取り下げを送る）。
    async fn stop_announcing(&self, origin: &str, track_id: &str) {
        let hit: Vec<(String, Announced)> = {
            let mut map = self.seeder.announced.lock().unwrap_or_else(|p| p.into_inner());
            let keys: Vec<String> = map.iter().filter(|(_, a)| a.origin == origin && a.track_id == track_id).map(|(k, _)| k.clone()).collect();
            keys.into_iter().filter_map(|k| map.remove(&k).map(|a| (k, a))).collect()
        };
        for (swarm, item) in hit {
            if self.cache.tracker_connect("swarm/withdraw").is_ok() {
                let _ = self.tracker.withdraw(&item.origin, &swarm, &item.peer_id).await;
            }
        }
    }

    async fn drop_track(&self, origin: &str, track_id: &str) {
        self.stop_announcing(origin, track_id).await;
        let _ = self.store.delete(origin, track_id);
    }

    /// Music から確認書を取る。404/410 は写しを消し、告知をやめる。
    async fn fetch_attestation(&self, origin: &str, track_id: &str, now: DateTime<Utc>) -> Attested {
        let url = format!("{origin}/music/api/p2p/v1/tracks/{track_id}/attestation");
        let Some(reply) = get(self.source, self.cache, &url, None, MAX_JSON_BYTES).await else { return Attested::Unreachable };
        match reply.status {
            200 => json_body(&reply).map(Attested::Doc).unwrap_or(Attested::Unreachable),
            410 => {
                if let (Some(body), Ok(keys)) = (json_body(&reply), ensure_keyset(self.source, self.cache, origin, now, false).await) {
                    let doc = body.get("tombstone").unwrap_or(&body);
                    if let Ok(tombstone) = verify_tombstone(&keys, doc, now) {
                        let _ = self.cache.apply_tombstone(&tombstone, now);
                    }
                }
                self.drop_track(origin, track_id).await;
                Attested::Gone
            }
            404 => {
                self.drop_track(origin, track_id).await;
                Attested::NotFound
            }
            _ => Attested::Unreachable,
        }
    }

    /// 判定。鍵が未知で落ちたら、固定済みの鍵で署名された更新があるときだけ一度読み直す。
    async fn admit_with_refresh(&self, origin: &str, raw: &Value, docs: &Documents, now: DateTime<Utc>) -> Check<Admitted> {
        let first = admit(self.cache, origin, raw, docs, now);
        if first == Err("intake_attestation_invalid") && ensure_keyset(self.source, self.cache, origin, now, true).await.is_ok() {
            return admit(self.cache, origin, raw, docs, now);
        }
        first
    }

    /// 再生。`Ok(None)` は「この経路では扱わない」で、呼び出し側が通常の再生へ進む。
    pub async fn play(&self, docs: &Documents, own_origin: &str, origin: &str, track_id: &str, now: DateTime<Utc>) -> Result<Option<Vec<u8>>, MediaError> {
        let settings = self.cache.settings();
        if !settings.receive_from_peers && !settings.seed {
            return Ok(None); // 両方オフ: 何にも触れない
        }
        let id = track_uuid(track_id).ok_or(MediaError::Refused("media_track_id"))?;
        let origin = normalize_origin(origin).map_err(|_| MediaError::Refused("media_origin"))?;
        let own = normalize_origin(own_origin).map_err(|_| MediaError::Refused("media_origin"))?;
        if origin != own && !settings.allowed_origins.contains(&origin) {
            { #[cfg(debug_assertions)] eprintln!("media_swarm play none: origin"); }
            return Ok(None);
        }
        if let Err(e) = ensure_keyset(self.source, self.cache, &origin, now, false).await {
            #[cfg(debug_assertions)]
            eprintln!("media_swarm play none: keyset {e}");
            let _ = e;
            return Ok(None);
        }
        let raw = match self.fetch_attestation(&origin, &id, now).await {
            Attested::Doc(raw) => raw,
            Attested::Gone => return Err(MediaError::Revoked("media_revoked")),
            Attested::NotFound | Attested::Unreachable => {
                { #[cfg(debug_assertions)] eprintln!("media_swarm play none: attestation"); }
                return Ok(None);
            }
        };
        let admitted = match self.admit_with_refresh(&origin, &raw, docs, now).await {
            Ok(admitted) => admitted,
            Err(code) => {
                #[cfg(debug_assertions)]
                eprintln!("media_swarm play none: admit {code}");
                if revokes(code) {
                    self.drop_track(&origin, &id).await;
                }
                return Ok(None);
            }
        };
        let att = admitted.attestation;
        if att.track_id != id {
            return Ok(None);
        }
        let swarm = swarm_id(&raw).map_err(|_| MediaError::Unavailable("media_attestation_invalid"))?;
        let limit = settings.cache_limit_mib * 1024 * 1024;
        let need = att.pieces.len() as u64 * CHUNK_SIZE;
        if self.store.usage_bytes() + need > limit && !self.store.tracks().iter().any(|t| t.origin == origin && t.attestation.track_id == id) {
            return Err(MediaError::Unavailable("media_quota"));
        }
        self.store.begin(&origin, &raw, &att, now).map_err(|_| MediaError::Unavailable("media_cache_write"))?;

        let own_peer = self.session.peer_id(&swarm);
        let digest = attestation_digest(&raw).map_err(|_| MediaError::Unavailable("media_attestation_invalid"))?;
        let key = SwarmKey { origin: &origin, swarm: &swarm, track_id: &id, revision: att.revision, digest: &digest };
        let mut peers: Option<Vec<String>> = None;
        let mut bad: BTreeSet<String> = BTreeSet::new();
        let url = format!("{origin}/music/api/tracks/{id}/audio");
        for index in 0..att.pieces.len() {
            if self.store.read_piece(&origin, &att, index).is_some() {
                continue;
            }
            let mut stored = false;
            // 1. 相手から（受け取りが有効で、実際に運べるときだけ。群れの Worker にはここでだけ聞く）。
            if settings.receive_from_peers && self.live() {
                if peers.is_none() {
                    peers = Some(if self.cache.tracker_connect("swarm/peers").is_ok() {
                        self.tracker.peers(&key, &own_peer).await.unwrap_or_default()
                    } else {
                        Vec::new()
                    });
                }
                for peer in peers.clone().unwrap_or_default() {
                    if bad.contains(&peer) {
                        continue;
                    }
                    match self.transport.fetch_piece(&peer, &key, index, settings.relay_only).await {
                        Ok(bytes) if att.verify_piece(index, &bytes) => {
                            if self.store.put_piece(&origin, &att, index, &bytes).is_ok() {
                                stored = true;
                                break;
                            }
                        }
                        Ok(_) => {
                            self.transport.drop_peer(&peer, &swarm); // 合わない断片は捨て、接続も閉じ、この相手は今回は使わない
                            bad.insert(peer);
                        }
                        Err(_) => {}
                    }
                }
            }
            // 2. 足りない断片は Music の Range から（これも同じ SHA-256 で照合）。
            if !stored {
                let start = index as u64 * CHUNK_SIZE;
                for _ in 0..2 {
                    let reply = get(self.source, self.cache, &url, Some((start, start + CHUNK_SIZE - 1)), CHUNK_SIZE as usize + 1024)
                        .await
                        .ok_or(MediaError::Unavailable("media_network"))?;
                    if reply.status != 206 {
                        return Err(MediaError::Unavailable("media_range_unsupported"));
                    }
                    if self.store.put_piece(&origin, &att, index, &reply.body).is_ok() {
                        stored = true;
                        break;
                    }
                }
            }
            if !stored {
                return Err(MediaError::Unavailable("media_piece_rejected"));
            }
        }
        let bytes = self.store.assemble(&origin, &att).ok_or(MediaError::Unavailable("media_assemble"))?;
        self.announce(&key, &raw).await;
        Ok(Some(bytes))
    }

    /// 起動時と 60 分ごと: 失効を取り込み、写しを確かめ、通る完全な写しだけ告知する。
    pub async fn maintain(&self, docs: &Documents, now: DateTime<Utc>) -> MaintainReport {
        let mut report = MaintainReport::default();
        let tracks = self.store.tracks();
        let mut origins: Vec<String> = tracks.iter().map(|t| t.origin.clone()).collect();
        origins.sort();
        origins.dedup();
        for origin in &origins {
            poll_revocations(self.source, self.cache, origin, now, &mut report).await;
        }
        // 告知は最後に束ねて出す（1曲ずつだと IP あたり 1 分 6 回の枠に当たる）。
        let mut to_announce: Vec<(String, String, String, u64, String, Value)> = Vec::new();
        for track in tracks {
            let (origin, id) = (track.origin.clone(), track.attestation.track_id.clone());
            if self.cache.tombstones().blocks(&origin, &id, track.attestation.revision) {
                self.drop_track(&origin, &id).await;
                report.dropped += 1;
                continue;
            }
            let raw = match self.fetch_attestation(&origin, &id, now).await {
                Attested::Doc(raw) => raw,
                Attested::Gone | Attested::NotFound => {
                    report.dropped += 1;
                    continue;
                }
                Attested::Unreachable => {
                    report.unreachable += 1;
                    self.stop_announcing(&origin, &id).await; // 確かめられない間は配らない
                    // 確かめられないまま manifest の最長寿命（6時間）を過ぎた写しは消す（AGENTS.md）。記録が無い写しも消す。
                    let expired = self.store.verified_at(&origin, &id).map(|at| now - at > chrono::Duration::seconds(crate::media_manifest::MAX_LIFETIME_SECONDS)).unwrap_or(true);
                    if expired {
                        self.drop_track(&origin, &id).await;
                        report.dropped += 1;
                    }
                    continue;
                }
            };
            report.revalidated += 1;
            let _ = self.store.touch_verified(&origin, &id, now);
            match self.admit_with_refresh(&origin, &raw, docs, now).await {
                Ok(admitted) => {
                    if admitted.attestation.revision != track.attestation.revision {
                        self.drop_track(&origin, &id).await; // 新しい版は取り直す
                        report.dropped += 1;
                    } else if self.store.is_complete(&origin, &track.attestation) {
                        if let (Ok(swarm), Ok(digest)) = (swarm_id(&raw), attestation_digest(&raw)) {
                            to_announce.push((origin.clone(), swarm, id.clone(), admitted.attestation.revision, digest, raw.clone()));
                        }
                    }
                }
                Err(code) => {
                    if revokes(code) {
                        self.drop_track(&origin, &id).await;
                        report.dropped += 1;
                    } else {
                        self.stop_announcing(&origin, &id).await;
                    }
                }
            }
        }
        let batch: Vec<(SwarmKey<'_>, &Value)> = to_announce
            .iter()
            .map(|(origin, swarm, id, revision, digest, raw)| (SwarmKey { origin, swarm, track_id: id, revision: *revision, digest }, raw))
            .collect();
        self.announce_many(&batch).await;
        report
    }
}

// ---------------------------------------------------------------------------
// コマンドの口（lib.rs から）
// ---------------------------------------------------------------------------

/// 端末内の宣言と、フォロー中の作者の鍵から入力を組む。
pub fn documents(storage: &str, followed: BTreeSet<String>) -> Documents {
    let store = crate::media_declaration::LocalStore::load(storage);
    let (declarations, tombstones) = crate::media_declaration_net::intake_documents(&store);
    let mut followed = followed;
    followed.extend(crate::dev_p2p::follow_declared_authors(&declarations));
    Documents { declarations, tombstones, followed }
}

/// 再生の口。受け取りも配布もオフ、または通らない曲なら `Ok(None)`（通常の再生へ）。
pub(crate) async fn command_audio(storage: &str, own_origin: &str, origin: &str, track_id: &str, hub_base: &str) -> Result<Option<Vec<u8>>, String> {
    let cache = MediaCache::open(storage).map_err(String::from)?;
    let settings = cache.settings();
    if !settings.receive_from_peers && !settings.seed {
        return Ok(None);
    }
    let followed = crate::media_declaration_net::followed_keys(hub_base, false).await.unwrap_or_default();
    let docs = documents(storage, followed);
    let source = HttpSource::for_cache(&cache).map_err(String::from)?;
    let store = PeerStore::new(&cache);
    crate::media_swarm_net::configure(storage);
    let swarm = Swarm { source: &source, cache: &cache, store: &store, tracker: crate::media_swarm_net::tracker(), transport: &crate::media_swarm_net::BridgeTransport, session: session(), seeder: seeder() };
    seeder().set_defer(true);
    let outcome = swarm.play(&docs, own_origin, origin, track_id, Utc::now()).await;
    if seeder().has_pending() {
        schedule_flush(storage.to_owned(), hub_base.to_owned());
    }
    #[cfg(debug_assertions)]
    eprintln!("media_swarm play: {}", match &outcome { Ok(Some(b)) => format!("peers-path ok, {} bytes", b.len()), Ok(None) => "not handled by the swarm path".to_owned(), Err(e) => format!("error {e}") });
    match outcome {
        Ok(found) => Ok(found),
        Err(MediaError::Unavailable(_)) => Ok(None),
        Err(other) => Err(other.to_string()),
    }
}


static FLUSH_RUNNING: AtomicBool = AtomicBool::new(false);
/// 再生から告知までの間（この間に再生した曲は同じ告知にまとまる）。
const FLUSH_DELAY: std::time::Duration = std::time::Duration::from_secs(3);
/// 告知の送信と送信の最短の間隔。再生が続いても IP あたり 1 分 6 回の枠の半分（1 分 4 回まで）に収める。
const FLUSH_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
static LAST_FLUSH: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// 再生で待たせた告知を、少し待ってからまとめて出す。実行中なら何もしない（実行中の周回が拾う）。
fn schedule_flush(storage: String, hub_base: String) {
    if FLUSH_RUNNING.swap(true, AtomicOrdering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        loop {
            let since = LAST_FLUSH.lock().unwrap_or_else(|p| p.into_inner()).map(|t| t.elapsed());
            tokio::time::sleep(since.map_or(FLUSH_DELAY, |e| FLUSH_DELAY.max(FLUSH_MIN_INTERVAL.saturating_sub(e)))).await;
            *LAST_FLUSH.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
            let _ = flush_announces(&storage, &hub_base).await;
            if !seeder().has_pending() {
                break;
            }
        }
        FLUSH_RUNNING.store(false, AtomicOrdering::SeqCst);
        if seeder().has_pending() {
            schedule_flush(storage, hub_base);
        }
    });
}

async fn flush_announces(storage: &str, _hub_base: &str) -> Result<(), String> {
    let cache = MediaCache::open(storage).map_err(String::from)?;
    let source = HttpSource::for_cache(&cache).map_err(String::from)?;
    let store = PeerStore::new(&cache);
    crate::media_swarm_net::configure(storage);
    let swarm = Swarm { source: &source, cache: &cache, store: &store, tracker: crate::media_swarm_net::tracker(), transport: &crate::media_swarm_net::BridgeTransport, session: session(), seeder: seeder() };
    swarm.flush_pending().await;
    Ok(())
}

/// 起動時と 60 分ごと（lib.rs の保守の口から）。受け取りも配布もオフなら何にも触れない。
pub(crate) async fn command_maintain(storage: &str, hub_base: &str) -> Result<MaintainReport, String> {
    let cache = MediaCache::open(storage).map_err(String::from)?;
    if !cache.settings().tracker_allowed() {
        return Ok(MaintainReport::default());
    }
    let followed = crate::media_declaration_net::followed_keys(hub_base, false).await.unwrap_or_default();
    let docs = documents(storage, followed);
    let source = HttpSource::for_cache(&cache).map_err(String::from)?;
    let store = PeerStore::new(&cache);
    crate::media_swarm_net::configure(storage);
    let swarm = Swarm { source: &source, cache: &cache, store: &store, tracker: crate::media_swarm_net::tracker(), transport: &crate::media_swarm_net::BridgeTransport, session: session(), seeder: seeder() };
    Ok(swarm.maintain(&docs, Utc::now()).await)
}

/// 試験の補助: 群れに送る本文は swarm と peerId だけ。
#[allow(dead_code)]
pub fn tracker_body(swarm: &str, peer: &str) -> Value {
    json!({ "swarm": swarm, "peerId": peer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_cache::{MediaP2pSettings, Reply};
    use crate::media_declaration::{declaration_statement, tombstone_statement, verify_declaration};
    use crate::media_manifest::testkit::*;
    use crate::node_identity::NodeKey;
    use crate::portable_identity::{did_key_from_jwk, sign_document};
    use ed25519_dalek::SigningKey;
    use std::path::PathBuf;
    use std::sync::Arc;

    const SIGNED_AT: &str = "2026-10-12T03:30:00.000Z";

    /// Music Worker の代役。確認書・鍵集合・Range・失効一覧を返す。
    struct FakeMusic {
        key: SigningKey,
        audio: Vec<u8>,
        state: Mutex<MusicState>,
    }
    struct MusicState {
        revision: u64,
        status: u16, // 確認書の応答（200 / 404 / 410）
        tombstones: Vec<Value>,
        requests: Vec<String>,
        corrupt_range: bool,
    }

    impl FakeMusic {
        fn new() -> Self {
            let audio: Vec<u8> = (0..(2 * CHUNK_SIZE as usize + 321)).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
            Self { key: signing_key(1), audio, state: Mutex::new(MusicState { revision: 3, status: 200, tombstones: Vec::new(), requests: Vec::new(), corrupt_range: false }) }
        }
        fn st(&self) -> std::sync::MutexGuard<'_, MusicState> {
            self.state.lock().unwrap()
        }
        fn pieces(&self) -> Vec<&[u8]> {
            self.audio.chunks(CHUNK_SIZE as usize).collect()
        }
        fn attestation(&self) -> Value {
            attestation(TRACK, self.st().revision, &self.pieces(), &self.key)
        }
        fn count(&self, needle: &str) -> usize {
            self.st().requests.iter().filter(|r| r.contains(needle)).count()
        }
    }

    impl MediaSource for FakeMusic {
        async fn get(&self, url: &str, range: Option<(u64, u64)>, _max: usize) -> Result<Reply, &'static str> {
            self.st().requests.push(url.to_owned());
            let path = url.strip_prefix(ORIGIN).unwrap();
            let json = |status: u16, value: Value| Ok(Reply { status, body: serde_json::to_vec(&value).unwrap() });
            if path == "/music/api/p2p/v1/keys" {
                return json(200, default_keyset());
            }
            if path.starts_with("/music/api/p2p/v1/revocations") {
                let after: usize = path.split("after=").nth(1).unwrap().split('&').next().unwrap().parse().unwrap();
                let s = self.st();
                let items: Vec<Value> = s.tombstones.iter().skip(after).cloned().collect();
                return json(200, json!({"type": "hub.music.revocations.v1", "origin": ORIGIN, "items": items, "next": s.tombstones.len()}));
            }
            if path == format!("/music/api/p2p/v1/tracks/{TRACK}/attestation") {
                let status = self.st().status;
                return match status {
                    200 => json(200, self.attestation()),
                    410 => json(410, self.st().tombstones.last().cloned().unwrap_or(json!({}))),
                    other => json(other, json!({"error": "not_found"})),
                };
            }
            if path == format!("/music/api/tracks/{TRACK}/audio") {
                let (start, end) = range.ok_or("no range")?;
                let end = (end as usize).min(self.audio.len() - 1);
                let mut body = self.audio[start as usize..=end].to_vec();
                if self.st().corrupt_range {
                    body[0] ^= 0xff;
                }
                return Ok(Reply { status: 206, body });
            }
            json(404, json!({}))
        }
    }

    #[derive(Default)]
    struct FakeTracker {
        calls: Mutex<Vec<String>>,
        peers: Mutex<Vec<String>>,
    }
    impl FakeTracker {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }
    impl Tracker for FakeTracker {
        async fn peers(&self, _key: &SwarmKey<'_>, _own: &str) -> Check<Vec<String>> {
            self.calls.lock().unwrap().push("peers".into());
            Ok(self.peers.lock().unwrap().clone())
        }
        async fn announce(&self, key: &SwarmKey<'_>, own: &str, manifest: &Value) -> Check<()> {
            assert_eq!(manifest.get("trackId").and_then(Value::as_str), Some(key.track_id), "the verified attestation itself is announced");
            assert_eq!(key.digest, attestation_digest(manifest).unwrap());
            self.calls.lock().unwrap().push(format!("announce:{}:{own}", key.swarm));
            Ok(())
        }
        async fn withdraw(&self, _origin: &str, swarm: &str, own: &str) -> Check<()> {
            self.calls.lock().unwrap().push(format!("withdraw:{swarm}:{own}"));
            Ok(())
        }
    }

    /// 相手の端末の代役。peer ごとに「正しい曲を返す」「壊して返す」「答えない」を決める。
    struct FakeTransport {
        online: bool,
        audio: Vec<u8>,
        behaviour: Mutex<HashMap<String, &'static str>>,
        served: Mutex<Vec<(String, usize)>>,
        relay_flags: Mutex<Vec<bool>>,
        dropped: Mutex<Vec<String>>,
    }
    impl FakeTransport {
        fn new(audio: &[u8], online: bool) -> Self {
            Self { online, audio: audio.to_vec(), behaviour: Mutex::new(HashMap::new()), served: Mutex::new(Vec::new()), relay_flags: Mutex::new(Vec::new()), dropped: Mutex::new(Vec::new()) }
        }
        fn set(&self, peer: &str, how: &'static str) {
            self.behaviour.lock().unwrap().insert(peer.to_owned(), how);
        }
    }
    impl PeerTransport for FakeTransport {
        fn available(&self) -> bool {
            self.online
        }
        fn drop_peer(&self, peer: &str, _swarm: &str) {
            self.dropped.lock().unwrap().push(peer.to_owned());
        }
        async fn fetch_piece(&self, peer: &str, _key: &SwarmKey<'_>, index: usize, relay_only: bool) -> Check<Vec<u8>> {
            self.served.lock().unwrap().push((peer.to_owned(), index));
            self.relay_flags.lock().unwrap().push(relay_only);
            let how = self.behaviour.lock().unwrap().get(peer).copied().unwrap_or("good");
            let start = index * CHUNK_SIZE as usize;
            let end = (start + CHUNK_SIZE as usize).min(self.audio.len());
            let mut piece = self.audio[start..end].to_vec();
            match how {
                "good" => Ok(piece),
                "corrupt" => {
                    piece[0] ^= 0xff;
                    Ok(piece)
                }
                _ => Err("peer_silent"),
            }
        }
    }

    struct World {
        cache: MediaCache,
        dir: PathBuf,
        music: FakeMusic,
        tracker: FakeTracker,
        author: NodeKey,
        did: String,
    }

    fn world() -> World {
        let dir = std::env::temp_dir().join(format!("hub-swarm-{}", uuid::Uuid::new_v4()));
        let cache = MediaCache::open_with_log(&dir.to_string_lossy(), Arc::new(Mutex::new(Vec::new()))).unwrap();
        let author = NodeKey::create();
        let did = did_key_from_jwk(&author.public_jwk()).unwrap();
        World { cache, dir, music: FakeMusic::new(), tracker: FakeTracker::default(), author, did }
    }

    fn settings(w: &World, receive: bool, seed: bool) {
        w.cache.set_settings(MediaP2pSettings { receive_from_peers: receive, seed, ..Default::default() }).unwrap();
    }

    fn sign(w: &World, statement: Value) -> Value {
        sign_document(&|data| Some(w.author.sign_bytes(data)), &w.did, statement, SIGNED_AT).unwrap()
    }

    fn declaration(w: &World) -> Value {
        let att = w.music.attestation();
        sign(w, declaration_statement("audio", &music_service(ORIGIN), TRACK, w.music.st().revision, &attestation_digest(&att).unwrap(), &w.did, SIGNED_AT))
    }

    fn docs(w: &World, followed: bool) -> Documents {
        Documents { declarations: vec![declaration(w)], tombstones: vec![], followed: if followed { BTreeSet::from([w.did.clone()]) } else { BTreeSet::new() } }
    }

    fn engine<'a>(w: &'a World, transport: &'a FakeTransport, store: &'a PeerStore, session: &'a Session, seeder: &'a Seeder) -> Swarm<'a, FakeMusic, FakeTracker, FakeTransport> {
        Swarm { source: &w.music, cache: &w.cache, store, tracker: &w.tracker, transport, session, seeder }
    }

    fn clean(w: &World) {
        let _ = std::fs::remove_dir_all(&w.dir);
    }

    #[tokio::test]
    async fn both_settings_off_means_no_request_of_any_kind() {
        let w = world();
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let result = engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await;
        assert_eq!(result, Ok(None));
        assert!(w.music.st().requests.is_empty(), "not even Music is asked");
        assert!(w.tracker.calls().is_empty(), "the Media Tracker is never contacted");
        assert!(t.served.lock().unwrap().is_empty());
        assert_eq!(w.cache.tracker_connect("swarm/peers"), Err("p2p_disabled"));
        assert!(w.cache.net_log().iter().all(|u| !u.contains("swarm")));
        // 保守も同じ。
        let report = engine(&w, &t, &store, &session, &seeder).maintain(&docs(&w, true), now()).await;
        assert_eq!(report, MaintainReport::default());
        assert!(w.tracker.calls().is_empty());
        clean(&w);
    }

    #[tokio::test]
    async fn receive_admitted_track_from_peer_verifies_stores_and_never_touches_http_audio() {
        let w = world();
        settings(&w, true, false);
        *w.tracker.peers.lock().unwrap() = vec!["peer-a".into()];
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let bytes = engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert_eq!(bytes, w.music.audio);
        assert_eq!(w.music.count("/audio"), 0, "all three pieces came from the peer");
        assert_eq!(t.served.lock().unwrap().len(), 3);
        assert_eq!(w.tracker.calls(), vec!["peers".to_string()], "receive-only: no announce");
        assert_eq!(*t.relay_flags.lock().unwrap(), vec![true, true, true], "relay-only default is honoured");
        // 別置きの写しに入り、Personal Node の保管先の artifacts には何も作らない。
        assert!(store.tracks().len() == 1 && w.dir.join("media-cache").join("peer").exists());
        assert!(!w.dir.join("artifacts").exists());
        clean(&w);
    }

    #[tokio::test]
    async fn relay_only_off_is_passed_to_the_transport() {
        let w = world();
        w.cache.set_settings(MediaP2pSettings { receive_from_peers: true, relay_only: false, ..Default::default() }).unwrap();
        *w.tracker.peers.lock().unwrap() = vec!["peer-a".into()];
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert!(t.relay_flags.lock().unwrap().iter().all(|r| !r));
        clean(&w);
    }

    #[tokio::test]
    async fn refused_tracks_are_not_swarmed_and_make_no_tracker_call() {
        for (name, followed, mutate) in [("not followed", false, 0), ("author tombstone", true, 1), ("no declaration", true, 2)] {
            let w = world();
            settings(&w, true, true);
            let t = FakeTransport::new(&w.music.audio, true);
            let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
            let mut d = docs(&w, followed);
            match mutate {
                1 => {
                    let declared = verify_declaration(&d.declarations[0]).unwrap();
                    d.tombstones.push(sign(&w, tombstone_statement(&declared, &w.did, SIGNED_AT)));
                }
                2 => d.declarations.clear(),
                _ => {}
            }
            let result = engine(&w, &t, &store, &session, &seeder).play(&d, ORIGIN, ORIGIN, TRACK, now()).await;
            assert_eq!(result, Ok(None), "{name}");
            assert_eq!(w.music.count("/audio"), 0, "{name}: no audio bytes fetched");
            assert!(w.tracker.calls().is_empty(), "{name}");
            assert!(store.tracks().is_empty(), "{name}");
            clean(&w);
        }
    }

    #[tokio::test]
    async fn music_tombstone_refuses_and_a_mismatched_piece_is_discarded_and_the_peer_dropped() {
        let w = world();
        settings(&w, true, false);
        *w.tracker.peers.lock().unwrap() = vec!["liar".into(), "honest".into()];
        let t = FakeTransport::new(&w.music.audio, true);
        t.set("liar", "corrupt");
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let bytes = engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert_eq!(bytes, w.music.audio, "the corrupt piece never reached the file");
        let served = t.served.lock().unwrap().clone();
        assert_eq!(served.iter().filter(|(p, _)| p == "liar").count(), 1, "the liar is asked once and then not used again");
        assert_eq!(served.iter().filter(|(p, _)| p == "honest").count(), 3);
        assert_eq!(*t.dropped.lock().unwrap(), vec!["liar".to_string()], "the transport is told to close the liar's connection");
        // Music の tombstone を購読表に入れると、同じ曲は通らなくなる。
        let keys = w.cache.keyset(ORIGIN).unwrap();
        let tomb = verify_tombstone(&keys, &tombstone(3, false, "hidden", &signing_key(1)), now()).unwrap();
        w.cache.apply_tombstone(&tomb, now()).unwrap();
        let again = engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await;
        assert_eq!(again, Ok(None));
        assert!(store.tracks().is_empty(), "Music tombstone deleted the stored copy");
        clean(&w);
    }

    #[tokio::test]
    async fn missing_pieces_fall_back_to_http_and_are_verified_there_too() {
        let w = world();
        settings(&w, true, false);
        *w.tracker.peers.lock().unwrap() = vec!["silent".into()];
        let t = FakeTransport::new(&w.music.audio, true);
        t.set("silent", "silent");
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let bytes = engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert_eq!(bytes, w.music.audio);
        assert_eq!(w.music.count("/audio"), 3, "every piece fell back to the Music Worker Range");
        // HTTP 側が壊れた断片を返しても受け入れない。
        let w2 = world();
        settings(&w2, true, false);
        w2.music.st().corrupt_range = true;
        let t2 = FakeTransport::new(&w2.music.audio, false);
        let (store2, session2, seeder2) = (PeerStore::new(&w2.cache), Session::default(), Seeder::default());
        let failed = engine(&w2, &t2, &store2, &session2, &seeder2).play(&docs(&w2, true), ORIGIN, ORIGIN, TRACK, now()).await;
        assert_eq!(failed, Err(MediaError::Unavailable("media_piece_rejected")));
        clean(&w);
        clean(&w2);
    }

    #[tokio::test]
    async fn seeding_announces_only_admitted_complete_tracks_with_a_random_per_session_peer_id() {
        let w = world();
        settings(&w, false, true);
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let d = docs(&w, true);
        engine(&w, &t, &store, &session, &seeder).play(&d, ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        let calls = w.tracker.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let swarm = swarm_id(&w.music.attestation()).unwrap();
        let peer = session.peer_id(&swarm);
        assert_eq!(calls[0], format!("announce:{swarm}:{peer}"));
        assert_eq!(peer.len(), 32);
        assert!(!calls[0].contains(TRACK) && !calls[0].contains(&w.did) && !calls[0].contains("127.0.0.1"), "swarm carries no track id, author or origin");
        assert_ne!(Session::default().peer_id(&swarm), peer, "a new app session gets a new peer id");
        assert_ne!(session.peer_id("other-swarm"), peer, "another swarm gets another peer id");
        assert_eq!(seeder.count(), 1);
        // 相手の要求に答える。告知していない群れには答えない。
        assert_eq!(seeder.serve(&w.cache, &store, &swarm, 1).unwrap(), w.music.pieces()[1]);
        assert_eq!(seeder.serve(&w.cache, &store, "nope", 0), Err("missing"));
        // 再度の再生・保守では二重に告知しない。
        engine(&w, &t, &store, &session, &seeder).maintain(&d, now()).await;
        assert_eq!(w.tracker.calls().iter().filter(|c| c.starts_with("announce")).count(), 1);
        // 受け取りだけの設定、または運べない状態では告知しない。
        let w2 = world();
        settings(&w2, true, false);
        let t2 = FakeTransport::new(&w2.music.audio, true);
        let (s2, se2, sd2) = (PeerStore::new(&w2.cache), Session::default(), Seeder::default());
        engine(&w2, &t2, &s2, &se2, &sd2).play(&docs(&w2, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert!(w2.tracker.calls().iter().all(|c| !c.starts_with("announce")));
        let w3 = world();
        settings(&w3, false, true);
        let t3 = FakeTransport::new(&w3.music.audio, false);
        let (s3, se3, sd3) = (PeerStore::new(&w3.cache), Session::default(), Seeder::default());
        engine(&w3, &t3, &s3, &se3, &sd3).play(&docs(&w3, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert!(w3.tracker.calls().is_empty(), "unwired transport: the tracker is left alone");
        clean(&w);
        clean(&w2);
        clean(&w3);
    }

    #[tokio::test]
    async fn deferred_play_announces_wait_and_leave_in_one_batch_after_a_revocation_check() {
        let w = world();
        settings(&w, false, true);
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        seeder.set_defer(true);
        let d = docs(&w, true);
        engine(&w, &t, &store, &session, &seeder).play(&d, ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        assert!(w.tracker.calls().iter().all(|c| !c.starts_with("announce")), "nothing is sent while the announce is deferred");
        assert!(seeder.has_pending() && seeder.count() == 0);
        engine(&w, &t, &store, &session, &seeder).flush_pending().await;
        assert_eq!(w.tracker.calls().iter().filter(|c| c.starts_with("announce")).count(), 1, "one announce for the queued track");
        assert!(!seeder.has_pending() && seeder.count() == 1);
        // 失効した曲は待たせたままでも出さない。
        let w2 = world();
        settings(&w2, false, true);
        let t2 = FakeTransport::new(&w2.music.audio, true);
        let (s2, se2, sd2) = (PeerStore::new(&w2.cache), Session::default(), Seeder::default());
        sd2.set_defer(true);
        let d2 = docs(&w2, true);
        engine(&w2, &t2, &s2, &se2, &sd2).play(&d2, ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        s2.delete(ORIGIN, TRACK).unwrap();
        engine(&w2, &t2, &s2, &se2, &sd2).flush_pending().await;
        assert!(w2.tracker.calls().iter().all(|c| !c.starts_with("announce")), "a track that left the store is not announced");
        // 閉じるときは待たせた分も捨てる。
        sd2.queue(PendingAnnounce { origin: ORIGIN.into(), swarm: "s".into(), track_id: TRACK.into(), revision: 3, digest: "d".into(), manifest: json!({}) });
        sd2.drain();
        assert!(!sd2.has_pending());
        clean(&w);
        clean(&w2);
    }

    #[tokio::test]
    async fn music_unpublish_or_410_deletes_the_cache_and_stops_seeding() {
        for status in [404u16, 410] {
            let w = world();
            settings(&w, false, true);
            let t = FakeTransport::new(&w.music.audio, true);
            let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
            let d = docs(&w, true);
            engine(&w, &t, &store, &session, &seeder).play(&d, ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
            assert_eq!((store.tracks().len(), seeder.count()), (1, 1));
            if status == 410 {
                let tomb = tombstone(3, false, "unpublished", &signing_key(1));
                w.music.st().tombstones.push(tomb);
            }
            w.music.st().status = status;
            let report = engine(&w, &t, &store, &session, &seeder).maintain(&d, now()).await;
            assert!(report.dropped >= 1, "{status}: {report:?}");
            assert!(store.tracks().is_empty(), "{status}: cached pieces deleted");
            assert_eq!(seeder.count(), 0, "{status}: no longer announced");
            assert!(w.tracker.calls().iter().any(|c| c.starts_with("withdraw")), "{status}: tracker told to withdraw");
            assert!(!w.dir.join("media-cache").join("peer").join(origin_key(ORIGIN)).join(TRACK).exists());
            assert_eq!(seeder.serve(&w.cache, &store, &swarm_id(&w.music.attestation()).unwrap(), 0), Err("missing"));
            clean(&w);
        }
    }

    #[tokio::test]
    async fn a_copy_that_cannot_be_revalidated_within_the_manifest_lifetime_is_deleted() {
        let w = world();
        settings(&w, false, true);
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let d = docs(&w, true);
        engine(&w, &t, &store, &session, &seeder).play(&d, ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        w.music.st().status = 503;
        // 1 hour later: stop announcing, keep the copy (still inside the 6 hour lifetime).
        let report = engine(&w, &t, &store, &session, &seeder).maintain(&d, now() + chrono::Duration::hours(1)).await;
        assert_eq!((report.unreachable, report.dropped), (1, 0));
        assert_eq!((store.tracks().len(), seeder.count()), (1, 0));
        // 7 hours after the last good check: deleted.
        let report = engine(&w, &t, &store, &session, &seeder).maintain(&d, now() + chrono::Duration::hours(7)).await;
        assert_eq!(report.dropped, 1, "{report:?}");
        assert!(store.tracks().is_empty());
        assert!(!w.dir.join("media-cache").join("peer").join(origin_key(ORIGIN)).join(TRACK).exists());
        clean(&w);
    }

    #[tokio::test]
    async fn author_tombstone_deletes_and_unfollowing_only_stops_announcing() {
        let w = world();
        settings(&w, false, true);
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let mut d = docs(&w, true);
        engine(&w, &t, &store, &session, &seeder).play(&d, ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        // フォローを外した: 告知をやめるが、写しは残す。
        let unfollowed = Documents { followed: BTreeSet::new(), ..d.clone() };
        engine(&w, &t, &store, &session, &seeder).maintain(&unfollowed, now()).await;
        assert_eq!((store.tracks().len(), seeder.count()), (1, 0));
        // 作者が取り消した: 写しを消す。
        let declared = verify_declaration(&d.declarations[0]).unwrap();
        d.tombstones.push(sign(&w, tombstone_statement(&declared, &w.did, SIGNED_AT)));
        engine(&w, &t, &store, &session, &seeder).maintain(&d, now()).await;
        assert!(store.tracks().is_empty());
        clean(&w);
    }

    #[tokio::test]
    async fn shutdown_withdraws_everything_and_serving_stops_on_a_tombstone() {
        let w = world();
        settings(&w, false, true);
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        engine(&w, &t, &store, &session, &seeder).play(&docs(&w, true), ORIGIN, ORIGIN, TRACK, now()).await.unwrap().unwrap();
        let swarm = swarm_id(&w.music.attestation()).unwrap();
        // 失効表に載れば、まだ告知中でも断片は出さない。
        let keys = w.cache.keyset(ORIGIN).unwrap();
        w.cache.apply_tombstone(&verify_tombstone(&keys, &tombstone(3, false, "hidden", &signing_key(1)), now()).unwrap(), now()).unwrap();
        assert_eq!(seeder.serve(&w.cache, &store, &swarm, 0), Err("revoked"));
        seeder.shutdown(&w.cache, &w.tracker).await;
        assert_eq!(seeder.count(), 0);
        assert!(w.tracker.calls().last().unwrap().starts_with("withdraw"));
        clean(&w);
    }

    #[tokio::test]
    async fn other_origins_need_permission_and_youtube_ids_are_refused() {
        let w = world();
        settings(&w, true, true);
        let t = FakeTransport::new(&w.music.audio, true);
        let (store, session, seeder) = (PeerStore::new(&w.cache), Session::default(), Seeder::default());
        let e = engine(&w, &t, &store, &session, &seeder);
        assert_eq!(e.play(&docs(&w, true), "https://hub.jkamma.com", ORIGIN, TRACK, now()).await, Ok(None));
        assert!(w.music.st().requests.is_empty());
        assert_eq!(e.play(&docs(&w, true), ORIGIN, ORIGIN, "dQw4w9WgXcQ", now()).await, Err(MediaError::Refused("media_track_id")));
        assert!(w.music.st().requests.is_empty() && w.tracker.calls().is_empty());
        clean(&w);
    }

    #[test]
    fn clear_all_also_removes_the_peer_copies_and_tracker_body_has_no_identity() {
        let w = world();
        let store = PeerStore::new(&w.cache);
        let raw = w.music.attestation();
        let att: Attestation = serde_json::from_value(raw.clone()).unwrap();
        store.begin(ORIGIN, &raw, &att, now()).unwrap();
        store.put_piece(ORIGIN, &att, 0, w.music.pieces()[0]).unwrap();
        assert_eq!(store.put_piece(ORIGIN, &att, 1, b"wrong"), Err("piece_rejected"));
        assert!(store.usage_bytes() > 0);
        w.cache.clear_all().unwrap();
        assert!(store.tracks().is_empty());
        let body = tracker_body("s", "p").to_string();
        assert!(!body.contains("ip") && !body.contains("sdp") && !body.contains("profile") && !body.contains("trackId"));
        clean(&w);
    }
}
