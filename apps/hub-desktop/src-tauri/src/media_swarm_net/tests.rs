use super::*;
use crate::media_manifest::testkit::*;
use crate::media_manifest::{Attestation, CHUNK_SIZE};
use crate::media_swarm::Announced;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SWARM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PEER_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PEER_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OWN: &str = "cccccccccccccccccccccccccccccccc";
const FP: &str = "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99";

fn sdp_with(extra: &str) -> String {
    format!("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=fingerprint:sha-256 {FP}\r\na=setup:actpass\r\na=mid:0\r\na=sctp-port:5000\r\n{extra}")
}
fn good_sdp() -> String {
    sdp_with("")
}

// ---- SDP と中継の検査 ----

#[test]
fn sdp_accepts_one_application_section_with_one_sha256_fingerprint() {
    assert_eq!(check_sdp(&good_sdp()).unwrap(), FP);
    assert!(check_sdp(&good_sdp().replace(FP, &FP.to_lowercase())).is_ok(), "case of the hex digits does not matter");
}

#[test]
fn sdp_over_48000_chars_is_refused_and_exactly_48000_is_not() {
    let base = good_sdp();
    let pad = |n: usize| format!("{base}a=x:{}\r\n", "y".repeat(n - base.len() - 4 - 2));
    assert_eq!(pad(48_000).chars().count(), 48_000);
    assert!(check_sdp(&pad(48_000)).is_ok());
    assert_eq!(check_sdp(&pad(48_001)), Err("sdp_too_large"));
}

#[test]
fn sdp_with_audio_or_video_or_any_non_application_section_is_refused() {
    for m in ["m=audio 9 UDP/TLS/RTP/SAVPF 111", "m=video 9 UDP/TLS/RTP/SAVPF 96", "m=text 9 RTP/AVP 1"] {
        assert_eq!(check_sdp(&sdp_with(&format!("{m}\r\n"))), Err("sdp_media_section"), "{m}");
    }
    assert_eq!(check_sdp("v=0\r\na=fingerprint:sha-256 ".to_owned().as_str()), Err("sdp_fingerprint"));
    assert_eq!(check_sdp(&format!("v=0\r\na=fingerprint:sha-256 {FP}\r\n")), Err("sdp_media_section"), "no section at all");
}

#[test]
fn sdp_needs_exactly_one_sha256_fingerprint() {
    let other = FP.replace("AA:BB", "11:22");
    assert_eq!(check_sdp(&sdp_with(&format!("a=fingerprint:sha-256 {other}\r\n"))), Err("sdp_fingerprint"), "two different fingerprints");
    assert!(check_sdp(&sdp_with(&format!("a=fingerprint:sha-256 {FP}\r\n"))).is_ok(), "the same one twice is still one");
    assert_eq!(check_sdp(&good_sdp().replace("sha-256", "sha-1")), Err("sdp_fingerprint"));
    assert_eq!(check_sdp(&good_sdp().replace(&format!("a=fingerprint:sha-256 {FP}\r\n"), "")), Err("sdp_fingerprint"));
    assert_eq!(check_sdp(&good_sdp().replace("AA:BB", "ZZ:BB")), Err("sdp_fingerprint"));
}

#[test]
fn relay_only_without_turn_is_refused_instead_of_falling_back_to_direct() {
    let stun = vec![json!({"urls": "stun:stun.example.org:3478"})];
    assert_eq!(check_ice(&stun, true), Err("relay_unavailable"));
    assert_eq!(check_ice(&[], true), Err("relay_unavailable"));
    assert!(check_ice(&stun, false).is_ok());
    let turn = vec![json!({"urls": ["turn:turn.example.org:3478?transport=udp", "turns:turn.example.org:443?transport=tcp"], "username": "u", "credential": "c"})];
    assert_eq!(check_ice(&turn, true).unwrap().len(), 1);
    assert_eq!(check_ice(&[json!({"urls": "turn:turn.example.org"})], true), Err("ice_invalid"), "turn needs credentials");
    assert_eq!(check_ice(&[json!({"urls": "https://evil.example/", "username": "u", "credential": "c"})], false), Err("ice_invalid"));
}

#[test]
fn upload_limiter_spaces_pieces_to_the_configured_rate() {
    let mut limiter = Limiter::new(512);
    let t0 = Instant::now();
    assert_eq!(limiter.reserve(t0, 524_288), Duration::ZERO, "the first piece goes at once");
    assert_eq!(limiter.reserve(t0, 524_288), Duration::from_secs(1), "512 KiB at 512 KiB/s: the second waits one second");
    assert_eq!(limiter.reserve(t0, 524_288), Duration::from_secs(2));
    assert_eq!(limiter.reserve(t0 + Duration::from_secs(10), 1024), Duration::ZERO, "an idle link is not penalised");
    let mut slow = Limiter::new(1); // 下限 128 KiB/s に切り上がる
    slow.reserve(t0, 131_072);
    assert_eq!(slow.reserve(t0, 1), Duration::from_secs(1));
    let mut fast = Limiter::new(1_000_000); // 上限 8 MiB/s
    fast.reserve(t0, 8 * 1024 * 1024);
    assert_eq!(fast.reserve(t0, 1), Duration::from_secs(1));
}

#[test]
fn peer_ids_are_random_per_track_and_per_session_and_never_derived() {
    let (a, b) = (crate::media_swarm::Session::default(), crate::media_swarm::Session::default());
    let id = a.peer_id(SWARM);
    assert!(peer_id_ok(&id));
    assert_eq!(a.peer_id(SWARM), id, "stable inside one launch");
    assert_ne!(a.peer_id("other"), id, "another track gets another id");
    assert_ne!(b.peer_id(SWARM), id, "another launch gets another id");
}

