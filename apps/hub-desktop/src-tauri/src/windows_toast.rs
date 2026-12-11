//! Windows toast for new notifications and DMs (2026-12-05, owner request).
//!
//! The window decides when (`ui/windows-toast.mjs`); this module only builds a fixed, count-only
//! payload and routes a click back as an event. A toast never carries DM text, sender names, post
//! content or ids: the body is a count, and the only routing datum is the kind tag, held in the
//! click closure. Focus Assist / Do Not Disturb is handled by Windows itself (the toast goes
//! quietly to the Action Center); nothing here detects it.
//!
//! Toasts from an unpackaged exe show only when the process AUMID equals the AUMID on the Start
//! Menu shortcut (`install-local.ps1` writes `System.AppUserModel.ID` = the tauri identifier).
use tauri::{AppHandle, Emitter, Manager, Webview};

/// Same value as `identifier` in tauri.conf.json (a test pins it) and as the shortcut property.
pub const APP_USER_MODEL_ID: &str = "com.jkamma.hub";
/// Event the main window listens to; payload is the kind tag only.
pub const ACTIVATED_EVENT: &str = "hub-toast-activated";
const TITLE: &str = "Hub";
const MAX_SHOWN: u32 = 99;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Notifications,
    Messages,
}

impl ToastKind {
    pub fn parse(tag: &str) -> Option<Self> {
        match tag {
            "notifications" => Some(Self::Notifications),
            "messages" => Some(Self::Messages),
            _ => None,
        }
    }
    pub fn tag(self) -> &'static str {
        match self {
            Self::Notifications => "notifications",
            Self::Messages => "messages",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ToastPayload {
    pub title: &'static str,
    pub body: String,
    pub kind: ToastKind,
}

/// Count-only content. `None` for zero: there is nothing to say.
pub fn build_payload(kind: ToastKind, count: u32) -> Option<ToastPayload> {
    if count == 0 {
        return None;
    }
    let shown = if count > MAX_SHOWN { format!("{MAX_SHOWN}+") } else { count.to_string() };
    let body = match kind {
        ToastKind::Notifications => format!("新しい通知 {shown}件"),
        ToastKind::Messages => format!("新しいメッセージ {shown}件"),
    };
    Some(ToastPayload { title: TITLE, body, kind })
}

/// What a click emits: `(event name, payload)`. The payload is only the kind tag.
pub fn activation_route(kind: ToastKind) -> (&'static str, &'static str) {
    (ACTIVATED_EVENT, kind.tag())
}

/// Called once at startup, before any window. Without it the toast is attributed to the exe path
/// (or to PowerShell) instead of the shortcut that carries the same AUMID.
#[cfg(windows)]
pub fn init_process_app_id() {
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    let wide: Vec<u16> = APP_USER_MODEL_ID.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
    let result = unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) };
    if result < 0 {
        eprintln!("toast_app_id_unavailable");
    }
}
#[cfg(not(windows))]
pub fn init_process_app_id() {}

/// Scheme the toast launches. An in-process `Activated` handler never fires for a click in the
/// Action Center on an unpackaged app (no COM activator), so the toast carries a protocol launch
/// instead: Windows starts `hub-local-runner.exe "hub-desktop://toast/<kind>"` (registered per
/// user by `install-local.ps1`), and that second process hands the kind tag to the running one
/// over the loopback port, as for `/show`. The URL holds the kind tag and nothing else.
pub const LAUNCH_SCHEME: &str = "hub-desktop";

pub fn launch_url(kind: ToastKind) -> String {
    format!("{LAUNCH_SCHEME}://toast/{}", kind.tag())
}

/// The kind in a launch URL, from the process arguments. Anything else yields `None`.
pub fn kind_from_args<I: IntoIterator<Item = String>>(args: I) -> Option<ToastKind> {
    let prefix = format!("{LAUNCH_SCHEME}://toast/");
    args.into_iter().find_map(|arg| {
        let rest = arg.strip_prefix(&prefix)?;
        ToastKind::parse(rest.trim_end_matches('/'))
    })
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The toast document: fixed title, count body, protocol launch. No other attribute carries data.
pub fn toast_xml(payload: &ToastPayload) -> String {
    format!(
        "<toast launch=\"{}\" activationType=\"protocol\"><visual><binding template=\"ToastGeneric\"><text id=\"1\">{}</text><text id=\"2\">{}</text></binding></visual></toast>",
        xml_escape(&launch_url(payload.kind)),
        xml_escape(payload.title),
        xml_escape(&payload.body),
    )
}

/// What a click does inside the running app: bring the window up and tell it which view to open.
pub fn open_from_activation(app: &AppHandle, kind: ToastKind) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        // The main window holds several webviews, so it is reached as a Window.
        let Some(main) = handle.get_window("main") else { return };
        let _ = main.show();
        let _ = crate::no_activate::guard(|| main.unminimize());
        let _ = crate::no_activate::guard(|| main.set_focus());
        let (event, tag) = activation_route(kind);
        let _ = handle.emit_to("main", event, tag);
    });
}

/// Second process only: let the running instance take the foreground that this click gave us.
#[cfg(windows)]
pub fn allow_running_instance_foreground() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    // SAFETY: no pointers; ASFW_ANY is the documented "any process" value.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}
#[cfg(not(windows))]
pub fn allow_running_instance_foreground() {}

/// Pure decision: the window is in front only if it is the foreground window, visible and not
/// minimized. `is_focused()` on the toolkit window stays true after a click on the desktop.
pub fn is_in_front(foreground: isize, window: isize, minimized: bool, visible: bool) -> bool {
    window != 0 && foreground == window && !minimized && visible
}

