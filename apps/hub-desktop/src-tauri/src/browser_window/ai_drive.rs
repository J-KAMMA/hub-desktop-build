//! The in-app browser as a tool surface for a harness run (`hub_browser`, see `pi_tools.rs`).
//!
//! This file only moves things: it navigates the active tab, reads the visible page and finds, clicks or fills ONE element
//! the caller names. Every permission decision (http capability, refused controls, credential fields, per-call approval)
//! is made in `pi_tools.rs` before `act` is ever called; nothing here asks or decides. The page is untrusted: whatever it
//! reports about itself is data, and `act` re-checks that the page origin and the element's label are the ones the
//! operator approved, so a page that rearranged itself after the approval cannot receive the click.
//!
//! Only the active, non-private tab is driven, and never a Hub page (the Hub origin is blocked for navigation and refused
//! here for reading, so a run cannot read or click inside the signed-in app through the browser).
use super::{active_tab_url, active_webview, browser_eval, eval_value, is_hub_page, with_tabs};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tauri::AppHandle;

/// Characters of visible page text returned to the model.
pub(crate) const MAX_TEXT_CHARS: usize = 20_000;
/// Interactive elements listed after the text.
pub(crate) const MAX_ELEMENTS: usize = 80;
const LOAD_WAIT: Duration = Duration::from_secs(10);

/// The active tab, if the run may touch it: a live, non-private page that is not a Hub page.
fn drivable() -> Result<(), String> {
    let state = with_tabs(|state| {
        state.tabs.iter().find(|tab| tab.id == state.active).map(|tab| (tab.private, tab.discarded, tab.url.clone()))
    }).flatten();
    let Some((private, discarded, url)) = state else { return Err("browser_unavailable".into()) };
    if private { return Err("browser_private_tab".into()); }
    if discarded { return Err("tab_discarded".into()); }
    if let Ok(parsed) = tauri::Url::parse(&url) {
        if is_hub_page(&parsed) { return Err("hub_origin_blocked".into()); }
    }
    Ok(())
}

fn loading() -> bool {
    with_tabs(|state| state.tabs.iter().find(|tab| tab.id == state.active).is_some_and(|tab| tab.loading)).unwrap_or(false)
}

