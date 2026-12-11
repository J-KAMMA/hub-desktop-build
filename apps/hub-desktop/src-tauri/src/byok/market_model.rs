//! `market:<listing>/<model>` as the model of a harness run (docs/hub-harness-market/DESIGN.md section 6, B).
//!
//! The engine sees what it sees for "AI縺ｮ謗･邯・: a loopback URL and a one-time run token, and the model name. Behind that URL the
//! run's proxy (`proxy.rs`, the `Market` upstream) sends each turn to the listing's seller and pays a 402 from the run's spend cap
//! through the Desktop wallet. There is no key: the seller is paid, not authenticated.
//!
//! Everything that can be refused is refused here, at start, before any seller is contacted (only the public Hub catalog is read):
//! - `byok_remote_not_allowed`: the run comes from the paired Hub panel.
//! - `market_private_blocked`: the run is private.
//! - `run_budget_unset`: no cap for any asset the listing accepts.
//! - `market_model_incompatible`: the listing is not an AI (OpenAI chat completions) listing.
//! - `market_model_no_tools`: the listing does not declare tools (the harness needs them).

use super::market::{self, AssetId, Listing, Network};
use super::pi::{PiRunConnection, ENV_CONNECTION, ENV_TOKEN, PROVIDER};
use super::proxy::{self, LiveTurns, MarketUpstream, TurnSpec};
use super::store::Kind;
use crate::agent_market_pay::Catalog;
use crate::run_budget::RunBudget;
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub use super::proxy::{MarketTurns, Part, TurnReply};

pub const PREFIX: &str = "market:";

pub fn is_reference(value: &str) -> bool {
    value.trim().starts_with(PREFIX)
}

/// A resolved listing and model. It holds no key and no signature; nothing here is secret.
pub struct MarketModel {
    /// Display and record value, `market:<listing>/<model>`.
    pub reference: String,
    /// The sidecar's model argument, `hub-byok/<model>` (the engine registers the proxy under the same provider name).
    pub sidecar_model: String,
    pub model: String,
    /// The listing declares SSE streaming.
    pub stream: bool,
    spec: TurnSpec,
}

impl MarketModel {
    pub fn asset(&self) -> &'static str {
        self.spec.asset
    }

    pub fn per_call_max(&self) -> u128 {
        self.spec.per_call_max
    }

    pub fn listing(&self) -> &Listing {
        &self.spec.listing
    }
}

fn flag(raw: &Value, names: &[&str]) -> bool {
    names.iter().any(|n| raw.get(*n).and_then(Value::as_bool) == Some(true) || raw.pointer(&format!("/capabilities/{n}")).and_then(Value::as_bool) == Some(true))
}

fn is_ai(raw: &Value) -> bool {
    match raw.get("kind").and_then(Value::as_str) {
        Some("ai") => true,
        Some(_) => false,
        None => raw.get("type").and_then(Value::as_str) != Some("api.endpoint"),
    }
}

