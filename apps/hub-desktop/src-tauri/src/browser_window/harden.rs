//! WebView2 wiring for the 2026-12-04 hardening of tabs and the rail. Policy is in `browser_hardening.rs`.
//! A required interface that cannot be reached closes the view; nothing falls back to defaults.

use super::*;
use crate::browser_hardening as policy;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::take_pwstr;
use windows_core::{Interface, PWSTR};

fn runtime_version() -> Option<String> {
    let mut raw = PWSTR::null();
    unsafe { GetAvailableCoreWebView2BrowserVersionString(windows_core::PCWSTR::null(), &mut raw).ok()?; }
    let text = take_pwstr(raw);
    (!text.is_empty()).then_some(text)
}

/// Read once. External pages load only on a runtime at or above the floor; local UI is unaffected.
pub(super) fn runtime_ok() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| policy::runtime_version_ok(runtime_version().as_deref()))
}

fn top_url(id: u64) -> String {
    if rail::is_rail_id(id) { rail::info().url }
    else { with_tabs(|state| state.tabs.iter().find(|tab| tab.id == id).map(|tab| tab.url.clone())).flatten().unwrap_or_default() }
}

unsafe fn watch_frame(frame: ICoreWebView2Frame) -> windows_core::Result<()> {
    let navigation = webview2_com::FrameNavigationStartingEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut uri = PWSTR::null(); args.Uri(&mut uri)?;
        if !policy::frame_navigation_allowed(&take_pwstr(uri)) { args.SetCancel(true)?; }
        Ok(())
    }));
    frame.cast::<ICoreWebView2Frame2>()?.add_NavigationStarting(&navigation, &mut 0)?;
    let nested = webview2_com::FrameChildFrameCreatedEventHandler::create(Box::new(|_, args| {
        if let Some(child) = args.and_then(|args| args.Frame().ok()) { unsafe { watch_frame(child)?; } }
        Ok(())
    }));
    // Nested frames are covered when the runtime supports it; CSP frame-ancestors still covers the rest.
    if let Ok(frame7) = frame.cast::<ICoreWebView2Frame7>() { frame7.add_FrameCreated(&nested, &mut 0)?; }
    Ok(())
}

unsafe fn install_core(core: ICoreWebView2, id: u64) -> windows_core::Result<()> {
    // No autofill, no password manager on pages in tabs or the rail.
    let settings = core.Settings()?.cast::<ICoreWebView2Settings4>()?;
    settings.SetIsGeneralAutofillEnabled(false)?;
    settings.SetIsPasswordAutosaveEnabled(false)?;

    // External pages get no WebView2 web messages and no host objects (window.chrome.webview). Bundled
    // pages (newtab.html) keep them. The setting is applied as each top-level navigation starts.
    let messaging = webview2_com::NavigationStartingEventHandler::create(Box::new(|sender, args| {
        let (Some(sender), Some(args)) = (sender, args) else { return Ok(()) };
        let mut uri = PWSTR::null(); args.Uri(&mut uri)?;
        let bundled = policy::navigation_is_bundled(&take_pwstr(uri));
        let settings = unsafe { sender.Settings()? };
        unsafe {
            settings.SetIsWebMessageEnabled(bundled)?;
            settings.SetAreHostObjectsAllowed(bundled)?;
        }
        Ok(())
    }));
    core.add_NavigationStarting(&messaging, &mut 0)?;

    // Pages never start another program (ms-msdt:, search-ms:, mailto:, steam:, ...).
    let launching = webview2_com::LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut uri = PWSTR::null(); args.Uri(&mut uri)?;
        if !policy::external_scheme_launch_allowed(&take_pwstr(uri)) { args.SetCancel(true)?; }
        Ok(())
    }));
    core.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(&launching, &mut 0)?;

    // Subframes may load web content only.
    let frames = webview2_com::FrameCreatedEventHandler::create(Box::new(|_, args| {
        if let Some(frame) = args.and_then(|args| args.Frame().ok()) { unsafe { watch_frame(frame)?; } }
        Ok(())
    }));
    core.cast::<ICoreWebView2_4>()?.add_FrameCreated(&frames, &mut 0)?;

    // A bad certificate is never bypassed.
    let certificate = webview2_com::ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args { args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?; }
        Ok(())
    }));
    core.cast::<ICoreWebView2_14>()?.add_ServerCertificateErrorDetected(&certificate, &mut 0)?;

    // HTTP auth only for the page the user is looking at.
    let auth = webview2_com::BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut uri = PWSTR::null(); args.Uri(&mut uri)?;
        if !policy::basic_auth_allowed(&take_pwstr(uri), &top_url(id)) { args.SetCancel(true)?; }
        Ok(())
    }));
    core.cast::<ICoreWebView2_10>()?.add_BasicAuthenticationRequested(&auth, &mut 0)?;
    Ok(())
}

pub(super) fn install(app: &AppHandle, view: &tauri::Webview, id: u64) {
    let (handle, closing) = (app.clone(), view.clone());
    let queued = view.with_webview(move |platform| unsafe {
        let ok = platform.controller().CoreWebView2().and_then(|core| install_core(core, id)).is_ok();
        if !ok { fail(&handle, closing); }
    });
    if queued.is_err() { fail(app, view.clone()); }
}

fn fail(app: &AppHandle, view: tauri::Webview) {
    let _ = app.emit_to(MAIN_LABEL, "browser-operation-error", "browser_hardening_unavailable");
    // with_webview holds the runtime's window lock during its callback, so close from another thread.
    std::thread::spawn(move || { let _ = protection::close(&view); });
}

/// The bundled main window also turns autofill and password saving off.
pub(crate) fn harden_main(window: &tauri::WebviewWindow) {
    let _ = window.with_webview(|platform| unsafe {
        let Ok(settings) = platform.controller().CoreWebView2().and_then(|core| core.Settings()).and_then(|s| s.cast::<ICoreWebView2Settings4>()) else { return };
        let _ = settings.SetIsGeneralAutofillEnabled(false);
        let _ = settings.SetIsPasswordAutosaveEnabled(false);
    });
    // Calls (docs/hub-calls/DESIGN.md): the bundled page may use the microphone and camera only while a call is open
    // (`dm_call_media`), answered here without a prompt and never saved in the profile. Every other permission kind keeps
    // its existing handling.
    let _ = window.with_webview(|platform| unsafe {
        let Ok(core) = platform.controller().CoreWebView2() else { return };
        let handler = webview2_com::PermissionRequestedEventHandler::create(Box::new(|_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
            args.PermissionKind(&mut kind)?;
            let mut uri = PWSTR::null();
            args.Uri(&mut uri)?;
            let uri = take_pwstr(uri);
            if let Some(allow) = crate::dm_call::media_permission(kind.0, &uri, crate::dm_call::media_open()) {
                if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                    args3.SetSavesInProfile(false)?;
                }
                args.SetState(if allow { COREWEBVIEW2_PERMISSION_STATE_ALLOW } else { COREWEBVIEW2_PERMISSION_STATE_DENY })?;
            }
            Ok(())
        }));
        let _ = core.add_PermissionRequested(&handler, &mut 0);
    });
}
