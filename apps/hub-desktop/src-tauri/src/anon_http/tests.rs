use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 偽の Tor：開いた宛先を記録し、失敗を返す（Tor が落ちている）。
struct DownTunnel {
    opened: Mutex<Vec<(String, u16, Dest)>>,
}

impl Tunnel for DownTunnel {
    fn open<'a>(&'a self, host: &'a str, port: u16, dest: Dest) -> BoxFut<'a, Check<Stream>> {
        Box::pin(async move {
            self.opened.lock().unwrap().push((host.to_owned(), port, dest));
            Err("anon_unavailable")
        })
    }
}

fn down() -> Arc<DownTunnel> {
    Arc::new(DownTunnel { opened: Mutex::new(Vec::new()) })
}

/// ループバックの的。受けた接続の数を数える（普通の接続が来たかどうか）。
async fn target() -> (u16, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok").await;
        }
    });
    (port, hits)
}

#[tokio::test]
async fn every_jkamma_destination_goes_through_the_tor_tunnel_with_its_own_isolation_and_fails_closed() {
    let tunnel = down();
    let proxy = start(tunnel.clone()).unwrap();
    for dest in Dest::ALL {
        let client = route_builder(reqwest::Client::builder().timeout(Duration::from_secs(10)), Route::Tor, dest, Some(proxy.url(dest))).build().unwrap();
        let url = format!("https://{}-anon-test.invalid/api/client/x", dest.name());
        let error = client.get(&url).send().await.expect_err("Tor down must be an error");
        assert!(!error.is_status(), "{dest:?}");
        let error = client.post(&url).body("{}").send().await.expect_err("writes too");
        assert!(!error.is_status(), "{dest:?}");
    }
    let opened = tunnel.opened.lock().unwrap().clone();
    assert_eq!(opened.len(), Dest::ALL.len() * 2, "every request reached the Tor tunnel");
    for (i, dest) in Dest::ALL.into_iter().enumerate() {
        for (host, port, seen) in &opened[i * 2..i * 2 + 2] {
            assert_eq!((host.as_str(), *port, *seen), (format!("{}-anon-test.invalid", dest.name()).as_str(), 443, dest));
        }
    }
    let log = recorded();
    for dest in Dest::ALL {
        assert!(log.contains(&(Route::Tor, dest)), "{dest:?} recorded as Tor");
    }
}

#[tokio::test]
async fn without_a_proxy_the_tor_route_still_fails_instead_of_going_clear() {
    let client = route_builder(reqwest::Client::builder().timeout(Duration::from_secs(5)), Route::Tor, Dest::Commerce, None).build().unwrap();
    assert!(client.get("https://commerce-anon-test.invalid/x").send().await.is_err());
}

#[tokio::test]
async fn anonymous_off_is_unchanged_and_never_touches_the_tunnel() {
    let tunnel = down();
    let _proxy = start(tunnel.clone()).unwrap();
    let (port, hits) = target().await;
    let client = route_builder(reqwest::Client::builder().timeout(Duration::from_secs(5)), Route::Clear, Dest::Hub, None).build().unwrap();
    let reply = client.get(format!("http://127.0.0.1:{port}/api/client/x")).send().await.unwrap();
    assert_eq!(reply.text().await.unwrap(), "ok");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(tunnel.opened.lock().unwrap().is_empty());
    assert!(recorded().contains(&(Route::Clear, Dest::Hub)));
}

