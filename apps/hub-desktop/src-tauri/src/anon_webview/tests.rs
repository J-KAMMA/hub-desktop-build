use super::*;
use crate::tor_net::{BoxFut, Check, Sender, WireReply};
use std::sync::Mutex;

const HUB: &str = "https://hub.jkamma.com";

#[test]
fn off_leaves_every_load_to_the_webview() {
    for url in ["https://hub.jkamma.com/media/a.png", "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg", "https://www.youtube-nocookie.com/embed/x", "https://hub.jkamma.com/video/api/v1/s/1.ts"] {
        assert_eq!(classify(url, "GET", false, HUB), Load::Pass, "{url}");
    }
}

#[test]
fn anonymous_never_lets_the_webview_reach_jkamma_or_google() {
    // 画像・媒体・HLS の断片は Rust が Tor で取る（宛先の種類ごとに分離）。
    assert_eq!(classify("https://hub.jkamma.com/media/a.png", "GET", true, HUB), Load::ViaTor(Dest::Hub));
    assert_eq!(classify("https://hub.jkamma.com/video/api/v1/play/x/seg1.ts", "GET", true, HUB), Load::ViaTor(Dest::Video));
    assert_eq!(classify("https://hub.jkamma.com/music/api/tracks/x/audio", "GET", true, HUB), Load::ViaTor(Dest::Music));
    assert_eq!(classify("https://hub.example/media/a.png", "GET", true, "https://hub.example"), Load::ViaTor(Dest::Hub));
    // Google（YouTube の埋め込みとサムネイル）とその他の外は断る。
    for url in [
        "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg",
        "https://www.youtube-nocookie.com/embed/abcdefghijk",
        "https://www.youtube.com/s/player.js",
        "https://example.com/x.png",
        "http://hub.jkamma.com/media/a.png",
        "https://user:pass@hub.jkamma.com/media/a.png",
        "wss://hub.jkamma.com/api/client/live",
    ] {
        assert_eq!(classify(url, "GET", true, HUB), Load::Refuse, "{url}");
    }
    // 書き込みは窓から出さない（Hub の書き込みは Rust の hub_client_action が Tor で送る）。
    assert_eq!(classify("https://hub.jkamma.com/api/x", "POST", true, HUB), Load::Refuse);
    // 端末の外へ出ないものは触らない。
    for url in ["http://tauri.localhost/index.html", "http://ipc.localhost/plugin", "http://localhost:3020/media/a.png", "http://127.0.0.1:3020/video/api/v1/x", "blob:http://tauri.localhost/1", "data:image/png;base64,AA=="] {
        assert_eq!(classify(url, "GET", true, HUB), Load::Pass, "{url}");
    }
    assert_eq!(classify("not a url", "GET", true, HUB), Load::Refuse);
}

struct Recording {
    routes: Mutex<Vec<(Route, Dest)>>,
    outcome: Check<WireReply>,
}

impl Sender for Recording {
    fn send<'a>(&'a self, route: Route, req: WireRequest) -> BoxFut<'a, Check<WireReply>> {
        Box::pin(async move {
            self.routes.lock().unwrap().push((route, req.dest));
            match &self.outcome {
                Ok(reply) => Ok(WireReply { status: reply.status, headers: reply.headers.clone(), body: reply.body.clone() }),
                Err(code) => Err(*code),
            }
        })
    }
}

#[tokio::test]
async fn fetch_uses_only_tor_and_a_tor_failure_is_503_not_a_clear_retry() {
    let failing = Recording { routes: Mutex::new(Vec::new()), outcome: Err("anon_unavailable") };
    let answer = fetch(&failing, "https://hub.jkamma.com/video/api/v1/s/1.ts".into(), Dest::Video, Some("bytes=0-99".into())).await;
    assert_eq!(answer.status, 503);
    assert!(answer.body.is_empty());
    assert_eq!(*failing.routes.lock().unwrap(), vec![(Route::Tor, Dest::Video)], "one Tor attempt, no Clear");
}

#[tokio::test]
async fn fetch_returns_the_body_and_drops_cookies() {
    let headers = vec![
        ("Content-Type".to_owned(), "image/png".to_owned()),
        ("Set-Cookie".to_owned(), "a=b".to_owned()),
        ("Access-Control-Allow-Origin".to_owned(), "http://tauri.localhost".to_owned()),
        ("Cache-Control".to_owned(), "public, max-age=600".to_owned()),
    ];
    let ok = Recording { routes: Mutex::new(Vec::new()), outcome: Ok(WireReply { status: 200, headers, body: b"png".to_vec() }) };
    let answer = fetch(&ok, "https://hub.jkamma.com/media/a.png".into(), Dest::Hub, None).await;
    assert_eq!((answer.status, answer.body.as_slice()), (200, &b"png"[..]));
    let names: Vec<&str> = answer.headers.iter().map(|(k, _)| k.as_str()).collect();
    assert!(names.contains(&"content-type") && names.contains(&"access-control-allow-origin"));
    assert!(!names.contains(&"set-cookie"));
    assert_eq!(answer.headers.iter().find(|(k, _)| k == "cache-control").unwrap().1, "no-store");
    assert_eq!(*ok.routes.lock().unwrap(), vec![(Route::Tor, Dest::Hub)]);
    let block = header_block(&answer.headers, answer.body.len());
    assert!(block.ends_with("content-length: 3\r\n"));
}

#[test]
fn the_window_csp_is_not_widened() {
    // 匿名モードのために CSP を広げていない（img-src・media-src・connect-src・frame-src は段階1のまま）。
    let conf = include_str!("../../tauri.conf.json");
    let csp = conf.split("\"csp\": \"").nth(1).unwrap().split('"').next().unwrap();
    assert!(csp.contains("frame-src https://www.youtube-nocookie.com;"));
    assert!(csp.contains("img-src 'self' blob: http://localhost:3020 http://127.0.0.1:3020 https://hub.jkamma.com https://i.ytimg.com;"));
    assert!(!csp.contains("socks") && !csp.contains("127.0.0.1:0"));
}
