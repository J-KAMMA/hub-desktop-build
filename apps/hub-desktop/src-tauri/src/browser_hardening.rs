//! Pure policy for the in-app browser (2026-12-04 hardening). No COM here, so every rule has a table test.
//! The Windows wiring lives in `browser_window/harden.rs`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Oldest WebView2 runtime allowed to load external pages (CVE-2026-125350, CISA KEV; fixed in
/// 157.0.4341.46). Set 2026-12-04. Do not raise it for a Chromium release that has no Edge build yet.
pub const WEBVIEW2_FLOOR: &str = "157.0.4341.46";

/// Browser tabs and the rail share one WebView2 profile, separate from the main (bundled UI) window.
pub const BROWSER_PROFILE_ID: [u8; 16] = *b"hub-browser-tabs";

/// Hub web pages (this Hub, the configured `HUB_APP_URL` origin, other Hubs the app opened) open in normal
/// tabs but in this separate profile (2026-12-12, owner-approved), so Hub cookies and storage are never seen
/// by other sites' tabs or the rail, and theirs never by Hub. Distinct from the main window's default profile.
pub const BROWSER_HUB_PROFILE_ID: [u8; 16] = *b"hub-browser-hubs";

/// Sign-in pages a Hub-profile tab may pass through without leaving the Hub profile (the same two origins
/// the device-link approval window allowed). A tab created for them directly is a normal tab.
pub const HUB_SIGN_IN_ORIGINS: [&str; 2] = ["https://accounts.google.com", "https://accounts.youtube.com"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabProfile { Web, Hub }

impl TabProfile {
    pub fn profile_id(self) -> [u8; 16] {
        match self { TabProfile::Web => BROWSER_PROFILE_ID, TabProfile::Hub => BROWSER_HUB_PROFILE_ID }
    }
}

/// The profile a new tab gets, fixed for its lifetime: by the origin it is created for.
pub fn profile_for_origin(origin: &str, hub_origins: &[String]) -> TabProfile {
    if hub_origins.iter().any(|hub| hub == origin) { TabProfile::Hub } else { TabProfile::Web }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationRoute {
    /// The navigation stays in the tab.
    Stay,
    /// The tab's own navigation is cancelled and the target opens in a new tab of this profile.
    NewTab(TabProfile),
}

/// A tab never changes profile: a top-level navigation across the boundary moves into a new tab instead.
pub fn route_navigation(tab: TabProfile, target_origin: &str, hub_origins: &[String]) -> NavigationRoute {
    match (tab, profile_for_origin(target_origin, hub_origins)) {
        (a, b) if a == b => NavigationRoute::Stay,
        (TabProfile::Hub, TabProfile::Web) if HUB_SIGN_IN_ORIGINS.contains(&target_origin) => NavigationRoute::Stay,
        (_, target) => NavigationRoute::NewTab(target),
    }
}

/// An origin the main window may name as a Hub web origin: plain https (http only on loopback), no
/// credentials, path, query or fragment, and never the bundled app.
pub fn hub_origin_acceptable(raw: &str) -> Option<String> {
    let url = tauri::Url::parse(raw.trim()).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let loopback = host == "localhost" || host == "127.0.0.1" || host == "[::1]";
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok || !url.username().is_empty() || url.password().is_some() || bundled_app_host(&host) { return None; }
    if HUB_SIGN_IN_ORIGINS.contains(&url.origin().ascii_serialization().as_str()) { return None; }
    Some(url.origin().ascii_serialization())
}

pub fn version_at_least(version: &str, floor: &str) -> bool {
    fn parts(text: &str) -> Option<Vec<u64>> {
        let parsed = text.trim().split('.').map(|part| part.parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
        (parsed.len() >= 2).then_some(parsed)
    }
    let (Some(have), Some(need)) = (parts(version), parts(floor)) else { return false };
    for i in 0..have.len().max(need.len()) {
        let (a, b) = (have.get(i).copied().unwrap_or(0), need.get(i).copied().unwrap_or(0));
        if a != b { return a > b; }
    }
    true
}

/// An unreadable version fails closed.
pub fn runtime_version_ok(version: Option<&str>) -> bool {
    version.is_some_and(|v| version_at_least(v, WEBVIEW2_FLOOR))
}

/// The page asked the OS to open another program (ms-msdt:, search-ms:, mailto:, steam:, file: ...).
/// Never allowed from a tab or the rail; Hub opens links in the OS browser only through its own UI.
pub fn external_scheme_launch_allowed(_uri: &str) -> bool { false }

/// Subframes of an external page may load only web content and inert documents. They never load the
/// bundled app (tauri.localhost, ipc.localhost, tauri:), so bundled pages cannot be framed.
pub fn frame_navigation_allowed(uri: &str) -> bool {
    let Ok(url) = tauri::Url::parse(uri) else { return false };
    match url.scheme() {
        "http" | "https" => url.host_str().is_some_and(|host| {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host != "tauri.localhost" && host != "ipc.localhost"
        }) && url.username().is_empty() && url.password().is_none(),
        "about" => matches!(uri.to_ascii_lowercase().as_str(), "about:blank" | "about:srcdoc"),
        "data" | "blob" => true,
        _ => false,
    }
}

/// The app's own pages (2026-12-05): the only documents that may carry Tauri's IPC globals and WebView2's
/// host messaging. `host` is a URL host; the schemes are not compared because only bundled pages can be
/// served from these names (external navigation to them is refused above and in `on_navigation`).
pub fn bundled_app_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "tauri.localhost" || host == "ipc.localhost"
}

/// Whether a top-level navigation lands on a bundled page. Everything else (including unparsable input)
/// gets no Tauri globals (the vendored wry guard) and no WebView2 web messages or host objects.
pub fn navigation_is_bundled(uri: &str) -> bool {
    let Ok(url) = tauri::Url::parse(uri) else { return false };
    match url.scheme() {
        "tauri" => true,
        "http" | "https" => url.host_str().is_some_and(bundled_app_host) && url.username().is_empty() && url.password().is_none(),
        _ => false,
    }
}

/// Runs on every document of a tab or the rail, after Tauri's own scripts. It does nothing on bundled
/// pages. On other pages it removes what WebView2 itself exposes (`window.chrome.webview`); Tauri's own
/// globals are never defined there (see `vendor/wry`, HUB_HOST_SCRIPT_GUARD).
pub const HOST_TRACE_SCRUB: &str = "(function(){try{var h=location.hostname;if(location.protocol==='tauri:'||h==='tauri.localhost'||h==='ipc.localhost')return;var c=window.chrome;if(c&&c.webview){try{delete c.webview}catch(e){}if(c.webview){try{Object.defineProperty(c,'webview',{value:undefined,configurable:true})}catch(e){}}}}catch(e){}})();";

/// Permission kinds a tab may prompt for: microphone 1, camera 2, geolocation 3, notifications 4,
/// clipboard read 6. Everything else (sensors, auto-downloads, file access, autoplay, local fonts,
/// MIDI sysex, window management, unknown) is denied without asking.
pub fn prompt_kind_allowed(kind: i32) -> bool { matches!(kind, 1 | 2 | 3 | 4 | 6) }

fn web_origin(raw: &str) -> Option<(String, String, u16)> {
    let url = tauri::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") { return None; }
    Some((url.scheme().to_owned(), url.host_str()?.trim_end_matches('.').to_ascii_lowercase(), url.port_or_known_default()?))
}

/// HTTP auth prompts are answered only for the page the user is looking at, never for a subresource
/// or frame from another origin.
pub fn basic_auth_allowed(request_uri: &str, top_level_uri: &str) -> bool {
    matches!((web_origin(request_uri), web_origin(top_level_uri)), (Some(a), Some(b)) if a == b)
}

/// Height (logical px) of the app-drawn strip kept above a page that went fullscreen. The bundled UI
/// shows the page origin and how to leave there; the page cannot draw over it.
pub const FULLSCREEN_STRIP_LOGICAL: f64 = 28.0;

/// (top offset, height) in physical pixels for a fullscreen page in a window `height` tall.
pub fn fullscreen_page_band(height: u32, scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let strip = ((FULLSCREEN_STRIP_LOGICAL * scale).round() as u32).min(height / 2);
    (strip, height - strip)
}

/// Bundled pages (new tab page) load in a tab only when the app started it: one use, a few seconds.
pub struct AppNavigation(Mutex<Vec<(u64, Instant)>>);
const APP_NAVIGATION_TTL: Duration = Duration::from_secs(5);

impl AppNavigation {
    pub const fn new() -> Self { Self(Mutex::new(Vec::new())) }
    pub fn allow_once(&self, tab: u64) { self.allow_once_at(tab, Instant::now()); }
    pub fn take(&self, tab: u64) -> bool { self.take_at(tab, Instant::now()) }
    fn allow_once_at(&self, tab: u64, now: Instant) {
        if let Ok(mut list) = self.0.lock() {
            list.retain(|(id, at)| *id != tab && now.duration_since(*at) < APP_NAVIGATION_TTL);
            list.push((tab, now));
        }
    }
    fn take_at(&self, tab: u64, now: Instant) -> bool {
        let Ok(mut list) = self.0.lock() else { return false };
        let found = list.iter().position(|(id, at)| *id == tab && now.duration_since(*at) < APP_NAVIGATION_TTL);
        list.retain(|(_, at)| now.duration_since(*at) < APP_NAVIGATION_TTL);
        match found { Some(_) => { list.retain(|(id, _)| *id != tab); true } None => false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hubs() -> Vec<String> { vec!["https://hub.jkamma.com".into(), "http://127.0.0.1:3020".into(), "https://other-hub.example".into()] }

    #[test]
    fn hub_tabs_get_their_own_profile_by_origin() {
        assert_ne!(BROWSER_HUB_PROFILE_ID, BROWSER_PROFILE_ID);
        assert_eq!(TabProfile::Hub.profile_id(), BROWSER_HUB_PROFILE_ID);
        assert_eq!(TabProfile::Web.profile_id(), BROWSER_PROFILE_ID);
        for hub in hubs() { assert_eq!(profile_for_origin(&hub, &hubs()), TabProfile::Hub, "{hub}"); }
        for web in ["https://example.com", "https://hub.jkamma.com.evil.example", "http://hub.jkamma.com", "https://accounts.google.com", "null", ""] {
            assert_eq!(profile_for_origin(web, &hubs()), TabProfile::Web, "{web}");
        }
    }

    #[test]
    fn crossing_the_profile_boundary_moves_into_a_new_tab() {
        use NavigationRoute::*;
        let h = hubs();
        assert_eq!(route_navigation(TabProfile::Hub, "https://hub.jkamma.com", &h), Stay);
        assert_eq!(route_navigation(TabProfile::Hub, "https://other-hub.example", &h), Stay);
        assert_eq!(route_navigation(TabProfile::Web, "https://example.com", &h), Stay);
        assert_eq!(route_navigation(TabProfile::Hub, "https://example.com", &h), NewTab(TabProfile::Web));
        assert_eq!(route_navigation(TabProfile::Web, "https://hub.jkamma.com", &h), NewTab(TabProfile::Hub));
        assert_eq!(route_navigation(TabProfile::Web, "http://127.0.0.1:3020", &h), NewTab(TabProfile::Hub));
        // Google sign-in stays inside a Hub tab, and a normal tab visiting it stays normal.
        for sign_in in HUB_SIGN_IN_ORIGINS {
            assert_eq!(route_navigation(TabProfile::Hub, sign_in, &h), Stay);
            assert_eq!(route_navigation(TabProfile::Web, sign_in, &h), Stay);
        }
    }

    #[test]
    fn only_plain_web_origins_can_be_named_as_hubs() {
        assert_eq!(hub_origin_acceptable("https://other-hub.example/posts/1?x#y").as_deref(), Some("https://other-hub.example"));
        assert_eq!(hub_origin_acceptable("http://127.0.0.1:3030/").as_deref(), Some("http://127.0.0.1:3030"));
        for bad in ["http://other-hub.example", "https://u:p@other-hub.example", "https://tauri.localhost", "http://ipc.localhost",
            "https://accounts.google.com", "file:///c:/x", "javascript:alert(1)", "data:text/html,x", "not a url"] {
            assert_eq!(hub_origin_acceptable(bad), None, "{bad}");
        }
    }

    #[test]
    fn hub_profile_tabs_get_no_ipc() {
        // Hub-profile tabs are ordinary tab webviews: no capability grants remote origins IPC or names a tab.
        for (name, text) in [
            ("default", include_str!("../capabilities/default.json")),
            ("main-window-chrome", include_str!("../capabilities/main-window-chrome.json")),
        ] {
            let json: serde_json::Value = serde_json::from_str(text).unwrap();
            assert!(json.get("remote").is_none(), "{name} must not grant remote origins IPC");
            assert!(json.get("webviews").is_none(), "{name} must not scope by webview");
            assert!(!text.contains("browser-tab"), "{name} must not name a tab webview");
        }
        assert!(!include_str!("../tauri.conf.json").contains("dangerousRemoteDomainIpcAccess"));
        // Both profiles come from the same tab builder, which installs the host scrub and the hardening.
        let builder = include_str!("browser_window.rs");
        let start = builder.find("fn build_tab_webview(").unwrap();
        let body = &builder[start..start + builder[start..].find("\nfn ").unwrap()];
        assert!(body.contains(".profile_identifier(profile.profile_id())"));
        assert!(body.contains("initialization_script_for_all_frames(crate::browser_hardening::HOST_TRACE_SCRUB)"));
        assert_eq!(body.matches("profile_identifier(").count(), 1);
    }

    #[test]
    fn runtime_floor_compares_numerically() {
        for (v, ok) in [("157.0.4341.46", true), ("157.0.4341.45", false), ("158.0.4370.45", true), ("157.0.4341.100", true), ("99.0.0.0", false), ("157.0.4342.0", true), ("156.9.9999.9999", false), ("", false), ("abc", false), ("157", false)] {
            assert_eq!(version_at_least(v, WEBVIEW2_FLOOR), ok, "{v}");
        }
        assert!(!runtime_version_ok(None));
        assert!(runtime_version_ok(Some("158.0.4370.45")));
    }

    #[test]
    fn external_launches_are_never_allowed() {
        for uri in ["ms-msdt:/id PCWDiagnostic", "search-ms:query=a&crumb=location:\\\\evil\\share", "mailto:a@example.com", "steam://run/1", "file:///C:/Windows/System32/calc.exe", "javascript:alert(1)", "https://example.com", "ms-officecmd:x", "zoommtg://x", ""] {
            assert!(!external_scheme_launch_allowed(uri), "{uri}");
        }
    }

    #[test]
    fn frames_load_only_web_and_inert_documents() {
        for uri in ["https://example.com/embed", "http://example.com/", "about:blank", "about:srcdoc", "data:text/html,hi", "blob:https://example.com/1"] {
            assert!(frame_navigation_allowed(uri), "{uri}");
        }
        for uri in ["http://tauri.localhost/newtab.html", "https://tauri.localhost/index.html", "http://ipc.localhost/x", "http://TAURI.localhost./newtab.html", "tauri://localhost/index.html", "file:///C:/a.html", "javascript:alert(1)", "ms-msdt:x", "mailto:a@b.c", "about:config", "https://u:p@example.com/", "chrome://settings", "edge://settings", "ftp://example.com/", "not a url"] {
            assert!(!frame_navigation_allowed(uri), "{uri}");
        }
    }

    #[test]
    fn only_bundled_pages_keep_host_messaging() {
        for uri in ["http://tauri.localhost/newtab.html", "https://tauri.localhost/index.html", "http://TAURI.localhost./x", "http://ipc.localhost/x", "tauri://localhost/index.html"] {
            assert!(navigation_is_bundled(uri), "{uri}");
        }
        for uri in ["https://example.com/", "http://tauri.localhost.evil.example/", "http://evil.example/tauri.localhost", "https://u:p@tauri.localhost/", "http://localhost/", "http://127.0.0.1:3020/", "about:blank", "data:text/html,hi", "file:///C:/a.html", "javascript:1", "not a url", ""] {
            assert!(!navigation_is_bundled(uri), "{uri}");
        }
        assert!(bundled_app_host("tauri.localhost") && bundled_app_host("IPC.localhost.") && !bundled_app_host("example.com"));
    }

    #[test]
    fn vendored_wry_runs_tauri_scripts_only_on_the_bundled_origin() {
        // Tauri 2.13 defines isTauri / __TAURI_INTERNALS__ / window.ipc as non-configurable, for every document,
        // with no per-webview opt-out, so a later script cannot remove them. The patched wry wraps them in an
        // origin guard instead. Fail loudly if the patch or the pinned version goes away.
        let manifest = include_str!("../Cargo.toml");
        assert!(manifest.contains("[patch.crates-io]") && manifest.contains("wry = { path = \"../vendor/wry\" }"));
        let wry = include_str!("../../vendor/wry/src/webview2/mod.rs");
        assert!(wry.contains("HUB_HOST_SCRIPT_GUARD"));
        for marker in ["\"__TAURI\"", "\"isTauri\"", "\"'ipc'\"", "tauri.localhost", "ipc.localhost", "tauri:"] {
            assert!(wry.contains(marker), "{marker}");
        }
        let vendored = include_str!("../../vendor/wry/Cargo.toml");
        assert!(vendored.contains("name = \"wry\"") && vendored.contains("version = \"0.58.2\""));
        let lock = include_str!("../Cargo.lock");
        assert!(lock.contains("name = \"wry\"\nversion = \"0.58.2\""));
        // The guard hosts must match the policy above.
        assert!(HOST_TRACE_SCRUB.contains("tauri.localhost") && HOST_TRACE_SCRUB.contains("ipc.localhost"));
    }

    #[test]
    fn nested_blob_origin_does_not_overflow() {
        let nested = format!("{}https://example.com/x", "blob:".repeat(20_000));
        // Parsing alone must be safe; the policy never asks for the origin of a blob URL.
        assert!(frame_navigation_allowed(&nested));
        assert!(!basic_auth_allowed(&nested, "https://example.com/"));
    }

    #[test]
    fn only_five_permission_kinds_may_prompt() {
        for kind in [1, 2, 3, 4, 6] { assert!(prompt_kind_allowed(kind), "{kind}"); }
        // 5 sensors, 7 automatic downloads, 8 file read/write, 9 autoplay, 10 local fonts, 11 MIDI sysex, 12 window management
        for kind in [0, 5, 7, 8, 9, 10, 11, 12, 13, -1, 99] { assert!(!prompt_kind_allowed(kind), "{kind}"); }
    }

    #[test]
    fn basic_auth_needs_the_top_level_origin() {
        assert!(basic_auth_allowed("https://example.com/private", "https://example.com/"));
        assert!(basic_auth_allowed("https://EXAMPLE.com:443/a", "https://example.com/b"));
        for (req, top) in [("https://evil.example/", "https://example.com/"), ("http://example.com/", "https://example.com/"), ("https://example.com:8443/", "https://example.com/"), ("https://sub.example.com/", "https://example.com/"), ("https://example.com/", ""), ("ftp://example.com/", "https://example.com/")] {
            assert!(!basic_auth_allowed(req, top), "{req} {top}");
        }
    }

    #[test]
    fn fullscreen_page_never_covers_the_origin_strip() {
        assert_eq!(fullscreen_page_band(1200, 1.0), (28, 1172));
        assert_eq!(fullscreen_page_band(1200, 1.5), (42, 1158));
        assert_eq!(fullscreen_page_band(1200, f64::NAN), (28, 1172));
        assert_eq!(fullscreen_page_band(1200, -2.0), (28, 1172));
        let (y, h) = fullscreen_page_band(40, 3.0);
        assert!(y > 0 && y + h == 40 && h >= 20);
        assert_eq!(fullscreen_page_band(0, 1.0), (0, 0));
    }

    #[test]
    fn app_navigation_is_one_shot_and_expires() {
        let nav = AppNavigation::new();
        let t0 = Instant::now();
        assert!(!nav.take_at(1, t0));
        nav.allow_once_at(1, t0);
        assert!(!nav.take_at(2, t0));
        assert!(nav.take_at(1, t0 + Duration::from_secs(1)));
        assert!(!nav.take_at(1, t0 + Duration::from_secs(1)));
        nav.allow_once_at(3, t0);
        assert!(!nav.take_at(3, t0 + Duration::from_secs(6)));
    }

    #[test]
    fn bundled_csp_forbids_framing_and_subframes_get_no_ipc() {
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains("frame-ancestors 'none'"));
        // Tauri 2.13 registers its IPC and invoke scripts with for_main_frame_only: true (manager/webview.rs),
        // and the frame navigation filter above refuses bundled hosts for every external page's subframes.
        assert!(!frame_navigation_allowed("http://tauri.localhost/index.html"));
    }
}
