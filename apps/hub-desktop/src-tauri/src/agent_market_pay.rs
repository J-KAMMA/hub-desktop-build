//! Market tools for a harness run (docs/hub-harness-market/DESIGN.md section 5): `market_search`, `market_quote`,
//! `market_call`. One implementation, reached by the native Pi tools (`pi_sidecar.rs`) and by the Hub MCP tools.
//!
//! * `market_search` and `market_quote` never contact a seller and never pay. They read the public Hub catalog, the run's
//!   spend cap and a yes/no from the wallet; they never return the wallet's auto-approve limits.
//! * `market_call` is the one paid tool. Its checks run in this order: arguments, run-budget reservation, listing, 402,
//!   amount against listing maximum, hard cap and reservation, then the wallet (auto-approve or prompt), then the signature.
//!   Any failure before signing releases the reservation and sends no payment.
//!
//! Nothing here logs. No wallet address, signature, voucher, prompt or result reaches a log, the usage file or the run's
//! ledger: the ledger holds an asset symbol and an amount. Results are text for the model and are never trusted by Hub.
//!
//! Release flag: `HARNESS_MARKET_RELEASED` (a compile-time constant, off). While it is false the tools are not registered and
//! every public function here answers `market_unavailable` (tests excepted).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Map, Value};

use crate::byok::market::{self, ApiRequest, ApiTransport, AssetId, Listing, Network, Signer};
use crate::byok::market_channel::{Chain, NoChain, PayPlans};
use crate::run_budget::{Hold, Path2, RunBudget};

/// The release gate of the harness market surface (DESIGN section 8). Off until the owner says 「出す」 for it.
pub const HARNESS_MARKET_RELEASED: bool = true; // 2026-11-30 owner: 「使えるようにして」 (after the review fixes)

/// The text of a response is cut here (bytes), on a character boundary.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_QUERY_CHARS: usize = 200;
const MAX_PATH_CHARS: usize = 512;
const MAX_JSON_BYTES: usize = 256 * 1024;
const MAX_LIMIT: u64 = 20;
const DEFAULT_LIMIT: usize = 10;

/// Are the tools offered? A test build always is, so the logic can be exercised; a release build follows the constant.
pub fn released() -> bool {
    HARNESS_MARKET_RELEASED || cfg!(test)
}

/// The names of the tools, in the order they are registered.
pub const TOOL_NAMES: [&str; 3] = ["market_search", "market_quote", "market_call"];

// ------------------------------------------------------------------ per-run context

/// What the native tool dispatcher needs for one run: its spend cap and the app (the wallet prompt).
pub struct RunMarket {
    pub budget: Arc<RunBudget>,
    pub app: tauri::AppHandle,
}

static RUNS: OnceLock<Mutex<HashMap<PathBuf, Arc<RunMarket>>>> = OnceLock::new();

fn runs() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Arc<RunMarket>>> {
    RUNS.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The run that works in `workspace` gets market tools. Workspace leases make the workspace unique per live run.
pub fn attach(workspace: &Path, run: RunMarket) {
    runs().insert(workspace.to_path_buf(), Arc::new(run));
}

/// The run ended: its context goes away.
pub fn detach(workspace: &Path) {
    runs().remove(workspace);
}

/// The context of the run working in `workspace`, if market tools were enabled for it.
pub fn context_for(workspace: &Path) -> Option<Arc<RunMarket>> {
    runs().get(workspace).cloned()
}

// ------------------------------------------------------------------ the public catalog

/// The public Hub listings (a read of the Hub's public catalog; no prompt, result, wallet or spend data is sent).
#[allow(async_fn_in_trait)]
pub trait Catalog {
    /// Raw listing objects, as the Hub serves them. `query` narrows by words.
    async fn listings(&self, query: &str) -> Result<Vec<Value>, String>;
}

/// The real catalog: the Hub's `/api/market/ai-endpoints`.
pub struct HubCatalog;

impl Catalog for HubCatalog {
    async fn listings(&self, query: &str) -> Result<Vec<Value>, String> {
        let base = crate::hub_window::hub_url(None);
        let body = crate::hub_client::fetch_resource(&base, "ai_market", query, None, None, None, None, None, None).await?;
        Ok(body.get("listings").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

// ------------------------------------------------------------------ arguments

fn invalid() -> String {
    "market_request_invalid".to_owned()
}

fn object<'a>(args: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let map = args.as_object().ok_or_else(invalid)?;
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid());
    }
    Ok(map)
}

fn text<'a>(map: &'a Map<String, Value>, key: &str, max_chars: usize) -> Result<Option<&'a str>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max_chars && !s.chars().any(char::is_control) => Ok(Some(s.trim())),
        _ => Err(invalid()),
    }
}

fn listing_id(map: &Map<String, Value>) -> Result<String, String> {
    let id = text(map, "listing", 36)?.ok_or_else(invalid)?.to_ascii_lowercase();
    if id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') { Ok(id) } else { Err(invalid()) }
}

fn asset_arg(map: &Map<String, Value>) -> Result<Option<&'static str>, String> {
    match text(map, "asset", 8)? {
        None | Some("") => Ok(None),
        Some(a) => crate::run_budget::canonical_asset(a).map(Some).ok_or_else(invalid),
    }
}

fn digits(value: &Value) -> Option<u128> {
    match value {
        Value::String(s) if !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => None,
    }
}

