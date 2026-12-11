//! 同じ宛先の種類の中でだけ接続を使い回し、種類をまたいでは共有しないことの試験。
//! 偽の Tor の口が「開いた回数」を数える。中継の CONNECT 1 回 = 偽の Tor の open 1 回 = TLS 1 回。

use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CERT_B64: &str = "MIIBwzCCAWmgAwIBAgIUMO0YthINElrxUpRG+2ux2/DRBFowCgYIKoZIzj0EAwIwHTEbMBkGA1UEAwwScmV1c2UtdGVzdC5leGFtcGxlMCAXDTI2MTIwNDE2NTEyNVoYDzIxMjYxMTEwMTY1MTI1WjAdMRswGQYDVQQDDBJyZXVzZS10ZXN0LmV4YW1wbGUwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAATSNoKgeH3FUoGwPmd8uNI2uo/iYkQhNFMKk6FIoOQgcbqvDW+2bPpCwz4GTO6kXH/GpqiGJxpyrc2fvg5lwZIso4GEMIGBMB0GA1UdDgQWBBTdBrWVZyyaF8Nm2NkeQ91iXrfY5jAfBgNVHSMEGDAWgBTdBrWVZyyaF8Nm2NkeQ91iXrfY5jAxBgNVHREEKjAoghJyZXVzZS10ZXN0LmV4YW1wbGWCEm90aGVyLXRlc3QuZXhhbXBsZTAMBgNVHRMBAf8EAjAAMAoGCCqGSM49BAMCA0gAMEUCICg7aWgUk083SysgPi/3v1GeILJ+zsksOgw9NxIKgBikAiEAkoLliOoaT+JN7XTY9RIHkURYx4hayOjq/LGomk/Ex+4=";
const KEY_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgSG5y/4bh0JR7NnoGjiZribR6WmU1B9o7NEp1tkkWHBuhRANCAATSNoKgeH3FUoGwPmd8uNI2uo/iYkQhNFMKk6FIoOQgcbqvDW+2bPpCwz4GTO6kXH/GpqiGJxpyrc2fvg5lwZIs";

fn b64(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}

/// 本物の Tor の代わり。開いた回数を宛先の種類ごとに数え、開いた先で TLS の HTTP/1.1 サーバー（keep-alive）を動かす。
struct ServingTunnel {
    opens: Mutex<HashMap<&'static str, usize>>,
    requests: Arc<AtomicUsize>,
}

impl ServingTunnel {
    fn new() -> Arc<Self> {
        Arc::new(Self { opens: Mutex::new(HashMap::new()), requests: Arc::new(AtomicUsize::new(0)) })
    }
    fn opens_of(&self, dest: Dest) -> usize {
        self.opens.lock().unwrap().get(dest.name()).copied().unwrap_or(0)
    }
    fn total_opens(&self) -> usize {
        self.opens.lock().unwrap().values().sum()
    }
}

impl Tunnel for ServingTunnel {
    fn open<'a>(&'a self, _host: &'a str, _port: u16, dest: Dest) -> BoxFut<'a, Check<Stream>> {
        Box::pin(async move {
            *self.opens.lock().unwrap().entry(dest.name()).or_insert(0) += 1;
            let (near, far) = tokio::io::duplex(64 * 1024);
            let requests = self.requests.clone();
            tokio::spawn(async move {
                use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
                let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
                let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_no_client_auth()
                    .with_single_cert(vec![CertificateDer::from(b64(CERT_B64))], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b64(KEY_B64))))
                    .unwrap();
                let Ok(mut tls) = tokio_rustls::TlsAcceptor::from(Arc::new(config)).accept(far).await else { return };
                let mut pending: Vec<u8> = Vec::new();
                let mut buf = [0u8; 2048];
                loop {
                    let Ok(n) = tls.read(&mut buf).await else { return };
                    if n == 0 {
                        return;
                    }
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
                        pending.drain(..end + 4);
                        requests.fetch_add(1, Ordering::SeqCst);
                        if tls.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok").await.is_err() {
                            return;
                        }
                    }
                }
            });
            Ok(Box::new(near) as Stream)
        })
    }
}