// ---- 橋 ----

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<(String, Value)>>>);
impl Events {
    fn all(&self, name: &str) -> Vec<Value> {
        self.0.lock().unwrap().iter().filter(|(n, _)| n == name).map(|(_, v)| v.clone()).collect()
    }
    async fn wait(&self, name: &str) -> Value {
        for _ in 0..400 {
            if let Some(v) = self.all(name).into_iter().next() {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no {name} event");
    }
    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}
impl Emitter for Events {
    fn emit(&self, event: &str, payload: Value) -> bool {
        self.0.lock().unwrap().push((event.to_owned(), payload));
        true
    }
}

#[derive(Clone)]
struct FakeNet {
    ice: Arc<Mutex<Vec<Value>>>,
    ice_calls: Arc<AtomicU64>,
    signals: Arc<Mutex<Vec<(String, String, String, String, String)>>>,
    ice_down: Arc<std::sync::atomic::AtomicBool>,
}
impl FakeNet {
    fn new(with_turn: bool) -> Self {
        let mut ice = vec![json!({"urls": "stun:stun.example.org:3478"})];
        if with_turn {
            ice.push(json!({"urls": "turn:turn.example.org:3478", "username": "u", "credential": "c"}));
        }
        Self { ice: Arc::new(Mutex::new(ice)), ice_calls: Arc::new(AtomicU64::new(0)), signals: Arc::new(Mutex::new(Vec::new())), ice_down: Arc::default() }
    }
}
impl Net for FakeNet {
    async fn signal(&self, _origin: &str, swarm: &str, from: &str, to: &str, kind: &str, sdp: &str) -> Check<()> {
        self.signals.lock().unwrap().push((swarm.into(), from.into(), to.into(), kind.into(), sdp.into()));
        Ok(())
    }
    async fn ice(&self, _origin: &str) -> Check<Vec<Value>> {
        self.ice_calls.fetch_add(1, Ordering::SeqCst);
        if self.ice_down.load(Ordering::SeqCst) {
            return Err("tracker_status");
        }
        Ok(self.ice.lock().unwrap().clone())
    }
}

fn bridge(with_turn: bool, limits: Limits) -> (Arc<Bridge<Events, FakeNet>>, Events, FakeNet) {
    let (events, net) = (Events::default(), FakeNet::new(with_turn));
    let b = Arc::new(Bridge::new(events.clone(), net.clone(), limits));
    b.attach();
    (b, events, net)
}

fn spawn_fetch(b: &Arc<Bridge<Events, FakeNet>>, peer: &'static str, relay: bool, index: usize) -> tokio::task::JoinHandle<Check<Vec<u8>>> {
    let b = b.clone();
    tokio::spawn(async move {
        let key = SwarmKey { origin: ORIGIN, swarm: SWARM, track_id: TRACK, revision: 3, digest: "d" };
        b.fetch(peer, &key, index, relay).await
    })
}

#[tokio::test]
async fn fetch_runs_offer_ready_request_piece_with_relay_only_honoured() {
    let (b, events, net) = bridge(true, Limits::default());
    let task = spawn_fetch(&b, PEER_A, true, 2);
    let connect = events.wait("media-swarm:connect").await;
    assert_eq!(connect["role"], "offer");
    assert_eq!(connect["relayOnly"], true, "relay-only reaches the window, which sets iceTransportPolicy 'relay'");
    assert_eq!(connect["swarm"], SWARM);
    assert_eq!(connect["revision"], 3);
    assert!(connect["iceServers"].as_array().unwrap().iter().any(|s| s["urls"].to_string().contains("turn:")));
    let conn = connect["conn"].as_str().unwrap().to_owned();
    // 窓の offer は検査してから群れの Worker へ。from は自分の peer ID、to は相手。
    b.signal_out(&conn, "offer", &good_sdp()).await.unwrap();
    let sent = net.signals.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].2.as_str(), sent[0].3.as_str()), (SWARM, PEER_A, "offer"));
    assert_eq!(sent[0].1, session().peer_id(SWARM));
    // 相手の answer は検査して窓へ渡す。
    b.on_message(seeder(), ORIGIN, json!({"v":1,"type":"signal","swarm":SWARM,"kind":"answer","from":PEER_A,"sdp":good_sdp()})).await;
    assert_eq!(events.wait("media-swarm:signal").await["conn"], conn.as_str());
    b.ready(&conn).unwrap();
    let request = events.wait("media-swarm:request").await;
    assert_eq!(request["index"], 2);
    b.piece_in(&conn, request["rid"].as_u64().unwrap(), vec![7u8; 100]).unwrap();
    assert_eq!(task.await.unwrap(), Ok(vec![7u8; 100]));
}

#[tokio::test]
async fn relay_only_without_turn_never_emits_a_connection() {
    let (b, events, _net) = bridge(false, Limits::default());
    assert_eq!(spawn_fetch(&b, PEER_A, true, 0).await.unwrap(), Err("relay_unavailable"));
    assert!(events.all("media-swarm:connect").is_empty());
    assert_eq!(b.link_count(), 0);
}

#[tokio::test]
async fn direct_mode_connects_without_turn_credentials_when_the_ice_route_is_down() {
    let (b, events, net) = bridge(true, Limits::default());
    net.ice_down.store(true, Ordering::SeqCst);
    let task = spawn_fetch(&b, PEER_A, false, 0);
    let connect = events.wait("media-swarm:connect").await;
    assert_eq!(connect["relayOnly"], false);
    assert_eq!(connect["iceServers"].as_array().unwrap().len(), 0, "direct connection with no relay servers");
    let conn = connect["conn"].as_str().unwrap().to_owned();
    b.close_link(&conn);
    assert!(task.await.unwrap().is_err());
}

#[tokio::test]
async fn relay_only_never_falls_back_to_direct_when_the_ice_route_is_down() {
    let (b, events, net) = bridge(true, Limits::default());
    net.ice_down.store(true, Ordering::SeqCst);
    assert_eq!(spawn_fetch(&b, PEER_A, true, 0).await.unwrap(), Err("tracker_status"));
    assert!(events.all("media-swarm:connect").is_empty());
    assert_eq!(b.link_count(), 0);
}

#[tokio::test]
async fn an_unattached_window_means_no_ice_request_and_no_event() {
    let (events, net) = (Events::default(), FakeNet::new(true));
    let b = Bridge::new(events.clone(), net.clone(), Limits::default());
    let key = SwarmKey { origin: ORIGIN, swarm: SWARM, track_id: TRACK, revision: 3, digest: "d" };
    assert_eq!(b.fetch(PEER_A, &key, 0, true).await, Err("transport_unwired"));
    assert_eq!(net.ice_calls.load(Ordering::SeqCst), 0);
    assert_eq!(events.count(), 0);
}

#[tokio::test]
async fn windows_signals_are_checked_before_they_leave() {
    let (b, events, net) = bridge(true, Limits::default());
    let task = spawn_fetch(&b, PEER_A, true, 0);
    let conn = events.wait("media-swarm:connect").await["conn"].as_str().unwrap().to_owned();
    assert_eq!(b.signal_out(&conn, "answer", &good_sdp()).await, Err("signal_unexpected"), "a fetching link may only send an offer");
    assert_eq!(b.signal_out(&conn, "offer", &sdp_with("m=audio 9 RTP/AVP 0\r\n")).await, Err("sdp_media_section"));
    assert!(net.signals.lock().unwrap().is_empty(), "nothing with an audio section reaches the Tracker");
    assert_eq!(task.await.unwrap(), Err("connect_failed"));
    assert_eq!(b.link_count(), 0);
}

