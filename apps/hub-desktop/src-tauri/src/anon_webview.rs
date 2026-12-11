//! 匿名モードの段階「UI over Tor」（2026-12-05、docs/hub-p2p-anonymous/DESIGN.md §8）：メイン窓が自分で読みに行くもの。
//!
//! メイン窓の CSP は画像・媒体・HLS の断片を Hub の出どころから、YouTube のサムネイルを i.ytimg.com から、埋め込みを
//! youtube-nocookie.com から読むことを許している。匿名モードの間、WebView2 がそれらへ直接つなぐと IP が見える。
//! そこで、メイン窓の要求を WebView2 の WebResourceRequested で受けて：
//! - jkamma の出どころ（Hub・Music・Video）への GET は、Rust が Tor（宛先の種類ごとの分離の印）で取り、その答えを
//!   窓へ返す。WebView2 は外へつながない。Tor が使えなければ 503 を返す（普通の接続へは落ちない）。
//! - それ以外の外向きの要求（i.ytimg.com、youtube-nocookie.com、その他）は 403 で断る。窓は表紙・記号に替える。
//! - ループバック（同梱アプリ `tauri.localhost`・`ipc.localhost`・開発の Hub）と、blob: data: などは触らない。
//! - 匿名モードがオフなら何もしない（今までどおり）。
//! CSP は広げない。この層は何もログに書かない。

use crate::tor_net::{self, Dest, Method, Route, WireRequest};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    /// 触らない（WebView2 の今までの読み込み）。
    Pass,
    /// Rust が Tor で取って返す。
    ViaTor(Dest),
    /// 断る（403）。
    Refuse,
}

/// jkamma の出どころ。既定の Hub と、設定された Hub（https で、ループバックでないもの）。
fn jkamma_origin(origin: &str, hub_origin: &str) -> bool {
    origin == "https://hub.jkamma.com" || (hub_origin.starts_with("https://") && origin == hub_origin.trim_end_matches('/'))
}

/// メイン窓の 1 つの要求をどう扱うか。
pub fn classify(raw: &str, method: &str, anonymous: bool, hub_origin: &str) -> Load {
    if !anonymous {
        return Load::Pass;
    }
    let Ok(url) = reqwest::Url::parse(raw) else { return Load::Refuse };
    match url.scheme() {
        "http" | "https" | "ws" | "wss" => {}
        // 同梱の資源（tauri:）、blob:、data: は端末の外へ出ない。
        _ => return Load::Pass,
    }
    if crate::anon_http::is_loopback(&url) {
        return Load::Pass;
    }
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Load::Refuse;
    }
    if !matches!(method, "GET" | "HEAD") {
        return Load::Refuse;
    }
    let origin = url.origin().ascii_serialization();
    if !jkamma_origin(&origin, hub_origin) {
        return Load::Refuse;
    }
    let path = url.path();
    if path.starts_with("/video/api/") {
        Load::ViaTor(Dest::Video)
    } else if path.starts_with("/music/api/") {
        Load::ViaTor(Dest::Music)
    } else {
        Load::ViaTor(Dest::Hub)
    }
}

/// 窓へ返す答え。
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// 窓へそのまま返してよい応答ヘッダ（Cookie・認証の類は返さない）。
const PASS_HEADERS: [&str; 7] = [
    "content-type",
    "content-range",
    "accept-ranges",
    "access-control-allow-origin",
    "access-control-expose-headers",
    "access-control-allow-credentials",
    "timing-allow-origin",
];

/// HLS の断片と画像の上限。
const MAX_BODY: usize = 64 * 1024 * 1024;

/// Tor で取る。`range` は窓が付けた Range ヘッダ（HLS の断片）。経路は必ず `Route::Tor`。
pub async fn fetch(sender: &dyn tor_net::Sender, url: String, dest: Dest, range: Option<String>) -> Answer {
    let mut headers = vec![("accept".to_owned(), "*/*".to_owned())];
    if let Some(range) = range.filter(|r| r.len() <= 128 && r.starts_with("bytes=") && !r.chars().any(char::is_control)) {
        headers.push(("range".to_owned(), range));
    }
    let request = WireRequest { method: Method::Get, url, headers, body: Vec::new(), timeout: std::time::Duration::from_secs(60), max_reply: MAX_BODY, dest };
    match sender.send(Route::Tor, request).await {
        Ok(reply) => {
            let mut headers: Vec<(String, String)> = reply
                .headers
                .iter()
                .filter(|(k, _)| PASS_HEADERS.iter().any(|allowed| k.eq_ignore_ascii_case(allowed)))
                .filter(|(_, v)| !v.chars().any(char::is_control))
                .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                .collect();
            headers.push(("cache-control".to_owned(), "no-store".to_owned()));
            Answer { status: reply.status, headers, body: reply.body }
        }
        Err(_) => Answer { status: 503, headers: vec![("cache-control".to_owned(), "no-store".to_owned())], body: Vec::new() },
    }
}

fn header_block(headers: &[(String, String)], length: usize) -> String {
    let mut out = String::new();
    for (k, v) in headers {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n");
    }
    out.push_str(&format!("content-length: {length}\r\n"));
    out
}