fn listing_id(text: &str) -> Option<String> {
    let id = text.trim().to_ascii_lowercase();
    (id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then_some(id)
}

/// The run's asset for a listing: the first asset, in the fixed order, that the listing accepts and the run has a cap for. Nothing is
/// ever chosen by price and nothing is converted.
fn pick_asset(listing: &Listing, budget: &RunBudget) -> Option<(&'static str, u128)> {
    AssetId::DEFAULT_ORDER.into_iter().find_map(|asset| {
        let symbol = crate::run_budget::canonical_asset(asset.as_str())?;
        let max = listing.max_for(asset).filter(|m| *m > 0)?;
        (budget.cap(symbol) > 0).then_some((symbol, max))
    })
}

/// A `market:` model is a harness use of the market and follows the release flag like the market tools do. Not released: refused with
/// `market_not_released`, before the catalog is read and before any seller is contacted.
pub fn require_released(released: bool) -> Result<(), String> {
    if released { Ok(()) } else { Err("market_not_released".into()) }
}

/// Resolves `market:<listing>/<model>` against the public Hub catalog and the run's flags and caps. `budget` is the run's
/// `RunBudget` (`None`: the run has no cap at all). Every refusal is a stable code and happens before any seller is contacted.
pub async fn resolve<K: Catalog>(catalog: &K, nets: &[Network], reference: &str, budget: Option<&RunBudget>) -> Result<MarketModel, String> {
    require_released(crate::agent_market_pay::released())?;
    let rest = reference.trim().strip_prefix(PREFIX).ok_or_else(|| "byok_invalid_request".to_owned())?;
    let Some(budget) = budget else { return Err("run_budget_unset".into()) };
    if budget.is_remote() {
        return Err("byok_remote_not_allowed".into());
    }
    if budget.is_private() {
        return Err("market_private_blocked".into());
    }
    let (id, model) = rest.split_once('/').unwrap_or((rest, ""));
    let id = listing_id(id).ok_or_else(|| "byok_invalid_request".to_owned())?;
    let raws = catalog.listings("").await.map_err(|_| "market_unavailable".to_owned())?;
    let raw = raws
        .into_iter()
        .find(|raw| raw.get("id").and_then(Value::as_str).is_some_and(|i| i.eq_ignore_ascii_case(&id)))
        .ok_or_else(|| "market_listing_not_found".to_owned())?;
    let listing: Listing = serde_json::from_value(raw.clone()).map_err(|_| "market_listing_invalid".to_owned())?;
    if !is_ai(&raw) {
        return Err("market_model_incompatible".into());
    }
    if !flag(&raw, &["tools", "supportsTools", "toolCalls"]) {
        return Err("market_model_no_tools".into());
    }
    // The listing is checked like every call: known network, listed prices, payee recomputed from factory and seller, https base.
    market::check_listing(&listing, nets)?;
    let model_ids: Vec<&str> = raw.get("modelIds").and_then(Value::as_array).map(|m| m.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let model = match model.trim() {
        "" => model_ids.first().map(|m| (*m).to_owned()).ok_or_else(|| "byok_model_missing".to_owned())?,
        chosen => chosen.to_owned(),
    };
    if !super::http::valid_model(Kind::OpenaiCompatible, &model) {
        return Err("byok_invalid_request".into());
    }
    if !model_ids.is_empty() && !model_ids.contains(&model.as_str()) {
        return Err("market_model_incompatible".into());
    }
    let (asset, per_call_max) = pick_asset(&listing, budget).ok_or_else(|| "run_budget_unset".to_owned())?;
    let stream = flag(&raw, &["stream", "supportsStream", "streaming"]);
    Ok(MarketModel {
        reference: format!("{PREFIX}{id}/{model}"),
        sidecar_model: format!("{PROVIDER}/{model}"),
        model,
        stream,
        spec: TurnSpec { listing, asset, per_call_max, nets: nets.to_vec() },
    })
}

/// Starts the run's proxy and builds the sidecar environment: the proxy URL and the run token only. Call inside the Tokio runtime.
pub fn start(model: MarketModel, budget: Arc<RunBudget>, app: tauri::AppHandle) -> Result<PiRunConnection, &'static str> {
    let local = super::http::is_loopback_base(&model.spec.listing.base_url);
    let client = proxy::seller_client(local)?;
    let (reference, sidecar_model, name, stream) = (model.reference.clone(), model.sidecar_model.clone(), model.model.clone(), model.stream);
    let turns = LiveTurns { spec: model.spec, budget, app, client };
    start_with(reference, sidecar_model, name, stream, Arc::new(turns))
}

/// `start` with any turn runner (a test supplies one that needs no wallet).
pub fn start_with(reference: String, sidecar_model: String, model: String, stream: bool, turns: Arc<dyn MarketTurns>) -> Result<PiRunConnection, &'static str> {
    let proxy = proxy::start_market(MarketUpstream { model: model.clone(), stream, turns, exhausted: Arc::new(AtomicBool::new(false)) })?;
    let descriptor = json!({
        "kind": Kind::OpenaiCompatible,
        "api": "openai-completions",
        "baseUrl": format!("http://{}/v1", proxy.addr()),
        "model": model,
        "proxy": true,
    });
    let env = vec![(ENV_CONNECTION.into(), descriptor.to_string()), (ENV_TOKEN.into(), proxy.token().to_owned())];
    Ok(PiRunConnection { reference, sidecar_model, env, proxy })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;

    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const ID: &str = "11111111-2222-3333-4444-555555555555";

    fn nets() -> Vec<Network> {
        market::builtin_networks()
    }

    fn payee() -> String {
        nets().into_iter().find(|n| n.id == "eip155:43113").unwrap().payee_of(SELLER).unwrap()
    }

    fn raw(kind: &str, tools: bool, stream: bool) -> Value {
        json!({
            "id": ID, "type": if kind == "api" { "api.endpoint" } else { "ai.endpoint" }, "kind": kind, "providerName": "Fixture AI",
            "baseUrl": "https://api.example.com/v1", "network": "eip155:43113", "maxPriceAtomic": 100000,
            "payeeAddress": payee(), "sellerAddress": SELLER, "stream": stream, "tools": tools, "modelIds": ["fixture-model", "other-model"]
        })
    }

    struct Cat(Vec<Value>, Mutex<u32>);

    impl Catalog for Cat {
        async fn listings(&self, _query: &str) -> Result<Vec<Value>, String> {
            *self.1.lock().unwrap() += 1;
            Ok(self.0.clone())
        }
    }

    fn catalog(listing: Value) -> Cat {
        Cat(vec![listing], Mutex::new(0))
    }

    fn budget(caps: &[(&str, u128)]) -> (RunBudget, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("hub-market-model-{}", uuid::Uuid::new_v4()));
        let caps: BTreeMap<String, u128> = caps.iter().map(|(a, v)| ((*a).to_owned(), *v)).collect();
        (RunBudget::open(&dir, caps).unwrap(), dir)
    }

    async fn resolved(cat: &Cat, reference: &str, budget: Option<&RunBudget>) -> Result<MarketModel, String> {
        resolve(cat, &nets(), reference, budget).await
    }

    fn reference(model: &str) -> String {
        format!("{PREFIX}{ID}/{model}")
    }

    #[tokio::test]
    async fn negative_10_a_listing_that_is_not_openai_compatible_or_lacks_tools_is_refused_with_the_stable_code() {
        let (b, dir) = budget(&[("USDC", 5_000_000)]);
        for (kind, tools, code) in [("api", true, "market_model_incompatible"), ("api", false, "market_model_incompatible"), ("ai", false, "market_model_no_tools")] {
            let cat = catalog(raw(kind, tools, true));
            assert_eq!(resolved(&cat, &reference("fixture-model"), Some(&b)).await.err().as_deref(), Some(code), "{kind} tools={tools}");
        }
        // The same words in the listing's other spellings.
        let mut capable = raw("ai", false, false);
        capable["capabilities"] = json!({ "toolCalls": true });
        assert!(resolved(&catalog(capable), &reference("fixture-model"), Some(&b)).await.is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_capabilities_object_hub_emits_selects_the_model_and_sets_stream() {
        let (b, dir) = budget(&[("USDC", 5_000_000)]);
        for (tools, stream) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut hub = raw("ai", false, false);
            hub.as_object_mut().unwrap().remove("tools");
            hub.as_object_mut().unwrap().remove("stream");
            hub["capabilities"] = json!({ "tools": tools, "stream": stream });
            let got = resolved(&catalog(hub), &reference("fixture-model"), Some(&b)).await;
            if tools {
                assert_eq!(got.unwrap().stream, stream);
            } else {
                assert_eq!(got.err().as_deref(), Some("market_model_no_tools"));
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn negative_12_and_13_a_paired_or_private_run_is_refused_before_the_catalog_is_even_read() {
        let (remote, d1) = budget(&[("USDC", 5_000_000)]);
        remote.mark_remote();
        let (private, d2) = budget(&[("USDC", 5_000_000)]);
        private.mark_private();
        let cat = catalog(raw("ai", true, true));
        assert_eq!(resolved(&cat, &reference("fixture-model"), Some(&remote)).await.err().as_deref(), Some("byok_remote_not_allowed"));
        assert_eq!(resolved(&cat, &reference("fixture-model"), Some(&private)).await.err().as_deref(), Some("market_private_blocked"));
        assert_eq!(*cat.1.lock().unwrap(), 0, "no catalog read, so no seller contact either");
        let _ = (std::fs::remove_dir_all(d1), std::fs::remove_dir_all(d2));
    }

    #[test]
    fn a_market_model_follows_the_release_flag() {
        assert_eq!(require_released(false).unwrap_err(), "market_not_released");
        assert!(require_released(true).is_ok());
        assert_eq!(crate::agent_market_pay::stable_error("market_not_released"), "market_not_released");
    }

    #[tokio::test]
    async fn negative_1_a_run_without_a_cap_for_an_asset_the_listing_accepts_is_refused() {
        let cat = catalog(raw("ai", true, true));
        assert_eq!(resolved(&cat, &reference("fixture-model"), None).await.err().as_deref(), Some("run_budget_unset"));
        assert_eq!(*cat.1.lock().unwrap(), 0);
        // A cap in JPYC only, for a listing that takes USDC only: no conversion between assets.
        for caps in [vec![], vec![("USDC", 0)], vec![("JPYC", 5_000_000)]] {
            let (b, dir) = budget(&caps);
            assert_eq!(resolved(&cat, &reference("fixture-model"), Some(&b)).await.err().as_deref(), Some("run_budget_unset"), "{caps:?}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn a_listing_with_a_cap_resolves_to_its_asset_model_and_stream_flag() {
        let (b, dir) = budget(&[("USDC", 5_000_000), ("JPYC", 1)]);
        let model = resolved(&catalog(raw("ai", true, true)), &reference("fixture-model"), Some(&b)).await.unwrap();
        assert_eq!((model.reference.as_str(), model.sidecar_model.as_str()), (format!("market:{ID}/fixture-model").as_str(), "hub-byok/fixture-model"));
        assert_eq!((model.asset(), model.per_call_max(), model.stream, model.model.as_str()), ("USDC", 100_000, true, "fixture-model"));
        let plain = resolved(&catalog(raw("ai", true, false)), &reference(""), Some(&b)).await.unwrap();
        assert!(!plain.stream);
        assert_eq!(plain.model, "fixture-model", "an empty model is the listing's first");
        let cat = catalog(raw("ai", true, true));
        assert_eq!(resolved(&cat, &reference("unlisted-model"), Some(&b)).await.err().as_deref(), Some("market_model_incompatible"));
        assert_eq!(resolved(&cat, &format!("{PREFIX}not-an-id/m"), Some(&b)).await.err().as_deref(), Some("byok_invalid_request"));
        assert_eq!(resolved(&cat, &format!("{PREFIX}{ID}/a..b"), Some(&b)).await.err().as_deref(), Some("byok_invalid_request"));
        let other = format!("{PREFIX}22222222-2222-3333-4444-555555555555/m");
        assert_eq!(resolved(&cat, &other, Some(&b)).await.err().as_deref(), Some("market_listing_not_found"));
        let mut http = raw("ai", true, true);
        http["baseUrl"] = json!("http://api.example.com/v1");
        assert!(resolved(&catalog(http), &reference("fixture-model"), Some(&b)).await.is_err(), "a listing is checked like every call");
        assert!(is_reference(" market:x/y") && !is_reference("byok:x/y") && crate::byok::pi::is_any_reference("market:x/y"));
        let _ = std::fs::remove_dir_all(dir);
    }

    struct Never;

    impl MarketTurns for Never {
        fn run<'a>(&'a self, _body: Value, _sink: Option<tokio::sync::mpsc::Sender<Part>>) -> Pin<Box<dyn Future<Output = Result<TurnReply, String>> + Send + 'a>> {
            Box::pin(async { Err("market_unavailable".to_owned()) })
        }
    }

    /// Test 17: what the engine receives is a loopback URL and a run token. No key, voucher, signature, seller address or wallet.
    #[tokio::test]
    async fn the_sidecar_environment_holds_only_the_proxy_url_and_the_run_token() {
        let connection = start_with(reference("fixture-model"), "hub-byok/fixture-model".into(), "fixture-model".into(), true, Arc::new(Never)).unwrap();
        assert_eq!(connection.env.len(), 2);
        assert_eq!(connection.env[1], (ENV_TOKEN.to_owned(), connection.proxy.token().to_owned()));
        assert_eq!(connection.proxy.token().len(), 64);
        let descriptor: Value = serde_json::from_str(&connection.env[0].1).unwrap();
        assert_eq!(descriptor["api"], "openai-completions");
        assert_eq!(descriptor["kind"], "openai_compatible");
        assert_eq!(descriptor["proxy"], true);
        assert_eq!(descriptor["model"], "fixture-model");
        assert_eq!(descriptor["baseUrl"], format!("http://{}/v1", connection.proxy.addr()));
        assert!(connection.proxy.addr().ip().is_loopback());
        let all = format!("{:?}{}{}", connection.env, connection.reference, connection.sidecar_model);
        for forbidden in ["0xdeadbeef", SELLER, "0x00000000000000000000000000000000000a11ce", "api.example.com", "voucher", "signature", "authorization"] {
            assert!(!all.to_ascii_lowercase().contains(&forbidden.to_ascii_lowercase()), "{forbidden}");
        }
        assert!(connection.proxy.exhausted_flag().is_some());
    }
}
