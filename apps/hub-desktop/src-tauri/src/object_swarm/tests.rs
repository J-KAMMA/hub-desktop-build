use super::*;
use crate::media_cache::MediaP2pSettings;
use std::sync::atomic::AtomicUsize;

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<(String, Value)>>>);

impl Events {
    fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
    }
    fn first(&self, name: &str) -> Option<Value> {
        self.0.lock().unwrap().iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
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
    calls: Arc<AtomicUsize>,
    turn: bool,
}

impl FakeNet {
    fn new(turn: bool) -> Self {
        Self { calls: Arc::new(AtomicUsize::new(0)), turn }
    }
}

impl Net for FakeNet {
    async fn signal(&self, _: &str, _: &str, _: &str, _: &str, _: &str, _: &str) -> Check<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn ice(&self, _: &str) -> Check<Vec<Value>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(if self.turn { vec![json!({ "urls": ["turn:t.example:3478"], "username": "u", "credential": "c" })] } else { Vec::new() })
    }
}

const SWARM: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";
const PEER: &str = "0123456789abcdef0123456789abcdef";
const OFFER: &str = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n";

fn bridge(turn: bool, posts: bool, relay_only: bool) -> (Arc<ObjBridge<Events, FakeNet>>, Events, FakeNet) {
    let events = Events::default();
    let net = FakeNet::new(turn);
    let b = Arc::new(ObjBridge::new(events.clone(), net.clone()));
    b.attach();
    b.apply_policy(posts, relay_only, 8192);
    (b, events, net)
}

fn sample(n: usize) -> Bundle {
    Bundle { posts: (0..n).map(|i| json!({ "i": i })).collect(), tombs: Vec::new() }
}

#[tokio::test]
async fn with_the_setting_off_nothing_is_emitted_signalled_or_asked_for() {
    let (b, events, net) = bridge(true, false, true);
    assert_eq!(b.fetch_bundle("https://hub.example", PEER, SWARM).await, Err("p2p_disabled"));
    // 来た offer にも答えない（告知していなくても、設定がオフでも）。
    b.on_message(&|_| true, "https://hub.example", json!({ "type": "signal", "swarm": SWARM, "from": PEER, "kind": "offer", "sdp": OFFER })).await;
    assert!(events.names().is_empty());
    assert_eq!(net.calls.load(Ordering::SeqCst), 0);
    assert_eq!(b.link_count(), 0);
}