#[tokio::test]
async fn loopback_dev_hub_stays_local_in_anonymous_mode() {
    let tunnel = down();
    let proxy = start(tunnel.clone()).unwrap();
    let (port, hits) = target().await;
    let client = route_builder(reqwest::Client::builder().timeout(Duration::from_secs(5)), Route::Tor, Dest::Hub, Some(proxy.url(Dest::Hub))).build().unwrap();
    for host in ["127.0.0.1", "localhost"] {
        let reply = client.get(format!("http://{host}:{port}/x")).send().await.unwrap();
        assert_eq!(reply.status(), 200, "{host}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(tunnel.opened.lock().unwrap().is_empty());
    // 平文の外向き要求は中継が断る（Tor は https だけ）。
    assert!(client.get("http://plain-anon-test.invalid/x").send().await.map(|r| r.status().as_u16()).unwrap_or(0) != 200);
    assert!(tunnel.opened.lock().unwrap().is_empty());
}

async fn raw(proxy: &ProxyHandle, head: &str) -> String {
    let mut socket = tokio::net::TcpStream::connect(proxy.addr).await.unwrap();
    socket.write_all(head.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn basic(user: &str, pass: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
}

#[tokio::test]
async fn the_relay_refuses_browsers_strangers_and_odd_targets() {
    let tunnel = down();
    let proxy = start(tunnel.clone()).unwrap();
    let good = basic("hub", &proxy.secret);
    let cases = [
        (format!("GET http://hub.jkamma.com/ HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "405"),
        (format!("CONNECT hub.jkamma.com:443 HTTP/1.1\r\n\r\n"), "407"),
        (format!("CONNECT hub.jkamma.com:443 HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", basic("hub", "wrong")), "407"),
        (format!("CONNECT hub.jkamma.com:443 HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", basic("nobody", &proxy.secret)), "407"),
        (format!("CONNECT hub.jkamma.com:443 HTTP/1.1\r\nOrigin: https://evil.example\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
        (format!("CONNECT hub.jkamma.com:443 HTTP/1.1\r\nSec-Fetch-Mode: cors\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
        (format!("CONNECT hub.jkamma.com:80 HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
        (format!("CONNECT 10.0.0.1:443 HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
        (format!("CONNECT [::1]:443 HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
        (format!("CONNECT localhost:443 HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
        (format!("CONNECT x.onion:443 HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n"), "403"),
    ];
    for (head, code) in &cases {
        let answer = raw(&proxy, head).await;
        assert!(answer.starts_with(&format!("HTTP/1.1 {code}")), "{head:?} -> {answer:?}");
    }
    assert!(tunnel.opened.lock().unwrap().is_empty(), "nothing refused reached Tor");
    let answer = raw(&proxy, &format!("CONNECT hub.jkamma.com:443 HTTP/1.1\r\nProxy-Authorization: Basic {good}\r\n\r\n")).await;
    assert!(answer.starts_with("HTTP/1.1 503"), "Tor down: {answer:?}");
    assert_eq!(*tunnel.opened.lock().unwrap(), vec![("hub.jkamma.com".to_owned(), 443, Dest::Hub)]);
}

#[test]
fn loopback_detection() {
    for (url, expected) in [
        ("http://localhost:3020/x", true),
        ("http://127.0.0.1:3020/x", true),
        ("http://[::1]:3020/x", true),
        ("http://tauri.localhost/x", true),
        ("https://hub.jkamma.com/x", false),
        ("https://localhost.example/x", false),
    ] {
        assert_eq!(is_loopback(&reqwest::Url::parse(url).unwrap()), expected, "{url}");
    }
}

/// 画面の要求の組み立てが全部 `.anon(Dest::…)` を通ることの検査。jkamma 以外へ行く組み立て（BYOK、Ollama などの
/// ループバック、AI の道具、モデルの取得）は理由つきの一覧にだけ置ける。新しい組み立てを足したら、どちらかに分ける。
#[test]
fn every_reqwest_client_is_routed_or_listed_with_a_reason() {
    // (ファイル, `.anon` を通らない組み立ての数, 理由)
    const NOT_JKAMMA: &[(&str, usize, &str)] = &[
        ("agent_exec.rs", 1, "AI work hub_http tool: one user-approved request to a URL the user sees; not a jkamma service"),
        ("byok/http.rs", 0, "BYOK provider calls (out of scope); uses the clients built in byok/mod.rs"),
        ("byok/mod.rs", 3, "BYOK provider calls (out of scope); two in tests"),
        ("byok/proxy.rs", 2, "BYOK per-run loopback proxy forwarding to the user's provider (out of scope)"),
        ("local_ai.rs", 1, "Ollama on loopback"),
        ("local_translate.rs", 3, "translation runtime on loopback, and the model download from Hugging Face (not jkamma)"),
        ("pi_model_default.rs", 1, "Ollama on loopback"),
        ("pi_work.rs", 1, "Ollama on loopback"),
        ("pi_work_codex.rs", 2, "Codex app server on loopback"),
        ("web_search.rs", 1, "AI web search engines (Wikipedia, Brave): AI tool, out of scope like BYOK"),
        ("tor_net.rs", 1, "the clear wire of the stage-1 router; Route::Tor never reaches it"),
        ("lib.rs", 3, "tests of the loopback listener"),
        ("hub_network.rs", 1, "test client for a loopback stand-in server"),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let routed = |chain: &str| chain.contains("anon(") || chain.contains("for_route(");
    let mut unrouted: std::collections::BTreeMap<String, usize> = Default::default();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            for needle in ["reqwest::Client::builder()", "reqwest::Client::new()"] {
                for (at, _) in text.match_indices(needle) {
                    let rest = &text[at..];
                    let chain = if needle.ends_with("builder()") { rest.split(".build()").next().unwrap_or(rest) } else { "" };
                    if !routed(chain) {
                        *unrouted.entry(rel.clone()).or_default() += 1;
                    }
                }
            }
        }
    }
    for (file, count, _) in NOT_JKAMMA {
        let seen = unrouted.remove(*file).unwrap_or(0);
        assert_eq!(seen, *count, "{file}: the listed count of non-jkamma clients changed ({seen}); classify the new one");
    }
    assert!(unrouted.is_empty(), "reqwest clients that skip `.anon(Dest::…)` and are not listed: {unrouted:?}");
}
