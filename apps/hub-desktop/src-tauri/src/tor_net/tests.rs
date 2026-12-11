use super::*;
use std::sync::atomic::AtomicUsize;

struct CountingWire {
    calls: AtomicUsize,
    outcome: Check<u16>,
}

impl CountingWire {
    fn new(outcome: Check<u16>) -> Arc<Self> {
        Arc::new(Self { calls: AtomicUsize::new(0), outcome })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Wire for CountingWire {
    fn exchange<'a>(&'a self, _req: WireRequest) -> BoxFut<'a, Check<WireReply>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outcome.map(|status| WireReply { status, headers: vec![], body: vec![] })
        })
    }
}

fn request(dest: Dest) -> WireRequest {
    WireRequest { method: Method::Get, url: "https://hub.example/x".into(), headers: vec![], body: vec![], timeout: Duration::from_secs(1), max_reply: 1024, dest }
}

struct FakeLauncher {
    fail: AtomicBool,
    started: AtomicUsize,
}

impl FakeLauncher {
    fn new(fail: bool) -> Arc<Self> {
        Arc::new(Self { fail: AtomicBool::new(fail), started: AtomicUsize::new(0) })
    }
}

struct NoConnect;
impl Connect for NoConnect {
    fn connect<'a>(&'a self, _host: &'a str, _port: u16, _dest: Dest) -> BoxFut<'a, Check<Stream>> {
        Box::pin(async { Err("anon_connect") })
    }
}

impl Launcher for FakeLauncher {
    fn launch(&self) -> BoxFut<'_, Check<Arc<dyn Connect>>> {
        Box::pin(async move {
            self.started.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                Err("anon_bootstrap")
            } else {
                Ok(Arc::new(NoConnect) as Arc<dyn Connect>)
            }
        })
    }
}

#[tokio::test]
async fn tor_requests_go_only_to_the_tor_wire_and_a_tor_failure_never_reaches_the_clear_wire() {
    let clear = CountingWire::new(Ok(200));
    let tor = CountingWire::new(Err("anon_unavailable"));
    let router = Router::new(clear.clone(), tor.clone());
    assert_eq!(router.send(Route::Tor, request(Dest::Hub)).await.err(), Some("anon_unavailable"));
    assert_eq!((clear.calls(), tor.calls()), (0, 1), "no fallback to the clear wire");
    assert_eq!(router.send(Route::Clear, request(Dest::Hub)).await.unwrap().status, 200);
    assert_eq!((clear.calls(), tor.calls()), (1, 1));
}