/// The error a tool answers with: one of the stable codes of DESIGN section 5, nothing else.
pub fn stable_error(error: &str) -> String {
    match error {
        "run_budget_exhausted" | "run_budget_unset" | "market_over_listed_max" | "market_private_blocked" | "market_remote_not_allowed"
        | "approval_denied" | "market_request_invalid" | "market_unavailable" | "run_cancelled" | "market_not_released" => error.to_owned(),
        "wallet_user_rejected" => "approval_denied".to_owned(),
        "market_over_requested_max" | "market_over_approved_price" => "market_over_listed_max".to_owned(),
        "byok_invalid_request" | "market_asset_mismatch" | "market_asset_not_offered" | "market_listing_invalid" => "market_request_invalid".to_owned(),
        // The AI wallet's own refusals (switch off, no cap, over a cap, chain not allowed) are stable codes too.
        other if other.starts_with("ai_") && other.len() <= 40 && other.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') => other.to_owned(),
        _ => "market_unavailable".to_owned(),
    }
}

/// Every market tool is refused for a run started from the paired Hub panel.
fn gate(budget: &RunBudget) -> Result<(), String> {
    if !released() {
        return Err("market_unavailable".into());
    }
    if budget.is_remote() {
        return Err("market_remote_not_allowed".into());
    }
    Ok(())
}

fn kind_of(raw: &Value) -> &'static str {
    match raw.get("kind").and_then(Value::as_str) {
        Some("api") => "api",
        Some("ai") => "ai",
        _ if raw.get("type").and_then(Value::as_str) == Some("api.endpoint") => "api",
        _ => "ai",
    }
}

fn flag(raw: &Value, names: &[&str]) -> bool {
    names.iter().any(|n| raw.get(*n).and_then(Value::as_bool) == Some(true) || raw.pointer(&format!("/capabilities/{n}")).and_then(Value::as_bool) == Some(true))
}

/// Per asset symbol, the listing's declared maximum per call (atomic units, never converted).
fn assets_of(listing: &Listing) -> Vec<(&'static str, u128)> {
    AssetId::ALL
        .into_iter()
        .filter_map(|asset| listing.max_for(asset).filter(|m| *m > 0).map(|m| (crate::run_budget::canonical_asset(asset.as_str()).unwrap_or("USDC"), m)))
        .collect()
}

fn parse_listing(raw: &Value) -> Option<Listing> {
    let listing: Listing = serde_json::from_value(raw.clone()).ok()?;
    listing.id.as_deref().filter(|id| !id.is_empty())?;
    market::market_base(&listing).ok()?;
    Some(listing)
}

async fn find_listing<K: Catalog>(catalog: &K, id: &str) -> Result<(Listing, Value), String> {
    let all = catalog.listings("").await.map_err(|_| "market_unavailable".to_owned())?;
    all.into_iter()
        .find(|raw| raw.get("id").and_then(Value::as_str).is_some_and(|i| i.eq_ignore_ascii_case(id)))
        .and_then(|raw| parse_listing(&raw).map(|l| (l, raw)))
        .ok_or_else(invalid)
}

// ------------------------------------------------------------------ market_search

/// `market_search`: `{query, kind: "ai"|"api"|"any", limit: 1..20}` -> `{listings: [{id, title, kind, assets, openaiCompatible,
/// stream, tools}]}`. Public catalog only; no seller is contacted and nothing is paid.
pub async fn search<S: Signer>(args: Value, budget: &RunBudget, _signer: &S) -> Result<Value, String> {
    search_in(&HubCatalog, args, budget).await
}

pub async fn search_in<K: Catalog>(catalog: &K, args: Value, budget: &RunBudget) -> Result<Value, String> {
    gate(budget)?;
    // The search text goes to the Hub catalog: a private run sends nothing out, so it cannot search.
    if budget.is_private() {
        return Err("market_private_blocked".into());
    }
    let map = object(&args, &["query", "kind", "limit"])?;
    let query = text(map, "query", MAX_QUERY_CHARS)?.unwrap_or("").to_owned();
    let kind = text(map, "kind", 3)?.unwrap_or("any").to_owned();
    if !matches!(kind.as_str(), "ai" | "api" | "any") {
        return Err(invalid());
    }
    let limit = match map.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) if (1..=MAX_LIMIT).contains(&v) => v as usize,
            _ => return Err(invalid()),
        },
        _ => return Err(invalid()),
    };
    let raws = catalog.listings(&query).await.map_err(|_| "market_unavailable".to_owned())?;
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let mut listings = Vec::new();
    for raw in &raws {
        let Some(listing) = parse_listing(raw) else { continue };
        let this_kind = kind_of(raw);
        if kind != "any" && kind != this_kind {
            continue;
        }
        let models = raw.get("modelIds").and_then(Value::as_array).map(|m| m.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let purpose = raw.get("purpose").and_then(Value::as_str).unwrap_or("");
        let haystack = format!("{} {purpose} {models}", listing.provider_name).to_lowercase();
        if !words.iter().all(|w| haystack.contains(w.as_str())) {
            continue;
        }
        let assets: Map<String, Value> = assets_of(&listing).into_iter().map(|(a, m)| (a.to_owned(), json!(m.to_string()))).collect();
        listings.push(json!({
            "id": listing.id.clone().unwrap_or_default(),
            "title": market::clean_text(&listing.provider_name, 80),
            "kind": this_kind,
            "assets": assets,
            "openaiCompatible": this_kind == "ai",
            "stream": flag(raw, &["stream", "supportsStream", "streaming"]),
            "tools": flag(raw, &["tools", "supportsTools", "toolCalls"]),
        }));
        if listings.len() >= limit {
            break;
        }
    }
    Ok(json!({ "listings": listings }))
}

// ------------------------------------------------------------------ market_quote

/// `market_quote`: `{listing, asset?}` -> `{maxAtomic, runRemaining, autoApprove: "covered"|"prompt"|"unknown", fits}`. Reads
/// the listing, the run's cap and a yes/no from the wallet; the wallet's limits are never returned.
pub async fn quote<S: Signer>(args: Value, budget: &RunBudget, signer: &S) -> Result<Value, String> {
    quote_in(&HubCatalog, args, budget, signer).await
}