#[tokio::test]
async fn without_a_window_bridge_nothing_is_contacted() {
    let events = Events::default();
    let net = FakeNet::new(true);
    let b = ObjBridge::new(events.clone(), net.clone());
    b.apply_policy(true, true, 512);
    assert_eq!(b.fetch_bundle("https://hub.example", PEER, SWARM).await, Err("transport_unwired"));
    assert_eq!(net.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn relay_only_without_a_turn_server_never_falls_back_to_a_direct_connection() {
    let (b, events, _) = bridge(false, true, true);
    assert_eq!(b.fetch_bundle("https://hub.example", PEER, SWARM).await, Err("relay_unavailable"));
    assert!(events.names().is_empty());
}

#[tokio::test]
async fn a_fetch_runs_connect_ready_request_bundle_and_closes_the_link() {
    let (b, events, _) = bridge(true, true, true);
    let driver = {
        let (b, events) = (b.clone(), events.clone());
        tokio::spawn(async move {
            let connect = loop {
                if let Some(v) = events.first("object-swarm:connect") {
                    break v;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            assert_eq!((connect["role"].as_str(), connect["relayOnly"].as_bool(), connect["swarm"].as_str()), (Some("offer"), Some(true), Some(SWARM)));
            let conn = connect["conn"].as_str().unwrap().to_owned();
            b.ready(&conn).unwrap();
            let request = loop {
                if let Some(v) = events.first("object-swarm:request") {
                    break v;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            b.bundle_in(&conn, request["rid"].as_u64().unwrap(), sample(2)).unwrap();
        })
    };
    let got = b.fetch_bundle("https://hub.example", PEER, SWARM).await.expect("bundle");
    driver.await.unwrap();
    assert_eq!(got.posts.len(), 2);
    assert_eq!(b.link_count(), 0);
    assert!(events.names().contains(&"object-swarm:close".to_owned()));
}

#[tokio::test]
async fn an_oversized_bundle_closes_the_link_and_is_not_delivered() {
    let (b, events, _) = bridge(true, true, true);
    let waiter = {
        let b = b.clone();
        tokio::spawn(async move { b.fetch_bundle("https://hub.example", PEER, SWARM).await })
    };
    let connect = loop {
        if let Some(v) = events.first("object-swarm:connect") {
            break v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let conn = connect["conn"].as_str().unwrap().to_owned();
    b.ready(&conn).unwrap();
    let request = loop {
        if let Some(v) = events.first("object-swarm:request") {
            break v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(b.bundle_in(&conn, request["rid"].as_u64().unwrap(), sample(MAX_BUNDLE_DOCS + 1)), Err("bundle_size"));
    assert!(waiter.await.unwrap().is_err());
    assert_eq!(b.link_count(), 0);
}

#[tokio::test]
async fn offers_for_unannounced_swarms_are_ignored_and_announced_ones_get_a_serve_link() {
    let (b, events, _) = bridge(true, true, true);
    b.on_message(&|_| false, "https://hub.example", json!({ "type": "signal", "swarm": SWARM, "from": PEER, "kind": "offer", "sdp": OFFER })).await;
    assert!(events.names().is_empty());
    // 形の悪い SDP（映像の節）は受けない。
    b.on_message(&|_| true, "https://hub.example", json!({ "type": "signal", "swarm": SWARM, "from": PEER, "kind": "offer", "sdp": OFFER.replace("m=application", "m=video") })).await;
    assert!(events.names().is_empty());
    b.on_message(&|s| s == SWARM, "https://hub.example", json!({ "type": "signal", "swarm": SWARM, "from": PEER, "kind": "offer", "sdp": OFFER })).await;
    let connect = events.first("object-swarm:connect").expect("answer link");
    assert_eq!((connect["role"].as_str(), connect["offer"].as_str()), (Some("answer"), Some(OFFER)));
    assert_eq!(b.serving_links(), 1);
}

struct NoIce;

impl Net for NoIce {
    async fn signal(&self, _: &str, _: &str, _: &str, _: &str, _: &str, _: &str) -> Check<()> {
        Ok(())
    }
    async fn ice(&self, _: &str) -> Check<Vec<Value>> {
        Err("tracker_status")
    }
}

#[tokio::test]
async fn without_a_turn_service_a_direct_connection_still_answers_but_relay_only_does_not() {
    for (relay_only, answers) in [(false, true), (true, false)] {
        let events = Events::default();
        let b = ObjBridge::new(events.clone(), NoIce);
        b.attach();
        b.apply_policy(true, relay_only, 512);
        b.on_message(&|_| true, "https://hub.example", json!({ "type": "signal", "swarm": SWARM, "from": PEER, "kind": "offer", "sdp": OFFER })).await;
        assert_eq!(events.first("object-swarm:connect").is_some(), answers, "relay_only={relay_only}");
    }
}

#[tokio::test]
async fn serving_needs_a_ready_serve_link_the_setting_and_something_allowed_to_give() {
    let (b, events, _) = bridge(true, true, true);
    b.on_message(&|_| true, "https://hub.example", json!({ "type": "signal", "swarm": SWARM, "from": PEER, "kind": "offer", "sdp": OFFER })).await;
    let conn = events.first("object-swarm:connect").unwrap()["conn"].as_str().unwrap().to_owned();
    // まだつながっていない
    assert_eq!(b.serve(&conn, &|_| Some(sample(1))).await, Err("missing"));
    b.ready(&conn).unwrap();
    // 配ってよい物が無い（ブロック・取り消し・フォロー外）
    assert_eq!(b.serve(&conn, &|_| None).await, Err("missing"));
    // 無い接続
    assert_eq!(b.serve(PEER, &|_| Some(sample(1))).await, Err("missing"));
    let sent = b.serve(&conn, &|_| Some(sample(2))).await.expect("served");
    assert_eq!(sent.posts.len(), 2);
    assert!(b.sent_bytes() > 0);
    // 設定をオフにすると接続が閉じ、答えない。
    b.apply_policy(false, true, 512);
    assert_eq!(b.serve(&conn, &|_| Some(sample(1))).await, Err("missing"));
    assert_eq!(b.link_count(), 0);
}

#[tokio::test]
async fn a_fetch_link_cannot_be_used_to_serve() {
    let (b, events, _) = bridge(true, true, true);
    let waiter = {
        let b = b.clone();
        tokio::spawn(async move { b.fetch_bundle("https://hub.example", PEER, SWARM).await })
    };
    let connect = loop {
        if let Some(v) = events.first("object-swarm:connect") {
            break v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let conn = connect["conn"].as_str().unwrap().to_owned();
    b.ready(&conn).unwrap();
    assert_eq!(b.serve(&conn, &|_| Some(sample(1))).await, Err("missing"));
    b.shutdown_all();
    assert!(waiter.await.unwrap().is_err());
}

fn temp_storage(tag: &str) -> String {
    let dir = std::env::temp_dir().join(format!("object-swarm-{tag}-{}", random_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().into_owned()
}

#[test]
fn the_posts_setting_defaults_to_off_and_gates_only_the_post_tracker() {
    let storage = temp_storage("gate");
    let cache = MediaCache::open(&storage).unwrap();
    assert!(!cache.settings().posts);
    assert_eq!(cache.tracker_connect_posts("https://hub.example/swarm/api/v1/announce"), Err("p2p_disabled"));
    assert!(cache.net_log().is_empty(), "a refused call must not even be logged as sent");
    cache.set_settings(MediaP2pSettings { posts: true, ..Default::default() }).unwrap();
    assert_eq!(cache.tracker_connect_posts("https://hub.example/swarm/api/v1/announce"), Ok(()));
    // 音楽の受け取り・配布はオフのまま：音楽の関門は開かない。
    assert_eq!(cache.tracker_connect("https://hub.example/swarm/api/v1/peers"), Err("p2p_disabled"));
    // 音楽をオンにしても、投稿をオフにすれば投稿の関門は閉じる。
    cache.set_settings(MediaP2pSettings { receive_from_peers: true, ..Default::default() }).unwrap();
    assert_eq!(cache.tracker_connect_posts("https://hub.example/swarm/api/v1/peers"), Err("p2p_disabled"));
    let _ = std::fs::remove_dir_all(storage);
}

#[tokio::test]
async fn the_http_tracker_refuses_before_any_network_use_when_its_gate_is_closed() {
    let asked = Arc::new(AtomicUsize::new(0));
    let gate_asked = asked.clone();
    let gate: crate::media_swarm_net::Gate = Arc::new(move |_| {
        gate_asked.fetch_add(1, Ordering::SeqCst);
        Err("p2p_disabled")
    });
    let handler: crate::media_swarm_net::Handler = Arc::new(|_, _| Box::pin(async {}));
    let tracker = HttpTracker::new(gate, handler).unwrap();
    // 到達できない宛先でも、関門で止まるので「つながらない」ではなく「オフ」で返る。
    assert_eq!(tracker.post_object("http://127.0.0.1:1", "announce", &json!({})).await, Err("p2p_disabled"));
    assert_eq!(tracker.ensure_mailbox("http://127.0.0.1:1").await, Err("p2p_disabled"));
    assert_eq!(tracker.ice("http://127.0.0.1:1").await, Err("p2p_disabled"));
    assert!(asked.load(Ordering::SeqCst) >= 3);
    assert!(!tracker.mailbox_open("http://127.0.0.1:1"));
}

#[tokio::test]
async fn announce_and_sync_do_nothing_and_contact_nothing_while_the_setting_is_off() {
    let storage = temp_storage("off");
    assert_eq!(announce_feeds(&storage, "http://127.0.0.1:1").await, Err("p2p_disabled"));
    assert_eq!(sync_from_peers(&storage, "http://127.0.0.1:1").await, Err("p2p_disabled"));
    assert_eq!(maintain(&storage, "http://127.0.0.1:1", None).await, json!({ "enabled": false }));
    let _ = std::fs::remove_dir_all(storage);
}