#[tokio::test]
async fn a_failing_launcher_gives_stopped_and_the_wire_returns_an_error() {
    let launcher = FakeLauncher::new(true);
    let manager = Manager::new(launcher.clone());
    let wire = TorWire::new(manager.clone());
    manager.wanted.store(true, Ordering::SeqCst);
    assert_eq!(wire.exchange(request(Dest::Tracker)).await.err(), Some("anon_unavailable"));
    assert_eq!(manager.state(), AnonState::Stopped);
    // 待ちの間は作り直さない（Arti を連打しない）。
    assert_eq!(wire.exchange(request(Dest::Tracker)).await.err(), Some("anon_unavailable"));
    assert_eq!(launcher.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn off_means_no_launch_and_no_connector() {
    let launcher = FakeLauncher::new(false);
    let manager = Manager::new(launcher.clone());
    assert_eq!(manager.state(), AnonState::Off);
    assert_eq!(manager.connector().await.err(), Some("anon_off"));
    manager.apply(false).await;
    assert_eq!(manager.connector().await.err(), Some("anon_off"));
    assert_eq!(manager.launches(), 0);
    assert_eq!(launcher.started.load(Ordering::SeqCst), 0);
    assert_eq!(manager.state(), AnonState::Off);
}

#[tokio::test]
async fn wanted_launches_exactly_once_and_turning_off_drops_the_connector() {
    let launcher = FakeLauncher::new(false);
    let manager = Manager::new(launcher.clone());
    manager.apply(true).await;
    assert!(manager.connector().await.is_ok());
    assert!(manager.connector().await.is_ok());
    assert_eq!(manager.launches(), 1);
    assert_eq!(manager.state(), AnonState::Anonymous);
    manager.apply(false).await;
    assert_eq!(manager.state(), AnonState::Off);
    assert_eq!(manager.connector().await.err(), Some("anon_off"));
    assert_eq!(manager.launches(), 1, "turning it off does not start anything");
}

#[tokio::test]
async fn settings_choose_whether_tor_is_wanted() {
    use crate::media_cache::MediaP2pSettings;
    let base = MediaP2pSettings::default();
    assert_eq!(base.route(), Route::Clear);
    // 段階「UI over Tor」：P2P がすべてオフでも画面の要求が Tor を通るので、匿名がオンなら Tor を求める。
    assert_eq!(MediaP2pSettings { anonymous: true, ..base.clone() }.route(), Route::Tor, "anonymous alone carries the whole app over Tor");
    assert_eq!(MediaP2pSettings { anonymous: true, receive_from_peers: true, ..base.clone() }.route(), Route::Tor);
    assert_eq!(MediaP2pSettings { anonymous: true, posts: true, ..base.clone() }.route(), Route::Tor);
    assert_eq!(MediaP2pSettings { receive_from_peers: true, ..base }.route(), Route::Clear);
}

#[test]
fn every_destination_has_its_own_isolation_slot_and_name() {
    let mut names = std::collections::HashSet::new();
    for (i, dest) in Dest::ALL.into_iter().enumerate() {
        assert_eq!(dest.index(), i);
        assert_eq!(Dest::from_name(dest.name()), Some(dest));
        assert!(names.insert(dest.name()), "{dest:?}");
    }
    assert_eq!(Dest::from_name("nobody"), None);
}

#[test]
fn tor_takes_https_only_and_keeps_the_path() {
    assert_eq!(split_https("https://hub.example/a/b?x=1").unwrap(), ("hub.example".to_owned(), 443, "/a/b?x=1".to_owned(), "hub.example".to_owned()));
    assert_eq!(split_https("http://hub.example/").err(), Some("anon_scheme"));
    assert_eq!(split_https("https://u:p@hub.example/").err(), Some("anon_scheme"));
    assert_eq!(split_https("https://hub.example:8443/").unwrap().3, "hub.example:8443");
}

#[test]
fn the_flag_file_round_trips() {
    let dir = std::env::temp_dir().join(format!("hub-anon-flag-{}", uuid::Uuid::new_v4()));
    assert!(!read_flag(&dir));
    write_flag(&dir, true).unwrap();
    assert!(read_flag(&dir));
    write_flag(&dir, false).unwrap();
    assert!(!read_flag(&dir));
    write_flag(&dir, false).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_websocket_over_tor_never_opens_a_clear_connection_when_tor_is_off() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let seen = accepted.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    // グローバルの管理者は apply していないので Tor は要らない状態（anon_off）。
    let result = ws_connect(Route::Tor, &format!("wss://127.0.0.1:{port}/ws"), &[], Dest::Tracker).await;
    assert!(result.is_err());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
}

/// 実際の Tor へつなぐ 1 回だけの試験（`cargo test --lib live_tor -- --ignored --nocapture`）。
#[tokio::test]
#[ignore]
async fn live_tor_check_torproject() {
    let manager = Manager::new(Arc::new(ArtiLauncher));
    manager.apply(true).await;
    let started = Instant::now();
    let wire = TorWire::new(manager.clone());
    let mut req = request(Dest::Hub);
    req.url = "https://check.torproject.org/api/ip".into();
    req.max_reply = 4096;
    req.timeout = Duration::from_secs(120);
    let reply = wire.exchange(req).await.expect("tor reply");
    let text = String::from_utf8(reply.body).unwrap();
    println!("tor round trip: {:?}", started.elapsed());
    assert_eq!(reply.status, 200);
    assert!(text.contains("\"IsTor\":true"), "{text}");
}