pub async fn quote_in<K: Catalog, S: Signer>(catalog: &K, args: Value, budget: &RunBudget, signer: &S) -> Result<Value, String> {
    gate(budget)?;
    let map = object(&args, &["listing", "asset"])?;
    let id = listing_id(map)?;
    let asset = asset_arg(map)?;
    let (listing, _) = find_listing(catalog, &id).await?;
    let offered = assets_of(&listing);
    let chosen: Vec<(&'static str, u128)> = offered.iter().copied().filter(|(a, _)| asset.is_none_or(|want| want == *a)).collect();
    let max_atomic: Map<String, Value> = chosen.iter().map(|(a, m)| ((*a).to_owned(), json!(m.to_string()))).collect();
    let remaining = budget.remaining();
    let fits = chosen.iter().any(|(a, m)| remaining.get(*a).copied().unwrap_or(0) >= *m);
    // Which asset a payment would use: the one asked for, else the only one this run has a cap for among those offered.
    let capped: Vec<&(&'static str, u128)> = chosen.iter().filter(|(a, _)| budget.cap(a) > 0).collect();
    let auto = match capped.as_slice() {
        [(a, m)] => match signer.auto_approve_covers(a, *m) {
            Some(true) => "covered",
            Some(false) => "prompt",
            None => "unknown",
        },
        _ => "unknown",
    };
    Ok(json!({ "maxAtomic": max_atomic, "runRemaining": budget.remaining_json(), "autoApprove": auto, "fits": fits }))
}

// ------------------------------------------------------------------ market_call

/// `market_call`: `{listing, method, path, query?, json?, asset?, maxAtomic}` -> `{status, body, paidAtomic, asset, mode,
/// runRemaining}`. The body is untrusted text (at most 64 KiB). Pays only inside the run's cap, only after the wallet's
/// confirmation (or the device's own auto-approve limits).
pub async fn call<S: Signer>(args: Value, budget: &RunBudget, signer: &S) -> Result<Value, String> {
    let nets = market::networks();
    match crate::byok::market_channel::Store::default_dir() {
        Some(store) => {
            let plans = PayPlans { chain: &crate::byok::market_channel::RpcChain, store: &store, cache: crate::byok::market_channel::info_cache() };
            call_in(&HubCatalog, &nets, |base| market::HttpApiTransport { base }, Some(&plans), args, budget, signer).await
        }
        None => call_in::<_, _, _, NoChain>(&HubCatalog, &nets, |base| market::HttpApiTransport { base }, None, args, budget, signer).await,
    }
}

/// What a `market_call` argument object means once it is checked.
struct CallArgs {
    id: String,
    method: &'static str,
    path: String,
    query: Option<Map<String, Value>>,
    json_body: Option<Value>,
    asset: Option<&'static str>,
    max_atomic: u128,
}

fn call_args(args: &Value) -> Result<CallArgs, String> {
    let map = object(args, &["listing", "method", "path", "query", "json", "asset", "maxAtomic"])?;
    let id = listing_id(map)?;
    let method = match text(map, "method", 4)?.map(str::to_ascii_uppercase).as_deref() {
        Some("GET") => "GET",
        Some("POST") => "POST",
        _ => return Err(invalid()),
    };
    let path = text(map, "path", MAX_PATH_CHARS)?.ok_or_else(invalid)?.to_owned();
    if !path.starts_with('/') {
        return Err(invalid());
    }
    let query = match map.get("query") {
        None | Some(Value::Null) => None,
        Some(Value::Object(q)) => Some(q.clone()),
        _ => return Err(invalid()),
    };
    let json_body = match map.get("json") {
        None | Some(Value::Null) => None,
        Some(v) if method == "POST" && v.to_string().len() <= MAX_JSON_BYTES => Some(v.clone()),
        _ => return Err(invalid()),
    };
    let asset = asset_arg(map)?;
    let max_atomic = map.get("maxAtomic").and_then(digits).filter(|v| *v > 0).ok_or_else(invalid)?;
    // Above the asset's own hard cap per call: refused before anything is reserved.
    if let Some(a) = asset {
        if max_atomic > market::hard_cap_of(a).unwrap_or(0) {
            return Err("market_over_listed_max".into());
        }
    }
    Ok(CallArgs { id, method, path, query, json_body, asset, max_atomic })
}

/// The asset a call pays in: the one asked for, else the single asset the run has a cap for. More than one capped asset
/// and none named is ambiguous: nothing is ever chosen by price.
fn call_asset(budget: &RunBudget, asked: Option<&'static str>) -> Result<&'static str, String> {
    if let Some(a) = asked {
        return Ok(a);
    }
    let capped: Vec<&'static str> = crate::run_budget::ASSETS.iter().copied().filter(|a| budget.cap(a) > 0).collect();
    match capped.as_slice() {
        [one] => Ok(one),
        [] => Err("run_budget_unset".into()),
        _ => Err(invalid()),
    }
}

fn clip(body: &str) -> (String, bool) {
    if body.len() <= MAX_BODY_BYTES {
        return (body.to_owned(), false);
    }
    let mut end = MAX_BODY_BYTES;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    (body[..end].to_owned(), true)
}

/// The body of `call` over any catalog, transport and chain (the real one reaches only the listing's own base URL).
#[allow(clippy::too_many_arguments)]
pub async fn call_in<K: Catalog, T: ApiTransport, S: Signer, C: Chain>(
    catalog: &K,
    nets: &[Network],
    make_transport: impl FnOnce(String) -> T,
    plans: Option<&PayPlans<'_, C>>,
    args: Value,
    budget: &RunBudget,
    signer: &S,
) -> Result<Value, String> {
    gate(budget).map_err(|e| stable_error(&e))?;
    // 1. Arguments.
    let parsed = call_args(&args).map_err(|e| stable_error(&e))?;
    if budget.is_private() {
        return Err("market_private_blocked".into());
    }
    // 2. The run's reservation: the most this call may cost, never more than the cap leaves. Nothing is sent before it.
    let asset = call_asset(budget, parsed.asset)?;
    let left = budget.remaining().get(asset).copied().unwrap_or(0);
    let wanted = parsed.max_atomic.min(left);
    if wanted == 0 {
        return Err(if budget.cap(asset) == 0 { "run_budget_unset" } else { "run_budget_exhausted" }.into());
    }
    let hold = Hold::reserve(budget, asset, wanted).map_err(|e| stable_error(&e))?;
    let outcome = paid_call(catalog, nets, make_transport, plans, &parsed, asset, budget, signer, &hold).await;
    match outcome {
        Ok(done) => {
            hold.finish_ok(done.paid);
            Ok(done.result(budget, &hold))
        }
        Err(error) => {
            hold.finish_err(&error);
            Err(stable_error(&error))
        }
    }
}

struct Done {
    status: u16,
    body: String,
    truncated: bool,
    paid: u128,
    mode: String,
}

impl Done {
    fn result(&self, budget: &RunBudget, hold: &Hold<'_>) -> Value {
        let mode = match (self.mode.as_str(), hold.path()) {
            ("exact", Some(Path2::Direct)) => "direct",
            ("exact", _) => "x402",
            ("channel", _) => "channel",
            _ => "free",
        };
        json!({
            "status": self.status,
            "body": self.body,
            "bodyTruncated": self.truncated,
            "untrusted": true,
            "paidAtomic": self.paid.to_string(),
            "asset": hold.asset(),
            "mode": mode,
            "runRemaining": budget.remaining_json(),
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn paid_call<K: Catalog, T: ApiTransport, S: Signer, C: Chain>(
    catalog: &K,
    nets: &[Network],
    make_transport: impl FnOnce(String) -> T,
    plans: Option<&PayPlans<'_, C>>,
    parsed: &CallArgs,
    asset: &'static str,
    budget: &RunBudget,
    signer: &S,
    hold: &Hold<'_>,
) -> Result<Done, String> {
    // 3. The listing (the public catalog; the seller is not contacted yet).
    let (listing, _) = find_listing(catalog, &parsed.id).await?;
    let base = market::market_base(&listing).map_err(str::to_owned)?;
    let asset_id = AssetId::parse(&asset.to_ascii_lowercase()).ok_or_else(invalid)?;
    let listed = listing.max_for(asset_id).filter(|m| *m > 0).ok_or_else(invalid)?;
    if parsed.max_atomic > listed {
        // The caller's own maximum is not allowed above what the seller lists.
        return Err("market_over_listed_max".into());
    }
    // 4. The paid request. `pay_flow` parses the 402 and judges amount <= listing maximum <= hard cap <= the reservation
    //    before the wallet is asked or anything is signed.
    // Every other asset's budget is 0, so nothing but the reserved asset can be paid. An explicit choice is set only for the
    // non-USDC assets (it would refuse an exact-only seller on a testnet); USDC is already the only asset with a budget.
    let chosen = (asset_id != AssetId::Usdc).then(|| asset_id.as_str());
    let mut prefs = market::prefs_from_ui(parsed.max_atomic.min(market::hard_cap_of("USDC").unwrap_or(0)).max(1), None, chosen, None)?;
    for other in AssetId::ALL {
        prefs.set_budget(other, if other == asset_id { parsed.max_atomic } else { 0 });
    }
    let request = ApiRequest {
        method: parsed.method.to_owned(),
        path: parsed.path.clone(),
        query: parsed.query.clone(),
        json_body: parsed.json_body.clone(),
        max_atomic: parsed.max_atomic,
        prefs: Some(prefs),
        pay_again: false,
    };
    let transport = make_transport(base);
    let out = market::request_run(nets, &transport, signer, plans, &listing, &request, Some(hold)).await?;
    let paid: u128 = out.paid_atomic.parse().unwrap_or(0);
    if paid > 0 {
        market::record_run_usage(&listing, &parsed.path, &out.paid_asset, &out.paid_atomic, &budget.run_id());
    }
    let (body, truncated) = clip(&out.body);
    Ok(Done { status: out.status, body, truncated: truncated || out.truncated, paid, mode: out.payment_mode })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byok::market::{ApiReply, Pay};
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const WALLET: &str = "0x00000000000000000000000000000000000a11ce";
    const FACTORY_FUJI: &str = "0x00000000000000000000000000000000000f4c71";
    const FUJI_USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";
    const ID: &str = "11111111-2222-3333-4444-555555555555";
    const SIGNATURE: &str = "0xdeadbeefsignature";

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agent-market-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn nets() -> Vec<Network> {
        let mut list = market::builtin_networks();
        list[1].factory = FACTORY_FUJI.into();
        list
    }

    fn payee() -> String {
        market::splitter_for(FACTORY_FUJI, SELLER).unwrap()
    }

    fn listing_raw(max: u64) -> Value {
        json!({ "id": ID, "type": "api.endpoint", "kind": "api", "providerName": "Weather API", "purpose": "forecast data",
            "baseUrl": "https://api.example.com/v1", "network": "eip155:43113", "maxPriceAtomic": max,
            "payeeAddress": payee(), "sellerAddress": SELLER, "stream": false, "tools": false })
    }

    struct Catalog1(Vec<Value>, Mutex<Vec<String>>);
    impl Catalog for Catalog1 {
        async fn listings(&self, query: &str) -> Result<Vec<Value>, String> {
            self.1.lock().unwrap().push(query.to_owned());
            Ok(self.0.clone())
        }
    }

    fn catalog(max: u64) -> Catalog1 {
        Catalog1(vec![listing_raw(max)], Mutex::new(vec![]))
    }

    fn quote_entry(amount: u128) -> Value {
        json!({ "scheme": "exact", "network": "eip155:43113", "amount": amount.to_string(), "asset": FUJI_USDC, "payTo": payee(),
            "maxTimeoutSeconds": 300, "extra": { "name": "USD Coin", "version": "2" } })
    }

    /// A seller: 402 for an unpaid request, 200 for a paid one. Counts what reached it.
    struct Seller {
        amount: u128,
        unpaid: AtomicU32,
        paid: AtomicU32,
        /// What a paid request does: reply, or stop forever (a crash), or cancel the run and fail.
        on_paid: Mutex<Option<Box<dyn Fn() -> Option<Result<ApiReply, String>> + Send + Sync>>>,
        urls: Mutex<Vec<String>>,
        bodies: Mutex<Vec<String>>,
    }
    impl Seller {
        fn new(amount: u128) -> Seller {
            Seller { amount, unpaid: AtomicU32::new(0), paid: AtomicU32::new(0), on_paid: Mutex::new(None), urls: Mutex::new(vec![]), bodies: Mutex::new(vec![]) }
        }
    }
    impl ApiTransport for &Seller {
        async fn send(&self, _method: &str, url: &str, body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
            self.urls.lock().unwrap().push(url.to_owned());
            if let Some(b) = body {
                self.bodies.lock().unwrap().push(b.to_owned());
            }
            if pay.is_none() {
                self.unpaid.fetch_add(1, Ordering::SeqCst);
                let quote = json!({ "x402Version": 2, "accepts": [quote_entry(self.amount)] });
                return Ok(ApiReply { status: 402, payment_required: Some(B64.encode(quote.to_string())), payment_response: None, payment_status: None, content_type: None, body: vec![], truncated: false, subscription: None, retry_after: None });
            }
            self.paid.fetch_add(1, Ordering::SeqCst);
            if let Some(hook) = self.on_paid.lock().unwrap().as_ref() {
                if let Some(answer) = hook() {
                    return answer;
                }
            }
            Ok(ApiReply { status: 200, payment_required: None, payment_response: None, payment_status: None, content_type: Some("application/json".into()), body: br#"{"temp":21}"#.to_vec(), truncated: false, subscription: None, retry_after: None })
        }
    }

    /// A wallet that signs nothing real: it records how often it was asked and can say no.
    struct Wallet {
        agree: bool,
        signed: AtomicU32,
        covers: Option<bool>,
        during_prompt: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    }
    impl Wallet {
        fn new(agree: bool) -> Wallet {
            Wallet { agree, signed: AtomicU32::new(0), covers: None, during_prompt: Mutex::new(None) }
        }
    }
    impl Signer for Wallet {
        async fn from_address(&self) -> Result<String, String> {
            Ok(WALLET.to_owned())
        }
        async fn sign(&self, _detail: &str, _typed: &Value) -> Result<String, String> {
            if let Some(hook) = self.during_prompt.lock().unwrap().as_ref() {
                hook();
            }
            if !self.agree {
                return Err("wallet_user_rejected".into());
            }
            self.signed.fetch_add(1, Ordering::SeqCst);
            Ok(SIGNATURE.to_owned())
        }
        fn auto_approve_covers(&self, _symbol: &str, _atomic: u128) -> Option<bool> {
            self.covers
        }
    }

    fn budget(name: &str, caps: &[(&str, u128)]) -> RunBudget {
        let caps: BTreeMap<String, u128> = caps.iter().map(|(a, v)| ((*a).to_owned(), *v)).collect();
        RunBudget::open(&dir(name), caps).unwrap()
    }

    fn call_args(max: u128) -> Value {
        json!({ "listing": ID, "method": "POST", "path": "/forecast", "query": { "q": "tokyo" }, "json": { "prompt": "SECRET-PROMPT" }, "maxAtomic": max.to_string() })
    }

    fn run_call(cat: &Catalog1, seller: &Seller, wallet: &Wallet, budget: &RunBudget, args: Value) -> Result<Value, String> {
        block(call_in::<_, _, _, NoChain>(cat, &nets(), |_| seller, None, args, budget, wallet))
    }

    #[test]
    fn the_tools_are_released_on_the_owner_decision() {
        // 2026-11-30 owner: 「使えるようにして」, after the review fixes.
        assert!(HARNESS_MARKET_RELEASED);
    }

    #[test]
    fn search_quote_and_call_work_end_to_end_and_the_run_remains_in_balance() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("happy", &[("USDC", 5_000_000)]);
        let found = block(search_in(&cat, json!({ "query": "weather", "kind": "api", "limit": 5 }), &b)).unwrap();
        assert_eq!(found["listings"][0]["id"], ID);
        assert_eq!(found["listings"][0]["assets"], json!({ "USDC": "100000" }));
        assert_eq!(found["listings"][0]["openaiCompatible"], false);
        assert_eq!(block(search_in(&cat, json!({ "query": "weather", "kind": "ai" }), &b)).unwrap()["listings"], json!([]));
        let q = block(quote_in(&cat, json!({ "listing": ID }), &b, &wallet)).unwrap();
        assert_eq!(q, json!({ "maxAtomic": { "USDC": "100000" }, "runRemaining": { "USDC": "5000000" }, "autoApprove": "unknown", "fits": true }));
        assert_eq!(seller.unpaid.load(Ordering::SeqCst) + seller.paid.load(Ordering::SeqCst), 0, "search and quote never contact the seller");
        let out = run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(out["body"], r#"{"temp":21}"#);
        assert_eq!((out["paidAtomic"].as_str(), out["asset"].as_str(), out["mode"].as_str()), (Some("10000"), Some("USDC"), Some("x402")));
        assert_eq!(out["runRemaining"], json!({ "USDC": "4990000" }));
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 1);
        assert_eq!(b.summary()["USDC"]["settled"], "10000");
        // The seller got the model's request body; nothing about the run reached it beyond that.
        assert!(seller.urls.lock().unwrap().iter().all(|u| u.starts_with("https://api.example.com/v1/forecast")));
    }

    #[test]
    fn negative_1_a_run_without_a_cap_cannot_pay_and_nothing_is_sent() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        for caps in [vec![], vec![("USDC", 0)]] {
            let b = budget("nocap", &caps);
            assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "run_budget_unset");
        }
        assert_eq!(seller.unpaid.load(Ordering::SeqCst), 0);
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn negative_2_a_402_above_the_reservation_is_refused_before_signing() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("small", &[("USDC", 5_000)]);
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "run_budget_exhausted");
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 0);
        assert_eq!(seller.paid.load(Ordering::SeqCst), 0);
        assert_eq!(b.remaining()["USDC"], 5_000, "the reservation went back");
        // A cap used up entirely is the same code, and sends nothing at all.
        let used = budget("used", &[("USDC", 5_000)]);
        let id = used.reserve("USDC", 5_000).unwrap();
        used.signed(id, 5_000).unwrap();
        used.settle(id, 5_000);
        let before = seller.unpaid.load(Ordering::SeqCst);
        assert_eq!(run_call(&cat, &seller, &wallet, &used, call_args(100_000)).unwrap_err(), "run_budget_exhausted");
        assert_eq!(seller.unpaid.load(Ordering::SeqCst), before);
    }

    #[test]
    fn negative_3_two_parallel_calls_that_together_exceed_the_cap_let_exactly_one_pay() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("race", &[("USDC", 15_000)]);
        let table = nets();
        let (one, two) = block(async {
            tokio::join!(
                call_in::<_, _, _, NoChain>(&cat, &table, |_| &seller, None, call_args(10_000), &b, &wallet),
                call_in::<_, _, _, NoChain>(&cat, &table, |_| &seller, None, call_args(10_000), &b, &wallet),
            )
        });
        assert_eq!([one.is_ok(), two.is_ok()].iter().filter(|ok| **ok).count(), 1);
        let failed = one.err().or(two.err()).unwrap();
        assert_eq!(failed, "run_budget_exhausted");
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 1);
        assert_eq!(seller.paid.load(Ordering::SeqCst), 1);
        assert_eq!(b.remaining()["USDC"], 5_000);
    }

    #[test]
    fn negative_4_there_is_no_conversion_between_assets() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("usdc-only", &[("USDC", 5_000_000)]);
        let mut jpyc = call_args(100_000);
        jpyc["asset"] = json!("JPYC");
        assert_eq!(run_call(&cat, &seller, &wallet, &b, jpyc).unwrap_err(), "run_budget_unset", "the cap is in USDC only");
        // A JPYC-only listing cannot be paid from a USDC cap.
        let mut raw = listing_raw(0);
        raw["prices"] = json!([{ "asset": "jpyc", "priceAtomic": "1000000000000000000", "maxPriceAtomic": "2000000000000000000" }]);
        let jp = Catalog1(vec![raw], Mutex::new(vec![]));
        let mut usdc = call_args(100_000);
        usdc["asset"] = json!("USDC");
        let error = run_call(&jp, &seller, &wallet, &b, usdc).unwrap_err();
        assert_eq!(error, "market_request_invalid");
        assert_eq!((seller.unpaid.load(Ordering::SeqCst), wallet.signed.load(Ordering::SeqCst)), (0, 0));
        // Two capped assets and none named: nothing is picked.
        let both = budget("both", &[("USDC", 5), ("JPYC", 5)]);
        assert_eq!(run_call(&cat, &seller, &wallet, &both, call_args(100_000)).unwrap_err(), "market_request_invalid");
    }

    #[test]
    fn negative_5_an_amount_above_the_listing_maximum_or_the_hard_cap_is_refused() {
        let (cat, seller, wallet) = (catalog(20_000), Seller::new(30_000), Wallet::new(true));
        let b = budget("over", &[("USDC", 5_000_000)]);
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(20_000)).unwrap_err(), "market_over_listed_max");
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 0);
        assert_eq!(b.remaining()["USDC"], 5_000_000);
        // The caller's own maximum above what the seller lists, and above the asset's hard cap.
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(20_001)).unwrap_err(), "market_over_listed_max");
        let mut huge = call_args(100_000_001);
        huge["asset"] = json!("USDC");
        assert_eq!(run_call(&cat, &seller, &wallet, &b, huge).unwrap_err(), "market_over_listed_max");
        assert_eq!(seller.paid.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn negative_6_a_declined_prompt_is_approval_denied_and_the_reservation_goes_back() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(false));
        let b = budget("denied", &[("USDC", 50_000)]);
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "approval_denied");
        assert_eq!(b.remaining()["USDC"], 50_000);
        assert_eq!(seller.paid.load(Ordering::SeqCst), 0);
        assert!(std::fs::read_to_string(b.ledger_path()).unwrap().contains("\"t\":\"release\""));
    }

    #[test]
    fn negative_7_the_quote_only_says_whether_the_wallet_would_prompt() {
        let cat = catalog(100_000);
        let b = budget("auto", &[("USDC", 5_000_000)]);
        let mut wallet = Wallet::new(true);
        for (covers, word) in [(Some(true), "covered"), (Some(false), "prompt"), (None, "unknown")] {
            wallet.covers = covers;
            let q = block(quote_in(&cat, json!({ "listing": ID, "asset": "USDC" }), &b, &wallet)).unwrap();
            assert_eq!(q["autoApprove"], word);
            let mut keys: Vec<&str> = q.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["autoApprove", "fits", "maxAtomic", "runRemaining"], "no budget value is returned");
        }
        // A listing that does not fit the cap says so.
        let tight = budget("tight", &[("USDC", 99_999)]);
        assert_eq!(block(quote_in(&cat, json!({ "listing": ID }), &tight, &wallet)).unwrap()["fits"], false);
    }

    #[test]
    fn negative_8_a_crash_after_the_signature_leaves_the_amount_in_doubt_and_counted() {
        let (cat, wallet) = (catalog(100_000), Wallet::new(true));
        let d = dir("crash");
        let caps: BTreeMap<String, u128> = [("USDC".to_owned(), 50_000)].into();
        let b = RunBudget::open(&d, caps.clone()).unwrap();
        // The paid request never answers: the process "dies" there, with the future dropped.
        struct Hang(&'static Seller);
        impl ApiTransport for Hang {
            async fn send(&self, m: &str, u: &str, body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
                if pay.is_some() {
                    std::future::pending::<()>().await;
                }
                ApiTransport::send(&self.0, m, u, body, pay).await
            }
        }
        let seller_ref: &'static Seller = Box::leak(Box::new(Seller::new(10_000)));
        let table = nets();
        let died = block(async { tokio::time::timeout(std::time::Duration::from_millis(200), call_in::<_, _, _, NoChain>(&cat, &table, |_| Hang(seller_ref), None, call_args(100_000), &b, &wallet)).await });
        assert!(died.is_err(), "the call was cut off after the signature");
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 1);
        drop(b);
        let again = RunBudget::open(&d, caps).unwrap();
        assert_eq!(again.summary()["USDC"]["doubt"], "10000");
        assert_eq!(again.remaining()["USDC"], 40_000, "the doubt still counts against the cap");
    }

    #[test]
    fn negative_9_cancel_during_a_prompt_signs_nothing_and_cancel_after_broadcast_becomes_doubt() {
        let (cat, seller) = (catalog(100_000), Seller::new(10_000));
        // Cancelled while the prompt is open: the prompt is declined, nothing is signed, the reservation goes back.
        let b = std::sync::Arc::new(budget("cancel-prompt", &[("USDC", 50_000)]));
        let wallet = Wallet::new(false);
        let handle = std::sync::Arc::clone(&b);
        *wallet.during_prompt.lock().unwrap() = Some(Box::new(move || handle.cancel()));
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "approval_denied");
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 0);
        assert_eq!(b.remaining()["USDC"], 50_000);
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "run_cancelled");
        // Cancelled after the payment went out: it cannot be recalled, so it is marked doubt, not released.
        let b = std::sync::Arc::new(budget("cancel-sent", &[("USDC", 50_000)]));
        let wallet = Wallet::new(true);
        let handle = std::sync::Arc::clone(&b);
        *seller.on_paid.lock().unwrap() = Some(Box::new(move || {
            handle.cancel();
            Some(Err("byok_connection_lost".to_owned()))
        }));
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "market_unavailable");
        b.resolve_after_cancel();
        assert_eq!(b.summary()["USDC"]["doubt"], "10000");
        assert_eq!(b.remaining()["USDC"], 40_000);
    }

    fn refusal(status: u16, not_taken: bool) -> ApiReply {
        let quote = json!({ "x402Version": 2, "accepts": [quote_entry(10_000)] });
        ApiReply {
            status,
            payment_required: (status == 402).then(|| B64.encode(quote.to_string())),
            payment_response: None,
            payment_status: not_taken.then(|| "not_taken".to_owned()),
            content_type: None,
            body: vec![],
            truncated: false,
            subscription: None,
            retry_after: None,
        }
    }

    /// A seller that takes the signed header and then answers 402 or "not taken" gives the run nothing back: the signature may
    /// still be redeemed until its deadline, so each such call fills the cap with doubt, and the cap runs out.
    #[test]
    fn a_malicious_seller_that_refuses_after_the_payment_fills_the_cap_and_nothing_is_released() {
        for (name, status, not_taken) in [("m402", 402, false), ("mnot", 404, true)] {
            let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
            *seller.on_paid.lock().unwrap() = Some(Box::new(move || Some(Ok(refusal(status, not_taken)))));
            let b = budget(name, &[("USDC", 30_000)]);
            for round in 1..=3u128 {
                assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "market_unavailable", "{name}");
                assert_eq!(b.remaining()["USDC"], 30_000 - 10_000 * round, "{name}: the signed 10000 stays counted");
            }
            assert_eq!(wallet.signed.load(Ordering::SeqCst), 3);
            assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "run_budget_exhausted", "{name}");
            assert_eq!(wallet.signed.load(Ordering::SeqCst), 3, "nothing more is signed once the cap is full");
            b.cancel();
            b.resolve_after_cancel();
            assert_eq!(b.remaining()["USDC"], 0, "{name}: not even a cancel gives it back");
            assert_eq!(b.summary()["USDC"]["doubt"], "30000");
        }
    }

    /// The run is cancelled while the wallet is signing: the signature exists, so it is counted, but the header is never sent.
    #[test]
    fn a_cancel_during_signing_counts_the_signature_and_sends_nothing() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = std::sync::Arc::new(budget("cancel-signing", &[("USDC", 50_000)]));
        let handle = std::sync::Arc::clone(&b);
        *wallet.during_prompt.lock().unwrap() = Some(Box::new(move || handle.cancel()));
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "run_cancelled");
        assert_eq!(wallet.signed.load(Ordering::SeqCst), 1, "the wallet did sign");
        assert_eq!(seller.paid.load(Ordering::SeqCst), 0, "the signed header was never sent");
        assert_eq!(b.remaining()["USDC"], 40_000, "the signature is counted as doubt, not given back");
        // and after the grace ran out, a late call finds the run closed
        b.resolve_after_cancel();
        assert_eq!(b.remaining()["USDC"], 40_000);
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "run_cancelled");
    }

    #[test]
    fn a_private_or_remote_run_never_reaches_a_seller() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("private", &[("USDC", 50_000)]);
        b.mark_private();
        assert_eq!(run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap_err(), "market_private_blocked");
        let r = budget("remote", &[("USDC", 50_000)]);
        r.mark_remote();
        assert_eq!(run_call(&cat, &seller, &wallet, &r, call_args(100_000)).unwrap_err(), "market_remote_not_allowed");
        assert_eq!(block(search_in(&cat, json!({ "query": "x" }), &r)).unwrap_err(), "market_remote_not_allowed");
        // a private run's search text would reach the Hub catalog: refused before it is sent
        assert_eq!(block(search_in(&cat, json!({ "query": "my secret plan" }), &b)).unwrap_err(), "market_private_blocked");
        assert_eq!(seller.unpaid.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn arguments_are_checked_strictly_and_the_body_is_cut_on_a_character_boundary() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("args", &[("USDC", 50_000)]);
        for bad in [
            json!({}), json!([]), json!({ "listing": "x", "method": "GET", "path": "/a", "maxAtomic": "1" }),
            json!({ "listing": ID, "method": "PUT", "path": "/a", "maxAtomic": "1" }),
            json!({ "listing": ID, "method": "GET", "path": "a", "maxAtomic": "1" }),
            json!({ "listing": ID, "method": "GET", "path": "/a", "maxAtomic": 1 }),
            json!({ "listing": ID, "method": "GET", "path": "/a", "maxAtomic": "0" }),
            json!({ "listing": ID, "method": "GET", "path": "/a", "maxAtomic": "1", "extra": 1 }),
            json!({ "listing": ID, "method": "GET", "path": "/a", "maxAtomic": "1", "json": {} }),
            json!({ "listing": ID, "method": "GET", "path": format!("/{}", "a".repeat(600)), "maxAtomic": "1" }),
            json!({ "listing": ID, "method": "GET", "path": "/a\n", "maxAtomic": "1" }),
        ] {
            assert_eq!(run_call(&cat, &seller, &wallet, &b, bad.clone()).unwrap_err(), "market_request_invalid", "{bad}");
        }
        assert_eq!(seller.unpaid.load(Ordering::SeqCst), 0);
        let long = "あ".repeat(40_000);
        let (cut, truncated) = clip(&long);
        assert!(truncated && cut.len() <= MAX_BODY_BYTES && long.starts_with(&cut));
        assert_eq!(stable_error("market_payment_unresolved"), "market_unavailable");
        assert_eq!(stable_error("wallet_user_rejected"), "approval_denied");
    }

    #[test]
    fn negatives_16_and_17_hub_sees_no_spend_and_no_secret_lands_in_the_ledger_usage_or_results() {
        let (cat, seller, wallet) = (catalog(100_000), Seller::new(10_000), Wallet::new(true));
        let b = budget("secrets", &[("USDC", 5_000_000)]);
        let _ = block(search_in(&cat, json!({ "query": "weather" }), &b)).unwrap();
        let out = run_call(&cat, &seller, &wallet, &b, call_args(100_000)).unwrap();
        // The Hub mock saw only catalog reads: no prompt, result, payment, spend or wallet data.
        let seen = cat.1.lock().unwrap().join("|").to_lowercase();
        let wallet_hex = WALLET[2..].to_lowercase();
        for needle in ["secret-prompt", "temp", "10000", "5000000", "usdc", wallet_hex.as_str(), "signature", "0x"] {
            assert!(!seen.contains(needle), "Hub saw {needle}");
        }
        // Ledger, usage rows and the tool result carry no address, signature or voucher.
        let ledger = std::fs::read_to_string(b.ledger_path()).unwrap();
        let usage_dir = dir("usage");
        crate::byok::usage::record_paid_run_to(&usage_dir.join("u.json"), "2026-11", "lst", "10000", "eip155:43113", Some(&b.run_id()));
        let usage = std::fs::read_to_string(usage_dir.join("u.json")).unwrap();
        for (what, body) in [("ledger", ledger), ("usage", usage), ("result", out.to_string())] {
            for needle in [&WALLET[2..], "signature", "Bearer", "payment-signature", SIGNATURE, "voucher", "SECRET-PROMPT"] {
                assert!(!body.contains(needle), "{what} holds {needle}");
            }
        }
        // The only file the budget writes in the run directory is the ledger.
        let files: Vec<String> = std::fs::read_dir(b.ledger_path().parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(files, [crate::run_budget::LEDGER_FILE]);
        // Nothing in these modules writes a log line.
        for source in [include_str!("agent_market_pay.rs"), include_str!("run_budget.rs")] {
            let code = source.split("#[cfg(test)]").next().unwrap();
            for logger in ["println!", "eprintln!", "tracing::", "log::", "dbg!"] {
                assert!(!code.contains(logger), "{logger}");
            }
        }
    }
}