/// Waits (bounded) until the active tab has stopped loading.
async fn settle() {
    let start = Instant::now();
    tokio::time::sleep(Duration::from_millis(300)).await;
    while loading() && start.elapsed() < LOAD_WAIT {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
}

/// Opens `url` in the active tab. The URL was already restricted to http(s) by the caller and is checked again by
/// `browser_navigate` (which also refuses Hub pages). With no browser tab yet, the window is asked to open the browser.
pub(crate) async fn open(app: &AppHandle, url: &str) -> Result<(), String> {
    match super::browser_navigate(app.clone(), url.to_owned()) {
        Ok(()) => {}
        Err(error) if error == "browser_unavailable" => {
            super::show_browser(Some(url.to_owned()));
            // The window enters the browser and loads the page itself; wait for a tab to appear.
            let start = Instant::now();
            while active_webview(app).is_none() && start.elapsed() < LOAD_WAIT {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            if active_webview(app).is_none() { return Err("browser_unavailable".into()); }
        }
        Err(error) => return Err(error),
    }
    settle().await;
    drivable()
}

pub(crate) async fn back(app: &AppHandle) -> Result<(), String> {
    drivable()?;
    super::browser_back(app.clone())?;
    settle().await;
    Ok(())
}

/// Shared by the page scripts: visible interactive elements in document order, and how each is described.
const COMMON: &str = r#"
const SEL = 'a[href],button,input,select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=menuitem],[role=tab],[role=switch],[contenteditable=""],[contenteditable=true]';
const vis = (e) => { const r = e.getBoundingClientRect(); const s = getComputedStyle(e); return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none'; };
const clean = (v) => String(v == null ? '' : v).replace(/\s+/g, ' ').trim().slice(0, 80);
const btn = (e) => e.tagName === 'INPUT' && ['button', 'submit', 'reset', 'image'].includes((e.type || '').toLowerCase());
const label = (e) => clean(e.getAttribute('aria-label') || (btn(e) ? e.value : '') || e.innerText || e.placeholder || e.title || e.alt || e.name || e.id);
const all = () => [...document.querySelectorAll(SEL)].filter(vis);
const describe = (e, i) => { const f = e.form || e.closest('form'); return {
  i, tag: e.tagName.toLowerCase(), role: clean(e.getAttribute('role')), type: (e.type || '').toLowerCase(),
  label: label(e), name: clean(e.name), id: clean(e.id), placeholder: clean(e.placeholder), aria: clean(e.getAttribute('aria-label')),
  autocomplete: clean(e.getAttribute('autocomplete')).toLowerCase(), href: e.href ? String(e.href).slice(0, 300) : '',
  action: f && f.action ? String(f.action).slice(0, 300) : '', formPassword: !!(f && f.querySelector('input[type=password]')),
  formCard: !!(f && f.querySelector('input[autocomplete^=cc-],input[name*=card i],input[name*=cvv i],input[name*=cvc i]')),
  editable: e.tagName === 'TEXTAREA' || e.isContentEditable === true || (e.tagName === 'INPUT' && !btn(e)),
}; };
const resolve = (target) => { const list = all();
  if (typeof target === 'number') return list[target - 1] ? [list[target - 1], target] : null;
  const want = clean(target).toLowerCase(); if (!want) return null;
  let at = list.findIndex((e) => label(e).toLowerCase() === want); if (at < 0) at = list.findIndex((e) => label(e).toLowerCase().includes(want));
  return at < 0 ? null : [list[at], at + 1]; };
"#;

fn script(body: &str, args: &Value) -> String {
    format!("(() => {{ const A = {args}; {COMMON} {body} }})()")
}

async fn run(app: &AppHandle, source: String) -> Result<Value, String> {
    let raw = browser_eval(app.clone(), None, source).await?;
    match eval_value(&raw)? {
        Value::String(json) => serde_json::from_str(&json).map_err(|_| "browser_bad_result".to_owned()),
        other => Ok(other),
    }
}

/// URL, origin, title, visible text (capped) and the interactive element list of the active tab.
pub(crate) async fn read(app: &AppHandle) -> Result<Value, String> {
    drivable()?;
    let mut page = run(app, script(
        "return JSON.stringify({ url: location.href, origin: location.origin, title: document.title.slice(0, 200), \
         text: (document.body ? document.body.innerText : '').slice(0, 40000), \
         elements: all().slice(0, A.max).map((e, n) => describe(e, n + 1)) });",
        &json!({ "max": MAX_ELEMENTS }),
    )).await?;
    // The page may have navigated to a Hub page or away while the script ran.
    if let Some(url) = page["url"].as_str().and_then(|url| tauri::Url::parse(url).ok()) {
        if is_hub_page(&url) || !matches!(url.scheme(), "http" | "https") { return Err("hub_origin_blocked".into()); }
    }
    if let Some(text) = page["text"].as_str() {
        let capped: String = text.chars().take(MAX_TEXT_CHARS).collect();
        page["text"] = Value::String(capped);
    }
    Ok(page)
}

/// Describes ONE element (by its number from the last read, or by its label) without touching it.
pub(crate) async fn describe(app: &AppHandle, target: &Value) -> Result<Value, String> {
    drivable()?;
    let found = run(app, script(
        "const hit = resolve(A.target); if (!hit) return JSON.stringify({ error: 'browser_target_not_found' }); \
         return JSON.stringify({ origin: location.origin, url: location.href, element: describe(hit[0], hit[1]) });",
        &json!({ "target": target }),
    )).await?;
    if let Some(error) = found["error"].as_str() { return Err(error.to_owned()); }
    Ok(found)
}

/// Clicks (`text` is None) or fills (`text` is Some) element `index`, but only if the page is still on `origin` and the
/// element still carries `label`: the facts the operator approved. Fills replace the field's content.
pub(crate) async fn act(app: &AppHandle, index: u64, label: &str, origin: &str, text: Option<&str>) -> Result<Value, String> {
    drivable()?;
    let result = run(app, script(
        "if (location.origin !== A.origin) return JSON.stringify({ error: 'browser_origin_changed' }); \
         const hit = resolve(A.index); if (!hit || label(hit[0]) !== A.label) return JSON.stringify({ error: 'browser_target_changed' }); \
         const e = hit[0]; e.scrollIntoView({ block: 'center' }); \
         if (A.text === null) { e.click(); } else { e.focus(); \
           if (e.isContentEditable) { e.textContent = A.text; } else { \
             const proto = e.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; \
             Object.getOwnPropertyDescriptor(proto, 'value').set.call(e, A.text); } \
           e.dispatchEvent(new Event('input', { bubbles: true })); e.dispatchEvent(new Event('change', { bubbles: true })); } \
         return JSON.stringify({ ok: true });",
        &json!({ "index": index, "label": label, "origin": origin, "text": text }),
    )).await?;
    if let Some(error) = result["error"].as_str() { return Err(error.to_owned()); }
    settle().await;
    Ok(json!({ "url": active_tab_url().unwrap_or_default() }))
}