fn trusted() -> Option<reqwest::Certificate> {
    Some(reqwest::Certificate::from_der(&b64(CERT_B64)).unwrap())
}

fn cache() -> SharedMap {
    Mutex::new(HashMap::new())
}

async fn get(client: &reqwest::Client) -> String {
    client.get("https://reuse-test.example/api/client/x").send().await.unwrap().text().await.unwrap()
}

fn tor_client(cache: &SharedMap, proxy: &ProxyHandle, dest: Dest, secs: u64) -> reqwest::Client {
    shared_from(cache, Route::Tor, || Some(proxy.url(dest)), trusted(), dest, Duration::from_secs(secs), false).unwrap()
}

#[tokio::test]
async fn sequential_requests_to_one_service_reuse_a_single_tor_stream() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    for _ in 0..5 {
        let client = tor_client(&cache, &proxy, Dest::Hub, 12);
        assert_eq!(get(&client).await, "ok");
    }
    assert_eq!(tunnel.requests.load(Ordering::SeqCst), 5, "every request was served");
    assert_eq!(tunnel.opens_of(Dest::Hub), 1, "one CONNECT / Tor stream / TLS handshake for five requests");
    assert_eq!(tunnel.total_opens(), 1);
}

#[tokio::test]
async fn different_services_never_share_a_connection() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    for _ in 0..2 {
        for dest in [Dest::Hub, Dest::Music, Dest::Rpc] {
            let client = tor_client(&cache, &proxy, dest, 12);
            assert_eq!(get(&client).await, "ok");
        }
    }
    for dest in [Dest::Hub, Dest::Music, Dest::Rpc] {
        assert_eq!(tunnel.opens_of(dest), 1, "{dest:?} opened its own stream once and reused it");
    }
    assert_eq!(tunnel.total_opens(), 3, "no stream is carried across isolation tokens");
    assert_eq!(cache.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn timeouts_below_the_tor_floor_share_one_client_and_are_lifted() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    let _ = tor_client(&cache, &proxy, Dest::Hub, 12);
    let _ = tor_client(&cache, &proxy, Dest::Hub, 30);
    assert_eq!(cache.lock().unwrap().len(), 1, "12 s and 30 s both become the 45 s Tor floor");
    let _ = tor_client(&cache, &proxy, Dest::Hub, 120);
    assert_eq!(cache.lock().unwrap().len(), 2, "a longer limit stays as the caller set it (bounded)");
    assert_eq!(TOR_MIN_TIMEOUT, Duration::from_secs(45));
}

#[tokio::test]
async fn clear_route_is_not_cached_and_a_missing_proxy_is_not_cached() {
    let cache = cache();
    let _ = shared_from(&cache, Route::Clear, || None, None, Dest::Hub, Duration::from_secs(12), false).unwrap();
    assert!(cache.lock().unwrap().is_empty());
    let dead = shared_from(&cache, Route::Tor, || None, None, Dest::Hub, Duration::from_secs(5), false).unwrap();
    assert!(cache.lock().unwrap().is_empty(), "a dead-proxy client is never stored");
    assert!(dead.get("https://reuse-test.example/").send().await.is_err(), "no proxy still fails, never goes clear");
}

#[tokio::test]
async fn reset_drops_the_pool_so_the_next_request_opens_a_fresh_stream() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    assert_eq!(get(&tor_client(&cache, &proxy, Dest::Hub, 12)).await, "ok");
    cache.lock().unwrap().clear();
    assert_eq!(get(&tor_client(&cache, &proxy, Dest::Hub, 12)).await, "ok");
    assert_eq!(tunnel.opens_of(Dest::Hub), 2);
}

async fn post(client: &reqwest::Client) -> String {
    client.post("https://reuse-test.example/desktop/assertions").json(&serde_json::json!({})).send().await.unwrap().text().await.unwrap()
}