/// メイン窓に組み込む。Windows 以外では何もしない（WebView2 だけが対象）。
pub fn install(window: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        let app = tauri::Manager::app_handle(window).clone();
        let _ = window.with_webview(move |platform| unsafe {
            let _ = native::install(&platform, app);
        });
    }
    #[cfg(not(windows))]
    let _ = window;
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::*, WebResourceRequestedEventHandler};
    use windows_core::{Interface, HSTRING, PCWSTR, PWSTR};

    struct Pending {
        args: ICoreWebView2WebResourceRequestedEventArgs,
        deferral: ICoreWebView2Deferral,
    }

    thread_local! {
        static ENVIRONMENT: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
        static PENDING: RefCell<HashMap<u64, Pending>> = RefCell::new(HashMap::new());
        static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
    }

    unsafe fn header(request: &ICoreWebView2WebResourceRequest, name: PCWSTR) -> Option<String> {
        let mut raw = PWSTR::null();
        request.Headers().ok()?.GetHeader(name, &mut raw).ok()?;
        Some(take_pwstr(raw))
    }

    unsafe fn response(environment: &ICoreWebView2Environment, answer: &Answer) -> windows_core::Result<ICoreWebView2WebResourceResponse> {
        let headers = HSTRING::from(header_block(&answer.headers, answer.body.len()));
        let reason = HSTRING::from(if answer.status < 400 { "OK" } else { "Unavailable" });
        if answer.body.is_empty() {
            return environment.CreateWebResourceResponse(None::<&windows::Win32::System::Com::IStream>, answer.status as i32, &reason, &headers);
        }
        let raw = windows_sys::Win32::UI::Shell::SHCreateMemStream(answer.body.as_ptr(), answer.body.len() as u32);
        if raw.is_null() {
            return Err(windows_core::Error::from_hresult(windows_core::HRESULT(0x8007000Eu32 as i32)));
        }
        let stream = windows::Win32::System::Com::IStream::from_raw(raw);
        environment.CreateWebResourceResponse(&stream, answer.status as i32, &reason, &headers)
    }

    unsafe fn complete(id: u64, answer: Answer) {
        let Some(pending) = PENDING.with(|p| p.borrow_mut().remove(&id)) else { return };
        let made = ENVIRONMENT.with(|e| e.borrow().as_ref().map(|env| response(env, &answer)));
        if let Some(Ok(made)) = made {
            let _ = pending.args.SetResponse(&made);
        } else if let Some(Ok(failed)) = ENVIRONMENT.with(|e| e.borrow().as_ref().map(|env| response(env, &Answer { status: 503, headers: Vec::new(), body: Vec::new() }))) {
            let _ = pending.args.SetResponse(&failed);
        }
        let _ = pending.deferral.Complete();
    }

    unsafe fn refuse(environment: &ICoreWebView2Environment, args: &ICoreWebView2WebResourceRequestedEventArgs) -> windows_core::Result<()> {
        let made = response(environment, &Answer { status: 403, headers: vec![("cache-control".to_owned(), "no-store".to_owned())], body: Vec::new() })?;
        args.SetResponse(&made)
    }

    pub(super) unsafe fn install(platform: &tauri::webview::PlatformWebview, app: tauri::AppHandle) -> windows_core::Result<()> {
        let core = platform.controller().CoreWebView2()?;
        let environment = core.cast::<ICoreWebView2_2>()?.Environment()?;
        ENVIRONMENT.with(|e| *e.borrow_mut() = Some(environment.clone()));
        let hub_origin = crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref());
        let hub_origin = reqwest::Url::parse(&hub_origin).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        let handler = WebResourceRequestedEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            if !crate::tor_net::anonymous_requested() {
                return Ok(());
            }
            let request = args.Request()?;
            let mut raw = PWSTR::null();
            request.Uri(&mut raw)?;
            let uri = take_pwstr(raw);
            let mut raw = PWSTR::null();
            request.Method(&mut raw)?;
            let method = take_pwstr(raw);
            match classify(&uri, &method, true, &hub_origin) {
                Load::Pass => Ok(()),
                Load::Refuse => refuse(&environment, &args),
                Load::ViaTor(dest) => {
                    let range = header(&request, windows_core::w!("Range"));
                    let deferral = args.GetDeferral()?;
                    let id = NEXT.with(|n| {
                        let id = n.get();
                        n.set(id.wrapping_add(1));
                        id
                    });
                    PENDING.with(|p| p.borrow_mut().insert(id, Pending { args: args.clone(), deferral }));
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let answer = fetch(tor_net::sender(), uri, dest, range).await;
                        let _ = app.run_on_main_thread(move || unsafe { complete(id, answer) });
                    });
                    Ok(())
                }
            }
        }));
        let mut token = 0;
        core.add_WebResourceRequested(&handler, &mut token)?;
        // 同梱アプリの外への要求だけが対象。http(s) と ws(s) を全部受け、判断は classify に任せる。
        for pattern in [windows_core::w!("https://*"), windows_core::w!("http://*"), windows_core::w!("wss://*"), windows_core::w!("ws://*")] {
            core.AddWebResourceRequestedFilter(pattern, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