#[tokio::test]
async fn a_mismatching_peer_is_dropped_and_its_pending_request_fails() {
    let (b, events, _net) = bridge(true, Limits::default());
    let task = spawn_fetch(&b, PEER_A, true, 0);
    let conn = events.wait("media-swarm:connect").await["conn"].as_str().unwrap().to_owned();
    b.signal_out(&conn, "offer", &good_sdp()).await.unwrap();
    b.ready(&conn).unwrap();
    events.wait("media-swarm:request").await;
    b.drop_peer(PEER_A, SWARM);
    assert_eq!(task.await.unwrap(), Err("closed"));
    assert_eq!(events.wait("media-swarm:close").await["conn"], conn.as_str());
    assert_eq!(b.link_count(), 0);
    // 窓が閉じた後に届く断片は使われない。
    assert_eq!(b.piece_in(&conn, 0, vec![1]), Err("unknown_link"));
}

#[tokio::test]
async fn oversized_piece_closes_the_link() {
    let (b, events, _net) = bridge(true, Limits::default());
    let task = spawn_fetch(&b, PEER_A, true, 0);
    let conn = events.wait("media-swarm:connect").await["conn"].as_str().unwrap().to_owned();
    b.ready(&conn).unwrap();
    events.wait("media-swarm:request").await;
    assert_eq!(b.piece_in(&conn, 0, vec![0; PIECE_BYTES_MAX + 1]), Err("piece_size"));
    assert_eq!(task.await.unwrap(), Err("closed"));
}

#[tokio::test]
async fn links_expire_by_lifetime_and_idle_time() {
    let limits = Limits { lifetime: Duration::from_secs(900), idle: Duration::from_secs(60), ..Limits::default() };
    let (b, events, _net) = bridge(true, limits);
    let task = spawn_fetch(&b, PEER_A, true, 0);
    let conn = events.wait("media-swarm:connect").await["conn"].as_str().unwrap().to_owned();
    b.ready(&conn).unwrap();
    let request = events.wait("media-swarm:request").await;
    b.piece_in(&conn, request["rid"].as_u64().unwrap(), vec![1]).unwrap();
    task.await.unwrap().unwrap();
    b.sweep(Instant::now() + Duration::from_secs(30));
    assert_eq!(b.link_count(), 1);
    b.sweep(Instant::now() + Duration::from_secs(61));
    assert_eq!(b.link_count(), 0, "60 s without traffic closes it");
    let task = spawn_fetch(&b, PEER_B, true, 0);
    let conn = events.wait("media-swarm:connect").await["conn"].as_str().unwrap().to_owned();
    let _ = (conn, task);
    b.sweep(Instant::now() + Duration::from_secs(901));
    assert_eq!(b.link_count(), 0, "15 minutes is the hard limit");
}

fn hold(seeder: &Seeder, own: &str) {
    seeder.hold(SWARM.to_owned(), Announced { origin: ORIGIN.to_owned(), track_id: TRACK.to_owned(), peer_id: own.to_owned(), revision: 3, digest: "d".to_owned() });
}
fn seed_settings(seed: bool, relay_only: bool, kib: u32) -> MediaP2pSettings {
    MediaP2pSettings { seed, relay_only, upload_kib_per_sec: kib, ..Default::default() }
}
fn offer(from: &str) -> Value {
    json!({"v":1,"type":"signal","swarm":SWARM,"kind":"offer","from":from,"sdp":good_sdp()})
}

#[tokio::test]
async fn offers_are_answered_only_for_announced_swarms_while_seeding() {
    let (b, events, net) = bridge(true, Limits::default());
    let held = Seeder::default();
    b.apply_policy(&seed_settings(true, true, 512));
    b.on_message(&held, ORIGIN, offer(PEER_A)).await;
    assert_eq!(events.count(), 0, "nothing announced: no answer");
    hold(&held, OWN);
    b.on_message(&held, "https://other.example", offer(PEER_A)).await;
    assert_eq!(events.count(), 0, "another origin's signal is not ours");
    b.apply_policy(&seed_settings(false, true, 512));
    b.on_message(&held, ORIGIN, offer(PEER_A)).await;
    assert_eq!(events.count(), 0, "seeding off: no answer");
    b.apply_policy(&seed_settings(true, true, 512));
    b.on_message(&held, ORIGIN, json!({"v":1,"type":"signal","swarm":SWARM,"kind":"offer","from":PEER_A,"sdp":sdp_with("m=video 9 RTP/AVP 0\r\n")})).await;
    assert_eq!(events.count(), 0, "an SDP with a video section is dropped");
    assert_eq!(net.ice_calls.load(Ordering::SeqCst), 0, "and nothing was asked of the Tracker");
    b.on_message(&held, ORIGIN, offer(PEER_A)).await;
    let connect = events.wait("media-swarm:connect").await;
    assert_eq!((connect["role"].as_str(), connect["relayOnly"].clone(), connect["revision"].clone()), (Some("answer"), json!(true), json!(3)));
    assert_eq!(connect["offer"], good_sdp().as_str());
    // 答えは Worker へ。from は告知に使った自分の peer ID。
    let conn = connect["conn"].as_str().unwrap();
    b.signal_out(conn, "answer", &good_sdp()).await.unwrap();
    let sent = net.signals.lock().unwrap().clone();
    assert_eq!((sent[0].1.as_str(), sent[0].2.as_str(), sent[0].3.as_str()), (OWN, PEER_A, "answer"));
}

#[tokio::test]
async fn concurrent_serving_connections_are_capped_and_turning_seeding_off_closes_them() {
    let (b, events, _net) = bridge(true, Limits::default());
    let held = Seeder::default();
    hold(&held, OWN);
    b.apply_policy(&seed_settings(true, true, 512));
    for i in 0..6 {
        b.on_message(&held, ORIGIN, offer(&format!("{i:032x}"))).await;
    }
    assert_eq!(events.all("media-swarm:connect").len(), MAX_SERVE_LINKS, "the fifth and sixth peers get no answer");
    assert_eq!(b.status().serving_links, MAX_SERVE_LINKS);
    b.apply_policy(&seed_settings(false, true, 512));
    assert_eq!(b.status().serving_links, 0);
    assert_eq!(events.all("media-swarm:close").len(), MAX_SERVE_LINKS);
}

#[tokio::test]
async fn offers_without_turn_are_ignored_when_relay_only() {
    let (b, events, _net) = bridge(false, Limits::default());
    let held = Seeder::default();
    hold(&held, OWN);
    b.apply_policy(&seed_settings(true, true, 512));
    b.on_message(&held, ORIGIN, offer(PEER_A)).await;
    assert_eq!(events.count(), 0);
}

struct Disk(PathBuf);
impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
use std::path::PathBuf;