fn tor_client_redirect(cache: &SharedMap, proxy: &ProxyHandle, dest: Dest, secs: u64, redirect_none: bool) -> reqwest::Client {
    shared_from(cache, Route::Tor, || Some(proxy.url(dest)), trusted(), dest, Duration::from_secs(secs), redirect_none).unwrap()
}

/// 画面の 1 呼び出し = Account の challenge と assertion の 2 回の POST（15 秒・redirect なし）＋ Hub への要求。
/// 呼び出しを何度繰り返しても、Account も Hub も Tor のストリームを開くのは最初の 1 回だけ。
#[tokio::test]
async fn the_account_assertion_round_trips_and_the_hub_call_reuse_their_own_streams() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    for _ in 0..4 {
        let account = tor_client_redirect(&cache, &proxy, Dest::Account, 15, true);
        assert_eq!(post(&account).await, "ok");
        assert_eq!(post(&account).await, "ok");
        let hub = tor_client_redirect(&cache, &proxy, Dest::Hub, 12, false);
        assert_eq!(get(&hub).await, "ok");
    }
    assert_eq!(tunnel.requests.load(Ordering::SeqCst), 12);
    assert_eq!(tunnel.opens_of(Dest::Account), 1, "challenge + assertion over four calls: one Account stream");
    assert_eq!(tunnel.opens_of(Dest::Hub), 1);
    assert_eq!(tunnel.total_opens(), 2, "Account and Hub never share a stream");
}

#[tokio::test]
async fn every_pooled_service_reuses_its_own_stream_and_none_is_shared() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    let dests = [Dest::Hub, Dest::Account, Dest::Commerce, Dest::Music, Dest::Video, Dest::Mail, Dest::Ai, Dest::Rpc];
    for _ in 0..3 {
        for dest in dests {
            assert_eq!(get(&tor_client_redirect(&cache, &proxy, dest, 12, true)).await, "ok");
        }
    }
    for dest in dests {
        assert_eq!(tunnel.opens_of(dest), 1, "{dest:?}");
    }
    assert_eq!(tunnel.total_opens(), dests.len());
}

#[tokio::test]
async fn redirect_policy_is_part_of_the_pool_key() {
    let tunnel = ServingTunnel::new();
    let proxy = start(tunnel.clone()).unwrap();
    let cache = cache();
    let _ = tor_client_redirect(&cache, &proxy, Dest::Hub, 12, true);
    let _ = tor_client_redirect(&cache, &proxy, Dest::Hub, 12, false);
    let _ = tor_client_redirect(&cache, &proxy, Dest::Hub, 12, true);
    assert_eq!(cache.lock().unwrap().len(), 2, "same Dest and timeout, two redirect policies, two clients");
}

#[tokio::test]
async fn an_explicit_tor_route_never_goes_clear_without_a_proxy() {
    let cache = cache();
    let dead = shared_from(&cache, Route::Tor, || None, trusted(), Dest::Account, Duration::from_secs(15), true).unwrap();
    assert!(dead.post("https://reuse-test.example/desktop/assertions").send().await.is_err());
    assert!(cache.lock().unwrap().is_empty());
}

/// 組み立て口の取りこぼしを止める。素の `.anon(` で組み立ててよいのは、理由のある数か所だけ。
#[test]
fn only_reviewed_files_still_build_an_unpooled_anon_client() {
    let allowed = ["anon_http.rs", "realdex_fetch.rs", "hub_client.rs", "p2p_pairing.rs", "personal_node.rs", "research_git_bundle.rs"];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![root.clone()];
    let mut offenders = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "anon_http") {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if allowed.contains(&name.as_str()) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                if text.contains(".anon(crate::tor_net::Dest::") || text.contains(".anon(Dest::") {
                    offenders.push(path.strip_prefix(&root).unwrap().display().to_string());
                }
            }
        }
    }
    assert!(offenders.is_empty(), "unpooled `.anon(` builders: {offenders:?}");
}