#[cfg(windows)]
fn window_is_in_front(window: &tauri::Window) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let Ok(hwnd) = window.hwnd() else { return window.is_focused().unwrap_or(false) };
    // SAFETY: no arguments; returns the current foreground HWND or null.
    let foreground = unsafe { GetForegroundWindow() } as isize;
    is_in_front(
        foreground,
        hwnd.0 as isize,
        window.is_minimized().unwrap_or(false),
        window.is_visible().unwrap_or(true),
    )
}
#[cfg(not(windows))]
fn window_is_in_front(window: &tauri::Window) -> bool {
    window.is_focused().unwrap_or(false) && !window.is_minimized().unwrap_or(false)
}

#[cfg(windows)]
fn show_toast(payload: ToastPayload) -> Result<(), String> {
    use windows::{
        core::HSTRING,
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
    };
    let build = || -> windows::core::Result<()> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(toast_xml(&payload)))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_USER_MODEL_ID))?.Show(&toast)
    };
    build().map_err(|_| "toast_unavailable".to_owned())
}
#[cfg(not(windows))]
fn show_toast(_payload: ToastPayload) -> Result<(), String> {
    Ok(())
}

/// The window already decided; Rust refuses a foreground window as a second guard. Returns whether
/// a toast was handed to Windows. Only the bundled `main` window may call this.
#[tauri::command]
pub fn windows_toast_show(_app: AppHandle, webview: Webview, kind: String, count: u32) -> Result<bool, String> {
    // A `WebviewWindow` argument fails once the browser pane adds webviews to the main window.
    if webview.label() != "main" {
        return Err("toast_not_allowed".into());
    }
    let window = webview.window();
    let Some(kind) = ToastKind::parse(&kind) else { return Err("toast_kind_unknown".into()) };
    let Some(payload) = build_payload(kind, count) else { return Ok(false) };
    if window_is_in_front(&window) {
        return Ok(false);
    }
    if !cfg!(windows) {
        return Ok(false);
    }
    show_toast(payload)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_is_a_count_in_the_fixed_wording() {
        let n = build_payload(ToastKind::Notifications, 3).unwrap();
        assert_eq!((n.title, n.body.as_str()), ("Hub", "新しい通知 3件"));
        let m = build_payload(ToastKind::Messages, 2).unwrap();
        assert_eq!(m.body, "新しいメッセージ 2件");
    }

    #[test]
    fn zero_has_no_toast_and_large_counts_are_capped() {
        assert!(build_payload(ToastKind::Messages, 0).is_none());
        assert_eq!(build_payload(ToastKind::Notifications, 100).unwrap().body, "新しい通知 99+件");
        assert_eq!(build_payload(ToastKind::Notifications, u32::MAX).unwrap().body, "新しい通知 99+件");
    }

    #[test]
    fn payload_has_nothing_but_the_count() {
        for kind in [ToastKind::Notifications, ToastKind::Messages] {
            let p = build_payload(kind, 7).unwrap();
            assert!(p.body.chars().all(|c| !c.is_ascii_alphabetic() || c == '+'));
            assert!(!p.body.contains('@') && !p.body.contains("http") && !p.body.contains(':'));
        }
    }

    #[test]
    fn only_two_kind_tags_parse() {
        assert_eq!(ToastKind::parse("notifications"), Some(ToastKind::Notifications));
        assert_eq!(ToastKind::parse("messages"), Some(ToastKind::Messages));
        for bad in ["", "dm", "Notifications", "messages ", "notifications/../x", "profile:abc"] {
            assert_eq!(ToastKind::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_click_routes_by_kind_tag_only() {
        assert_eq!(activation_route(ToastKind::Notifications), (ACTIVATED_EVENT, "notifications"));
        assert_eq!(activation_route(ToastKind::Messages), (ACTIVATED_EVENT, "messages"));
        assert_eq!(ToastKind::parse(activation_route(ToastKind::Messages).1), Some(ToastKind::Messages));
    }

    #[test]
    fn launch_url_round_trips_and_holds_only_the_kind() {
        for kind in [ToastKind::Notifications, ToastKind::Messages] {
            let url = launch_url(kind);
            assert_eq!(kind_from_args(["x.exe".to_owned(), url.clone()]), Some(kind));
            assert_eq!(kind_from_args([format!("{url}/")]), Some(kind));
        }
        for bad in ["", "hub-desktop://toast/", "hub-desktop://toast/dm", "hub-desktop://toast/messages?x=1", "hub-desktop://other/messages", "https://toast/messages", "--control-stdio"] {
            assert_eq!(kind_from_args([bad.to_owned()]), None, "{bad}");
        }
    }

    #[test]
    fn toast_xml_launches_the_protocol_and_carries_only_the_count() {
        let xml = toast_xml(&build_payload(ToastKind::Messages, 3).unwrap());
        assert!(xml.contains("launch=\"hub-desktop://toast/messages\" activationType=\"protocol\""));
        assert!(xml.contains("新しいメッセージ 3件"));
        assert_eq!(xml.matches("<text").count(), 2);
    }

    #[test]
    fn foreground_check_compares_the_window_handle() {
        assert!(is_in_front(10, 10, false, true));
        assert!(!is_in_front(11, 10, false, true), "another window is in front");
        assert!(!is_in_front(10, 10, true, true));
        assert!(!is_in_front(10, 10, false, false));
        assert!(!is_in_front(0, 0, false, true));
    }

    #[test]
    fn app_id_matches_the_tauri_identifier() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], APP_USER_MODEL_ID);
    }
}