/// 3断片ぶんの写しを持つ配る側（確認書の検証済み・完全な曲）。
fn seeded_store() -> (MediaCache, PeerStore, Seeder, Disk, Vec<Vec<u8>>) {
    let dir = std::env::temp_dir().join(format!("hub-swarm-net-{}", uuid::Uuid::new_v4()));
    let cache = MediaCache::open_with_log(&dir.to_string_lossy(), Arc::new(Mutex::new(Vec::new()))).unwrap();
    let audio: Vec<u8> = (0..(2 * CHUNK_SIZE as usize + 99)).map(|i| ((i * 13 + 5) & 0xff) as u8).collect();
    let pieces: Vec<&[u8]> = audio.chunks(CHUNK_SIZE as usize).collect();
    let raw = attestation(TRACK, 3, &pieces, &signing_key(1));
    let att: Attestation = serde_json::from_value(raw.clone()).unwrap();
    let store = PeerStore::new(&cache);
    store.begin(ORIGIN, &raw, &att, chrono::Utc::now()).unwrap();
    for (i, piece) in pieces.iter().enumerate() {
        store.put_piece(ORIGIN, &att, i, piece).unwrap();
    }
    let owned = pieces.iter().map(|p| p.to_vec()).collect();
    (cache, store, Seeder::default(), Disk(dir), owned)
}

#[tokio::test]
async fn serve_calls_seeder_counts_sent_bytes_and_refuses_unknown_pieces() {
    let (cache, store, seeder, _disk, pieces) = seeded_store();
    let (b, events, _net) = bridge(true, Limits::default());
    hold(&seeder, OWN);
    b.apply_policy(&seed_settings(true, true, 8192));
    b.on_message(&seeder, ORIGIN, offer(PEER_A)).await;
    let conn = events.wait("media-swarm:connect").await["conn"].as_str().unwrap().to_owned();
    assert_eq!(b.serve(&cache, &store, &seeder, &conn, 0).await, Err("missing"), "not served before the link is ready");
    b.ready(&conn).unwrap();
    assert_eq!(b.serve(&cache, &store, &seeder, &conn, 1).await.unwrap(), pieces[1]);
    assert_eq!(b.serve(&cache, &store, &seeder, &conn, 9).await, Err("missing"));
    assert_eq!(b.serve(&cache, &store, &seeder, "nope", 0).await, Err("missing"));
    assert_eq!(b.status().sent_bytes, pieces[1].len() as u64);
    b.apply_policy(&seed_settings(false, true, 8192));
    assert_eq!(b.serve(&cache, &store, &seeder, &conn, 1).await, Err("missing"), "no serving once seeding is off");
}

#[tokio::test]
async fn shutdown_closes_every_link() {
    let (b, events, _net) = bridge(true, Limits::default());
    let task = spawn_fetch(&b, PEER_A, true, 0);
    events.wait("media-swarm:connect").await;
    b.shutdown_all();
    assert_eq!(task.await.unwrap(), Err("connect_failed"));
    assert_eq!(b.link_count(), 0);
    assert_eq!(events.all("media-swarm:close").len(), 1);
    b.detach();
    assert!(!b.is_attached());
}

// ---- 群れの Worker への通信 ----

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// 1回の応答ごとに (状態, 本文) を順に返す HTTP サーバー。本文は記録する。
async fn http_server(replies: Vec<(u16, Value)>) -> (String, Seen, ()) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let serve_listener = listener;
    let log = seen.clone();
    let queue = Arc::new(Mutex::new(replies));
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = serve_listener.accept().await else { break };
            let (log, queue) = (log.clone(), queue.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, length) = loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                        break (pos + 4, length);
                    }
                };
                while buf.len() < head_end + length {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let request_line = String::from_utf8_lossy(&buf).lines().next().unwrap_or("").to_owned();
                let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
                log.lock().unwrap().push((request_line, body));
                let (status, reply) = {
                    let mut q = queue.lock().unwrap();
                    if q.len() > 1 { q.remove(0) } else { q.first().cloned().unwrap_or((200, json!({}))) }
                };
                let text = reply.to_string();
                let extra = if status == 302 { "Location: http://127.0.0.1:1/\r\n" } else if status == 429 { "Retry-After: 1\r\n" } else { "" };
                let _ = stream.write_all(format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len()).as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), seen, ())
}

struct Cached {
    cache: Arc<MediaCache>,
    _disk: Disk,
}
fn gated(receive: bool, seed: bool) -> (Cached, Gate) {
    let dir = std::env::temp_dir().join(format!("hub-swarm-gate-{}", uuid::Uuid::new_v4()));
    let cache = Arc::new(MediaCache::open_with_log(&dir.to_string_lossy(), Arc::new(Mutex::new(Vec::new()))).unwrap());
    cache.set_settings(MediaP2pSettings { receive_from_peers: receive, seed, ..Default::default() }).unwrap();
    let for_gate = cache.clone();
    (Cached { cache, _disk: Disk(dir) }, Arc::new(move |url: &str| for_gate.tracker_connect(url)))
}
fn quiet_handler() -> Handler {
    Arc::new(|_, _| Box::pin(async {}))
}
fn key<'a>(origin: &'a str) -> SwarmKey<'a> {
    SwarmKey { origin, swarm: SWARM, track_id: TRACK, revision: 3, digest: "dd" }
}
fn keys_of(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

#[tokio::test]
async fn with_receive_and_seed_both_off_the_tracker_is_never_contacted() {
    let (origin, seen, _probe) = http_server(vec![(200, json!({"peers": []}))]).await;
    let (cached, gate) = gated(false, false);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    assert_eq!(tracker.peers(&key(&origin), OWN).await, Err("p2p_disabled"));
    assert_eq!(tracker.announce(&key(&origin), OWN, &json!({})).await, Err("p2p_disabled"));
    assert_eq!(tracker.withdraw(&origin, SWARM, OWN).await, Err("p2p_disabled"));
    assert_eq!(tracker.ensure_mailbox(&origin).await, Err("p2p_disabled"));
    assert_eq!(tracker.ice(&origin).await, Err("p2p_disabled"));
    assert!(seen.lock().unwrap().is_empty());
    assert!(cached.cache.net_log().is_empty(), "not even logged: nothing was attempted");
    // app 側の関門も同じ（置き場が未設定でも拒否）。
    assert_eq!(app_gate("http://x/swarm/api/v1/peers"), Err("p2p_disabled"));
}

#[tokio::test]
async fn http_calls_match_the_workers_contract_and_send_nothing_else() {
    let reply_ice = json!({"iceServers": [{"urls": "stun:s.example:3478"}], "ttl": 600});
    let peers = json!({"peers": [PEER_A, PEER_A, OWN, "zz", PEER_B]});
    let (origin, seen, _probe) = http_server(vec![(200, peers), (200, json!({"accepted": [SWARM], "rejected": [], "tombstones": []})), (200, json!({"ok": true})), (204, Value::Null), (200, reply_ice)]).await;
    let (_cached, gate) = gated(true, false);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    // peers の前に受信箱を開く（このサーバーは WebSocket を話さないので、開けなくても HTTP の形を見たい）。
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let list = tracker.peers(&key(&origin), OWN).await.unwrap();
    assert_eq!(list, vec![PEER_A.to_string(), PEER_B.to_string()], "dedup, no self, no malformed ids");
    let att = json!({"trackId": TRACK, "revision": 3});
    tracker.announce(&key(&origin), OWN, &att).await.unwrap();
    tracker.withdraw(&origin, SWARM, OWN).await.unwrap();
    tracker.signal(&origin, SWARM, OWN, PEER_A, "offer", &good_sdp()).await.unwrap();
    assert_eq!(tracker.ice(&origin).await.unwrap().len(), 1);
    let seen = seen.lock().unwrap().clone();
    let paths: Vec<&str> = seen.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(paths, ["POST /swarm/api/v1/peers HTTP/1.1", "POST /swarm/api/v1/announce HTTP/1.1", "POST /swarm/api/v1/withdraw HTTP/1.1", "POST /swarm/api/v1/signal HTTP/1.1", "POST /swarm/api/v1/ice HTTP/1.1"]);
    let mailbox = seen[0].1["mailboxId"].as_str().unwrap().to_owned();
    assert!(swarm_ok(&mailbox), "64 hex");
    assert_eq!(keys_of(&seen[0].1), ["mailboxId", "peerId", "swarm"]);
    assert_eq!(keys_of(&seen[1].1), ["items", "mailboxId"]);
    assert_eq!(keys_of(&seen[1].1["items"][0]), ["attestation", "peerId", "swarm"]);
    assert_eq!(seen[1].1["items"][0]["attestation"], att);
    assert_eq!(keys_of(&seen[2].1), ["mailboxId", "peerId", "swarm"]);
    assert_eq!(keys_of(&seen[3].1), ["from", "kind", "mailboxId", "sdp", "swarm", "to"]);
    assert_eq!(seen[3].1["from"], OWN);
    assert_eq!(seen[3].1["to"], PEER_A);
    assert_eq!(seen[4].1, json!({}));
}

#[tokio::test]
async fn announce_not_accepted_and_rate_limits_and_redirects_are_failures() {
    let (origin, _seen, _probe) = http_server(vec![(200, json!({"accepted": [], "rejected": [{"swarm": SWARM, "reason": "revoked"}], "tombstones": []})), (429, json!({})), (302, json!({}))]).await;
    let (_cached, gate) = gated(false, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    assert_eq!(tracker.announce(&key(&origin), OWN, &json!({})).await, Err("announce_rejected"));
    assert_eq!(tracker.withdraw(&origin, SWARM, OWN).await, Err("tracker_rate"));
    assert_eq!(tracker.withdraw(&origin, SWARM, OWN).await, Err("tracker_status"), "a redirect is not followed");
}

#[tokio::test]
async fn bodies_over_the_cap_are_not_sent_and_only_announce_may_exceed_16_kib() {
    let (origin, seen, _probe) = http_server(vec![]).await;
    let (_cached, gate) = gated(true, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let big = json!({"pad": "x".repeat(MAX_ANNOUNCE_BODY_BYTES)});
    assert_eq!(tracker.announce(&key(&origin), OWN, &big).await, Err("tracker_body_too_large"));
    assert!(seen.lock().unwrap().is_empty());
    // Other routes keep 16 KiB: the sdp check would refuse earlier, so post a raw oversize body.
    let over = json!({"pad": "x".repeat(MAX_BODY_BYTES)});
    assert_eq!(tracker.post(&origin, "peers", over).await, Err("tracker_body_too_large"));
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mailbox_uses_the_subprotocol_delivers_messages_and_closes_on_demand() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicU64::new(0));
    let protocol: Arc<Mutex<String>> = Arc::default();
    {
        let (accepted, protocol) = (accepted.clone(), protocol.clone());
        tokio::spawn(async move {
            use futures_util::SinkExt;
            use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
            use tokio_tungstenite::tungstenite::Message;
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                accepted.fetch_add(1, Ordering::SeqCst);
                let protocol = protocol.clone();
                tokio::spawn(async move {
                    let callback = |req: &Request, mut res: Response| {
                        let offered = req.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                        *protocol.lock().unwrap() = offered.clone();
                        res.headers_mut().insert("Sec-WebSocket-Protocol", offered.parse().unwrap());
                        Ok(res)
                    };
                    let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await else { return };
                    let _ = socket.send(Message::Text(json!({"v":1,"type":"signal","swarm":SWARM,"kind":"offer","from":PEER_A,"sdp":"x"}).to_string().into())).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
    }
    let (_cached, gate) = gated(true, false);
    let got: Seen = Arc::default();
    let sink = got.clone();
    let handler: Handler = Arc::new(move |origin, value| {
        let sink = sink.clone();
        Box::pin(async move { sink.lock().unwrap().push((origin, value)) })
    });
    let tracker = HttpTracker::new(gate, handler).unwrap();
    tracker.ensure_mailbox(&origin).await.unwrap();
    tracker.ensure_mailbox(&origin).await.unwrap();
    for _ in 0..400 {
        if !got.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "one socket per origin");
    let offered = protocol.lock().unwrap().clone();
    assert_eq!(offered, format!("hub-mailbox.v1.{}", tracker.mailbox_id));
    assert!(swarm_ok(&tracker.mailbox_id));
    let (from, value) = got.lock().unwrap()[0].clone();
    assert_eq!((from.as_str(), value["from"].as_str()), (origin.as_str(), Some(PEER_A)));
    assert!(tracker.mailbox_open(&origin));
    tracker.close_all();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!tracker.mailbox_open(&origin), "closing the app (or turning both settings off) closes the inbox");
}

// ---- live: against a running Media Tracker Worker (`npm run test:media-p2p-e2e` runs these; ignored otherwise) ----

fn live_env() -> (String, Value) {
    let origin = std::env::var("MEDIA_P2P_E2E_TRACKER").expect("MEDIA_P2P_E2E_TRACKER");
    let file = std::env::var("MEDIA_P2P_E2E_ATTESTATION").expect("MEDIA_P2P_E2E_ATTESTATION");
    (origin, serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap())
}

#[tokio::test]
#[ignore = "needs the live tracker from npm run test:media-p2p-e2e"]
async fn live_both_off_contacts_nothing() {
    let (origin, att) = live_env();
    let swarm = crate::media_swarm::swarm_id(&att).unwrap();
    let digest = crate::media_declaration::attestation_digest(&att).unwrap();
    let (_cached, gate) = gated(false, false);
    let tracker = HttpTracker::new(gate, quiet_handler()).unwrap();
    let k = SwarmKey { origin: &origin, swarm: &swarm, track_id: "t", revision: 1, digest: &digest };
    assert_eq!(tracker.peers(&k, PEER_A).await, Err("p2p_disabled"));
    assert_eq!(tracker.announce(&k, PEER_A, &att).await, Err("p2p_disabled"));
    assert_eq!(tracker.withdraw(&origin, &swarm, PEER_A).await, Err("p2p_disabled"));
    assert_eq!(Net::signal(&tracker, &origin, &swarm, PEER_A, PEER_B, "offer", &good_sdp()).await, Err("p2p_disabled"));
    assert_eq!(Net::ice(&tracker, &origin).await, Err("p2p_disabled"));
    assert_eq!(tracker.ensure_mailbox(&origin).await, Err("p2p_disabled"));
}

#[tokio::test]
#[ignore = "needs the live tracker from npm run test:media-p2p-e2e"]
async fn live_two_trackers_announce_discover_and_signal() {
    let (origin, att) = live_env();
    let swarm = crate::media_swarm::swarm_id(&att).unwrap();
    let digest = crate::media_declaration::attestation_digest(&att).unwrap();
    let k = SwarmKey { origin: &origin, swarm: &swarm, track_id: "t", revision: 1, digest: &digest };
    let inbox = |sink: &Seen| -> Handler {
        let sink = sink.clone();
        Arc::new(move |from, value| {
            let sink = sink.clone();
            Box::pin(async move { sink.lock().unwrap().push((from, value)) })
        })
    };
    let (seen_a, seen_b): (Seen, Seen) = (Arc::default(), Arc::default());
    let (_ca, gate_a) = gated(false, true);
    let (_cb, gate_b) = gated(true, false);
    let (seeder_t, fetcher_t) = (HttpTracker::new(gate_a, inbox(&seen_a)).unwrap(), HttpTracker::new(gate_b, inbox(&seen_b)).unwrap());
    // seeder announces the real Music attestation; the Worker verifies it against Music's key set
    seeder_t.announce(&k, PEER_A, &att).await.expect("announce accepted by the live tracker (swarm id and attestation as Rust builds them)");
    // fetcher discovers the seeder
    let found = fetcher_t.peers(&k, PEER_B).await.expect("peers");
    assert!(found.contains(&PEER_A.to_owned()), "{found:?}");
    assert!(!found.contains(&PEER_B.to_owned()), "a requester is never listed to itself");
    // offer travels fetcher -> tracker -> seeder's mailbox, answer travels back
    Net::signal(&fetcher_t, &origin, &swarm, PEER_B, PEER_A, "offer", &good_sdp()).await.expect("offer accepted");
    let wait = |seen: &Seen| {
        let seen = seen.clone();
        async move {
            for _ in 0..400 {
                if let Some(m) = seen.lock().unwrap().first().cloned() {
                    return m;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("nothing arrived in the mailbox");
        }
    };
    let (from, offer) = wait(&seen_a).await;
    assert_eq!(from, origin);
    assert_eq!((offer["type"].as_str(), offer["kind"].as_str(), offer["from"].as_str(), offer["swarm"].as_str()), (Some("signal"), Some("offer"), Some(PEER_B), Some(swarm.as_str())));
    assert_eq!(offer["sdp"].as_str(), Some(good_sdp().as_str()));
    Net::signal(&seeder_t, &origin, &swarm, PEER_A, PEER_B, "answer", &good_sdp()).await.expect("answer accepted");
    let (_, answer) = wait(&seen_b).await;
    assert_eq!((answer["kind"].as_str(), answer["from"].as_str()), (Some("answer"), Some(PEER_A)));
    // the live tracker here has no TURN key configured: /ice fails closed (the Bridge then still allows direct mode only)
    assert_eq!(Net::ice(&fetcher_t, &origin).await, Err("tracker_status"));
    seeder_t.withdraw(&origin, &swarm, PEER_A).await.expect("withdraw");
    assert!(!fetcher_t.peers(&k, PEER_B).await.unwrap().contains(&PEER_A.to_owned()), "withdrawn peers are not listed");
    seeder_t.close_all();
    fetcher_t.close_all();
}

#[tokio::test]
#[ignore = "needs the live tracker from npm run test:media-p2p-e2e"]
async fn live_many_tracks_announce_in_one_request_then_by_digest() {
    let origin = std::env::var("MEDIA_P2P_E2E_TRACKER").expect("MEDIA_P2P_E2E_TRACKER");
    let file = std::env::var("MEDIA_P2P_E2E_ATTESTATIONS").expect("MEDIA_P2P_E2E_ATTESTATIONS");
    let atts: Vec<Value> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert!(atts.len() > 6, "more tracks than the 6 announces per minute");
    let swarms: Vec<String> = atts.iter().map(|a| crate::media_swarm::swarm_id(a).unwrap()).collect();
    let digests: Vec<String> = atts.iter().map(|a| crate::media_declaration::attestation_digest(a).unwrap()).collect();
    let peers: Vec<String> = (0..atts.len()).map(peer_n).collect();
    let (_cached, gate) = gated(false, true);
    let tracker = HttpTracker::new(gate, quiet_handler()).unwrap();
    let items = items_of(&origin, &swarms, &peers, &atts, &digests);
    let first = tracker.announce_many(&items).await;
    assert!(first.iter().all(|r| r.is_ok()), "all {} announced by the live tracker: {first:?}", atts.len());
    let again = tracker.announce_many(&items).await;
    assert!(again.iter().all(|r| r.is_ok()), "the digest-only round is accepted: {again:?}");
    assert_eq!(tracker.verified.lock().unwrap().len(), atts.len());
    for (swarm, peer) in swarms.iter().zip(&peers) {
        tracker.withdraw(&origin, swarm, peer).await.expect("withdraw");
    }
    tracker.close_all();
}

// ---- 束ねた告知・要約での再告知・429 の再送 ----

fn swarm_n(i: usize) -> String {
    format!("{:064x}", i + 1)
}
fn peer_n(i: usize) -> String {
    format!("{:032x}", i + 1)
}
/// 約 9.5 KiB の確認書の代役（128 断片ぶんの文字列）。
fn fat_manifest(i: usize) -> Value {
    json!({"trackId": format!("track-{i}"), "revision": 1, "pieces": vec!["a".repeat(64); 128]})
}

fn items_of<'a>(origin: &'a str, swarms: &'a [String], peers: &'a [String], manifests: &'a [Value], digests: &'a [String]) -> Vec<AnnounceItem<'a>> {
    (0..swarms.len())
        .map(|i| AnnounceItem { key: SwarmKey { origin, swarm: &swarms[i], track_id: "t", revision: 1, digest: &digests[i] }, peer: peers[i].clone(), manifest: &manifests[i] })
        .collect()
}

#[tokio::test]
async fn fifty_announces_go_in_one_request_and_the_next_round_sends_digests_only() {
    let n = MAX_ANNOUNCE_ITEMS;
    let swarms: Vec<String> = (0..n).map(swarm_n).collect();
    let peers: Vec<String> = (0..n).map(peer_n).collect();
    let manifests: Vec<Value> = (0..n).map(fat_manifest).collect();
    let digests: Vec<String> = (0..n).map(|i| format!("{:064x}", i + 1000)).collect();
    let accepted = json!({"accepted": swarms, "rejected": [], "tombstones": []});
    let (origin, seen, _probe) = http_server(vec![(200, accepted)]).await;
    let (_cached, gate) = gated(false, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let items = items_of(&origin, &swarms, &peers, &manifests, &digests);
    let first = tracker.announce_many(&items).await;
    assert!(first.iter().all(|r| r.is_ok()), "{first:?}");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one request for fifty tracks");
        assert_eq!(seen[0].1["items"].as_array().unwrap().len(), n);
        assert!(seen[0].1["items"].as_array().unwrap().iter().all(|i| i.get("attestation").is_some() && i.get("digest").is_none()));
        assert!(serde_json::to_vec(&seen[0].1).unwrap().len() > MAX_BODY_BYTES, "over the old 16 KiB cap");
        assert!(serde_json::to_vec(&seen[0].1).unwrap().len() < MAX_ANNOUNCE_BODY_BYTES);
    }
    let second = tracker.announce_many(&items).await;
    assert!(second.iter().all(|r| r.is_ok()));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one request again");
    let body = serde_json::to_vec(&seen[1].1).unwrap();
    assert!(body.len() < MAX_BODY_BYTES, "digest round fits 16 KiB: {}", body.len());
    for (i, item) in seen[1].1["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(keys_of(item), ["digest", "peerId", "swarm"]);
        assert_eq!(item["digest"], digests[i]);
    }
}

#[tokio::test]
async fn more_than_fifty_tracks_are_split_into_requests_of_at_most_fifty() {
    let n = MAX_ANNOUNCE_ITEMS + 7;
    let swarms: Vec<String> = (0..n).map(swarm_n).collect();
    let peers: Vec<String> = (0..n).map(peer_n).collect();
    let manifests: Vec<Value> = (0..n).map(fat_manifest).collect();
    let digests: Vec<String> = (0..n).map(|i| format!("{:064x}", i + 1000)).collect();
    let (origin, seen, _probe) = http_server(vec![(200, json!({"accepted": swarms, "rejected": [], "tombstones": []}))]).await;
    let (_cached, gate) = gated(false, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let items = items_of(&origin, &swarms, &peers, &manifests, &digests);
    let out = tracker.announce_many(&items).await;
    assert!(out.iter().all(|r| r.is_ok()));
    let sizes: Vec<usize> = seen.lock().unwrap().iter().map(|(_, b)| b["items"].as_array().unwrap().len()).collect();
    assert_eq!(sizes, [MAX_ANNOUNCE_ITEMS, 7]);
}

#[tokio::test]
async fn a_digest_the_worker_no_longer_knows_is_resent_in_full_and_a_revoked_one_is_not() {
    let swarms: Vec<String> = (0..2).map(swarm_n).collect();
    let peers: Vec<String> = (0..2).map(peer_n).collect();
    let manifests: Vec<Value> = (0..2).map(fat_manifest).collect();
    let digests: Vec<String> = (0..2).map(|i| format!("{:064x}", i + 1000)).collect();
    let (origin, seen, _probe) = http_server(vec![
        (200, json!({"accepted": swarms, "rejected": []})),
        (200, json!({"accepted": [], "rejected": [{"swarm": swarms[0], "reason": "digest_unknown"}, {"swarm": swarms[1], "reason": "revoked"}]})),
        (200, json!({"accepted": [swarms[0]], "rejected": []})),
    ])
    .await;
    let (_cached, gate) = gated(false, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let items = items_of(&origin, &swarms, &peers, &manifests, &digests);
    assert!(tracker.announce_many(&items).await.iter().all(|r| r.is_ok()));
    let out = tracker.announce_many(&items).await;
    assert_eq!(out, vec![Ok(()), Err("announce_rejected")]);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen[1].1["items"][0].get("digest").is_some());
    assert_eq!(seen[2].1["items"].as_array().unwrap().len(), 1, "only the unknown digest is resent");
    assert!(seen[2].1["items"][0].get("attestation").is_some(), "in full this time");
}

#[tokio::test]
async fn a_429_on_announce_waits_for_retry_after_and_retries_instead_of_giving_up() {
    let swarms: Vec<String> = (0..3).map(swarm_n).collect();
    let peers: Vec<String> = (0..3).map(peer_n).collect();
    let manifests: Vec<Value> = (0..3).map(fat_manifest).collect();
    let digests: Vec<String> = (0..3).map(|i| format!("{:064x}", i + 1000)).collect();
    let (origin, seen, _probe) = http_server(vec![(429, json!({"error": "rate_limited"})), (200, json!({"accepted": swarms, "rejected": []}))]).await;
    let (_cached, gate) = gated(false, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let items = items_of(&origin, &swarms, &peers, &manifests, &digests);
    let started = Instant::now();
    let out = tracker.announce_many(&items).await;
    assert!(out.iter().all(|r| r.is_ok()), "{out:?}");
    assert!(started.elapsed() >= Duration::from_millis(900), "waited the 1 s Retry-After");
    assert_eq!(seen.lock().unwrap().len(), 2, "same batch sent again");
}

#[tokio::test]
async fn announce_gives_up_after_the_retry_budget() {
    let (origin, seen, _probe) = http_server(vec![(429, json!({}))]).await;
    let (_cached, gate) = gated(false, true);
    let tracker: &'static HttpTracker = Box::leak(Box::new(HttpTracker::new(gate, quiet_handler()).unwrap()));
    tracker.boxes.lock().unwrap().insert(origin.clone(), tokio::spawn(std::future::pending::<()>()));
    let manifests = [fat_manifest(0)];
    let (swarms, peers, digests) = ([swarm_n(0)], [peer_n(0)], ["d".to_owned()]);
    let items = items_of(&origin, &swarms, &peers, &manifests, &digests);
    let out = tracker.announce_many(&items).await;
    assert_eq!(out, vec![Err("tracker_rate")]);
    assert_eq!(seen.lock().unwrap().len(), 1 + RATE_RETRIES as usize);
}

#[test]
fn retry_after_is_parsed_clamped_and_defaults_to_one_window() {
    assert_eq!(retry_after_secs(Some("7")), 7);
    assert_eq!(retry_after_secs(Some(" 12 ")), 12);
    assert_eq!(retry_after_secs(Some("0")), 1);
    assert_eq!(retry_after_secs(Some("9999")), 70);
    assert_eq!(retry_after_secs(Some("soon")), 60);
    assert_eq!(retry_after_secs(None), 60);
}

// ---- 匿名モード（Tor の送信口は偽物。経路と pass を見る） ----

type TorSeen = Arc<Mutex<Vec<(Route, String, Vec<(String, String)>)>>>;

struct TorFake {
    seen: TorSeen,
    peers_status: Mutex<Vec<u16>>,
}

impl crate::tor_net::Sender for TorFake {
    fn send<'a>(&'a self, route: Route, req: WireRequest) -> crate::tor_net::BoxFut<'a, Check<crate::tor_net::WireReply>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push((route, req.url.clone(), req.headers.clone()));
            let reply = |status: u16, body: Value| Ok(crate::tor_net::WireReply { status, headers: vec![], body: body.to_string().into_bytes() });
            if req.url.ends_with("/anon-pass") {
                let sent: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                return if sent.get("solution").is_some() {
                    reply(200, json!({"pass": "p1.fake", "expiresAt": chrono::Utc::now().timestamp_millis() + 600_000}))
                } else {
                    reply(200, json!({"challenge": "c1.fake", "bits": 8}))
                };
            }
            let status = {
                let mut q = self.peers_status.lock().unwrap();
                if q.is_empty() { 200 } else { q.remove(0) }
            };
            reply(status, json!({"peers": [PEER_A]}))
        })
    }
}

fn anon_tracker(route: Route, statuses: Vec<u16>) -> (HttpTracker, TorSeen) {
    let seen: TorSeen = Arc::default();
    let sender = Arc::new(TorFake { seen: seen.clone(), peers_status: Mutex::new(statuses) });
    let gate: Gate = Arc::new(|_| Ok(()));
    (HttpTracker::with_route(gate, quiet_handler(), sender, Arc::new(move || route)).unwrap(), seen)
}

const TRACKER: &str = "https://tracker.example";

/// 受信箱は開いている体にする（Tor が無い試験では本物の WebSocket は開けない）。
fn open_mailbox(tracker: &HttpTracker) {
    tracker.boxes.lock().unwrap().insert(TRACKER.to_owned(), tokio::spawn(std::future::pending::<()>()));
}

#[tokio::test]
async fn anonymous_tracker_calls_use_only_the_tor_route_with_a_pass() {
    let (tracker, seen) = anon_tracker(Route::Tor, vec![]);
    open_mailbox(&tracker);
    assert_eq!(tracker.peers(&key(TRACKER), OWN).await.unwrap(), vec![PEER_A.to_string()]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "challenge, redemption, then the call");
    assert!(seen.iter().all(|(route, _, _)| *route == Route::Tor), "nothing goes over the clear wire");
    let peers = seen.last().unwrap();
    assert!(peers.1.ends_with("/swarm/api/v1/peers"));
    assert!(peers.2.iter().any(|(k, v)| k == crate::anon_pass::PASS_HEADER && v == "p1.fake"));
}

#[tokio::test]
async fn anonymous_tracker_renews_the_pass_once_on_401() {
    let (tracker, seen) = anon_tracker(Route::Tor, vec![401, 200]);
    open_mailbox(&tracker);
    assert!(tracker.peers(&key(TRACKER), OWN).await.is_ok());
    assert_eq!(seen.lock().unwrap().iter().filter(|(_, url, _)| url.ends_with("/anon-pass")).count(), 4, "two passes were taken");
    let (tracker, _) = anon_tracker(Route::Tor, vec![401, 401]);
    open_mailbox(&tracker);
    assert_eq!(tracker.peers(&key(TRACKER), OWN).await, Err("tracker_status"), "a second 401 is not retried again");
}

#[tokio::test]
async fn anonymous_tracker_never_announces_signals_or_asks_for_ice() {
    let (tracker, seen) = anon_tracker(Route::Tor, vec![]);
    assert_eq!(tracker.announce(&key(TRACKER), OWN, &json!({})).await, Err("anonymous_receive_only"));
    assert_eq!(tracker.signal(TRACKER, SWARM, OWN, PEER_A, "offer", &good_sdp()).await, Err("anonymous_mode"));
    assert_eq!(tracker.ice(TRACKER).await, Err("anonymous_mode"));
    assert!(seen.lock().unwrap().is_empty(), "not even a pass was fetched");
}

#[tokio::test]
async fn anonymous_mailbox_without_tor_opens_no_clear_connection() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicU64::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let (tracker, seen) = anon_tracker(Route::Tor, vec![]);
    assert_eq!(tracker.ensure_mailbox(TRACKER).await, Err("mailbox_unavailable"));
    assert!(seen.lock().unwrap().iter().all(|(route, _, _)| *route == Route::Tor));
    // 127.0.0.1 の待ち受けにも何も来ない（Tor が無いので止まる）。
    let (local, _) = anon_tracker(Route::Tor, vec![]);
    assert_eq!(local.ensure_mailbox(&format!("http://127.0.0.1:{port}")).await.err().is_some(), true);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn anonymous_bridge_does_not_open_webrtc_or_ask_for_ice() {
    let (b, events, net) = bridge(true, Limits::default());
    b.apply_policy(&MediaP2pSettings { anonymous: true, receive_from_peers: true, ..Default::default() });
    assert_eq!(spawn_fetch(&b, PEER_A, false, 0).await.unwrap(), Err("anonymous_mode"));
    assert!(events.all("media-swarm:connect").is_empty());
    assert_eq!(net.ice_calls.load(Ordering::SeqCst), 0);
    assert_eq!(b.link_count(), 0);
}

#[test]
fn anonymous_settings_never_keep_seed_on_and_the_cache_logs_the_route() {
    let (cached, _gate) = gated(true, false);
    cached.cache.set_settings(MediaP2pSettings { receive_from_peers: true, seed: true, anonymous: true, ..Default::default() }).unwrap();
    let saved = cached.cache.settings();
    assert!(saved.anonymous && !saved.seed, "stage 1 is receive-only");
    assert_eq!(cached.cache.route(), Route::Tor);
    cached.cache.tracker_connect("https://t.example/swarm/api/v1/peers").unwrap();
    cached.cache.set_settings(MediaP2pSettings { receive_from_peers: true, ..Default::default() }).unwrap();
    cached.cache.tracker_connect("https://t.example/swarm/api/v1/peers").unwrap();
    let routes: Vec<Route> = cached.cache.net_route_log().iter().map(|e| e.route).collect();
    assert_eq!(routes, [Route::Tor, Route::Clear]);
}
