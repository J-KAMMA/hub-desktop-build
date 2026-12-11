//! Local, append-only usage counter for calls made with the owner's own API keys outside the
//! pi "作業" path. Keyed by (month, source, model); only counts are stored. Never prompts, replies,
//! keys, URLs or connection ids. A failed write never fails the user's request.
use super::store::Kind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const KEEP_MONTHS: usize = 13;
const MAX_ROWS_PER_MONTH: usize = 200;
const MAX_MODEL_CHARS: usize = 120;
pub const SOURCES: [&str; 6] = ["chat", "phone", "translate", "hubpedia", "web_search", "market"];
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Row {
    pub source: String,
    pub model: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Market calls only: total paid (USDC atomic units, decimal string) and the network it was paid on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paid_atomic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// Market calls made by a harness run: the local run ID (never an address, key or account), so the usage view can group
    /// by run. Absent on every row from before runs could pay, and on chat calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    months: BTreeMap<String, Vec<Row>>,
}

/// Token numbers seen while one response streams. Providers report running totals, so the
/// largest value seen is the final one.
#[derive(Default)]
pub struct Tally {
    pub counted: bool,
    pub input: u64,
    pub output: u64,
}

impl Tally {
    pub fn absorb(&mut self, usage: Option<(u64, u64)>) {
        if let Some((i, o)) = usage {
            self.input = self.input.max(i);
            self.output = self.output.max(o);
        }
    }
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("jkamma-hub").join("ai-usage.json"))
}

pub fn current_month() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

fn provider(kind: Kind) -> &'static str {
    match kind {
        Kind::Anthropic => "anthropic",
        Kind::Openai => "openai",
        Kind::Google => "google",
        Kind::OpenaiCompatible => "openai_compatible",
    }
}

pub fn model_key(kind: Kind, model: &str) -> String {
    let clean: String = model.chars().filter(|c| !c.is_control()).take(MAX_MODEL_CHARS).collect();
    format!("{}/{}", provider(kind), clean)
}

fn load(path: &Path) -> File {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save(path: &Path, file: &File) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(file)?)?;
    std::fs::rename(&tmp, path)
}

/// Adds one request (and any known tokens) to the counter file. Errors are swallowed.
pub fn record_to(path: &Path, month: &str, source: &str, model: &str, input: u64, output: u64) {
    bump(path, month, source, model, input, output, None, None);
}

/// One paid market call: a request, plus the paid amount (decimal string, summed as an integer) and the network.
pub fn record_paid_to(path: &Path, month: &str, model: &str, paid_atomic: &str, network: &str) {
    record_paid_run_to(path, month, model, paid_atomic, network, None);
}

/// `record_paid_to` for a market call made by a harness run: the row also carries the run's local ID (letters, digits, `-`, `_`,
/// at most 64 characters; anything else is dropped), and rows of different runs are never merged.
pub fn record_paid_run_to(path: &Path, month: &str, model: &str, paid_atomic: &str, network: &str, run: Option<&str>) {
    if paid_atomic.is_empty() || paid_atomic.len() > 30 || !paid_atomic.bytes().all(|b| b.is_ascii_digit()) {
        return;
    }
    let network: String = network.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ':').take(20).collect();
    let run: Option<String> = run.map(|r| r.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(64).collect::<String>()).filter(|r| !r.is_empty());
    bump(path, month, "market", model, 0, 0, Some((paid_atomic, &network)), run.as_deref());
}

#[allow(clippy::too_many_arguments)]
fn bump(path: &Path, month: &str, source: &str, model: &str, input: u64, output: u64, paid: Option<(&str, &str)>, run: Option<&str>) {
    if !SOURCES.contains(&source) {
        return;
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load(path);
    let rows = file.months.entry(month.to_owned()).or_default();
    let network = paid.map(|(_, n)| n);
    let found = rows.iter().position(|r| r.source == source && r.model == model && r.network.as_deref() == network && r.run.as_deref() == run);
    let full = rows.len() >= MAX_ROWS_PER_MONTH;
    let add = |row: &mut Row| {
        if let Some((amount, _)) = paid {
            let sum = row.paid_atomic.as_deref().and_then(|v| v.parse::<u128>().ok()).unwrap_or(0);
            row.paid_atomic = Some(sum.saturating_add(amount.parse::<u128>().unwrap_or(0)).to_string());
        }
    };
    match found.map(|i| &mut rows[i]) {
        Some(row) => {
            row.requests = row.requests.saturating_add(1);
            row.input_tokens = row.input_tokens.saturating_add(input);
            row.output_tokens = row.output_tokens.saturating_add(output);
            add(row);
        }
        None if !full => {
            let mut row = Row {
                source: source.to_owned(),
                model: model.to_owned(),
                requests: 1,
                input_tokens: input,
                output_tokens: output,
                paid_atomic: None,
                network: network.map(str::to_owned),
                run: run.map(str::to_owned),
            };
            add(&mut row);
            rows.push(row);
        }
        None => {}
    }
    while file.months.len() > KEEP_MONTHS {
        let Some(oldest) = file.months.keys().next().cloned() else { break };
        file.months.remove(&oldest);
    }
    let _ = save(path, &file);
}

/// A finished (or interrupted after a successful start) API call.
pub fn record(source: &str, kind: Kind, model: &str, tally: &Tally) {
    if !tally.counted {
        return;
    }
    #[cfg(not(test))]
    if let Some(path) = default_path() {
        record_to(&path, &current_month(), source, &model_key(kind, model), tally.input, tally.output);
    }
    #[cfg(test)]
    let _ = (source, kind, model);
}

/// One Brave Search request: request count only.
pub fn record_search() {
    #[cfg(not(test))]
    if let Some(path) = default_path() {
        record_to(&path, &current_month(), "web_search", "brave-search", 0, 0);
    }
}

/// One paid market call made by a harness run: like `record_market`, with the run's local ID.
pub fn record_market_run(label: &str, paid_atomic: &str, network: &str, run: &str) {
    #[cfg(not(test))]
    if let Some(path) = default_path() {
        let clean: String = label.chars().filter(|c| !c.is_control()).take(MAX_MODEL_CHARS).collect();
        record_paid_run_to(&path, &current_month(), &clean, paid_atomic, network, Some(run));
    }
    #[cfg(test)]
    let _ = (label, paid_atomic, network, run);
}

/// One paid market call (source "market"). Label = listing id or host+path, never a query or a body.
pub fn record_market(label: &str, paid_atomic: &str, network: &str) {
    #[cfg(not(test))]
    if let Some(path) = default_path() {
        let clean: String = label.chars().filter(|c| !c.is_control()).take(MAX_MODEL_CHARS).collect();
        record_paid_to(&path, &current_month(), &clean, paid_atomic, network);
    }
    #[cfg(test)]
    let _ = (label, paid_atomic, network);
}

pub fn month_json(path: &Path, month: &str) -> Value {
    let rows = load(path).months.remove(month).unwrap_or_default();
    json!({"month": month, "rows": rows})
}

// ------------------------------------------------------------------ provider usage reports

fn num(value: &Value, pointer: &str) -> u64 {
    value.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

/// `(input, output)` if this stream chunk or body carries the provider's own usage report.
pub fn parse(kind: Kind, data: &str) -> Option<(u64, u64)> {
    if !data.contains("sage") {
        return None;
    }
    let value: Value = serde_json::from_str(data.trim()).ok()?;
    let pair = match kind {
        Kind::Anthropic => {
            let base = if value.pointer("/message/usage").is_some() { "/message/usage" } else { "/usage" };
            let u = value.pointer(base)?;
            let input = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
                .iter()
                .map(|k| u.get(*k).and_then(Value::as_u64).unwrap_or(0))
                .sum();
            (input, u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0))
        }
        Kind::Google => {
            let u = value.get("usageMetadata")?;
            let out = num(u, "/candidatesTokenCount") + num(u, "/thoughtsTokenCount");
            (num(u, "/promptTokenCount"), out)
        }
        Kind::Openai | Kind::OpenaiCompatible => {
            let base = if value.pointer("/usage").is_some_and(|u| !u.is_null()) { "/usage" } else { "/response/usage" };
            let u = value.pointer(base).filter(|u| u.is_object())?;
            let input = num(u, "/prompt_tokens").max(num(u, "/input_tokens"));
            let output = num(u, "/completion_tokens").max(num(u, "/output_tokens"));
            (input, output)
        }
    };
    Some(pair)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hub-usage-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("ai-usage.json")
    }

    #[test]
    fn requests_and_tokens_aggregate_per_source_and_model() {
        let path = temp("agg");
        record_to(&path, "2026-11", "chat", "anthropic/claude-x", 10, 5);
        record_to(&path, "2026-11", "chat", "anthropic/claude-x", 7, 3);
        record_to(&path, "2026-11", "translate", "anthropic/claude-x", 0, 0);
        record_to(&path, "2026-11", "web_search", "brave-search", 0, 0);
        record_to(&path, "2026-11", "bogus", "m", 1, 1);
        let out = month_json(&path, "2026-11");
        let rows = out["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], json!({"source": "chat", "model": "anthropic/claude-x", "requests": 2, "inputTokens": 17, "outputTokens": 8}));
        assert_eq!(out["month"], "2026-11");
        assert!(month_json(&path, "2026-10")["rows"].as_array().unwrap().is_empty());
    }

    #[test]
    fn market_rows_sum_the_paid_amount_per_network_and_keep_the_old_shape_for_the_rest() {
        let path = temp("market");
        record_paid_to(&path, "2026-11", "lst_1", "2500", "eip155:43113");
        record_paid_to(&path, "2026-11", "lst_1", "7500", "eip155:43113");
        record_paid_to(&path, "2026-11", "lst_1", "100", "eip155:84532");
        record_paid_to(&path, "2026-11", "lst_1", "-5", "eip155:84532");
        record_paid_to(&path, "2026-11", "lst_1", "", "eip155:84532");
        record_to(&path, "2026-11", "chat", "anthropic/claude-x", 1, 2);
        let rows = month_json(&path, "2026-11")["rows"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], json!({"source": "market", "model": "lst_1", "requests": 2, "inputTokens": 0, "outputTokens": 0, "paidAtomic": "10000", "network": "eip155:43113"}));
        assert_eq!(rows[1]["paidAtomic"], "100");
        assert_eq!(rows[2], json!({"source": "chat", "model": "anthropic/claude-x", "requests": 1, "inputTokens": 1, "outputTokens": 2}));
        // A file written before these fields existed still loads.
        let old = r#"{"months":{"2026-10":[{"source":"chat","model":"m","requests":3,"inputTokens":1,"outputTokens":1}]}}"#;
        std::fs::write(&path, old).unwrap();
        assert_eq!(month_json(&path, "2026-10")["rows"][0]["requests"], 3);
        record_paid_to(&path, "2026-10", "lst_2", "5", "eip155:43113");
        assert_eq!(month_json(&path, "2026-10")["rows"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn market_rows_of_a_run_carry_the_run_id_and_runs_are_never_merged() {
        let path = temp("run");
        record_paid_run_to(&path, "2026-11", "lst_1", "100", "eip155:43113", Some("run_a1"));
        record_paid_run_to(&path, "2026-11", "lst_1", "50", "eip155:43113", Some("run_a1"));
        record_paid_run_to(&path, "2026-11", "lst_1", "7", "eip155:43113", Some("run_b2"));
        record_paid_run_to(&path, "2026-11", "lst_1", "3", "eip155:43113", None);
        record_paid_run_to(&path, "2026-11", "lst_1", "9", "eip155:43113", Some("../x y"));
        let rows = month_json(&path, "2026-11")["rows"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["run"], "run_a1");
        assert_eq!((rows[0]["requests"].as_u64(), rows[0]["paidAtomic"].as_str()), (Some(2), Some("150")));
        assert_eq!(rows[1]["run"], "run_b2");
        assert!(rows[2].get("run").is_none(), "a chat-style row keeps its old shape");
        assert_eq!(rows[3]["run"], "xy", "only letters, digits, - and _ survive");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("0x") && !text.contains("signature"));
    }

    #[test]
    fn only_thirteen_months_are_kept() {
        let path = temp("prune");
        for m in 1..=12 {
            record_to(&path, &format!("2025-{m:02}"), "chat", "m", 1, 1);
        }
        record_to(&path, "2026-01", "chat", "m", 1, 1);
        record_to(&path, "2026-02", "chat", "m", 1, 1);
        let file = load(&path);
        assert_eq!(file.months.len(), 13);
        assert!(!file.months.contains_key("2025-01") && file.months.contains_key("2025-02"));
        assert!(file.months.contains_key("2026-02"));
    }

    #[test]
    fn provider_usage_shapes_are_read() {
        let start = r#"{"type":"message_start","message":{"id":"m","usage":{"input_tokens":10,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":1}}}"#;
        assert_eq!(parse(Kind::Anthropic, start), Some((15, 1)));
        assert_eq!(parse(Kind::Anthropic, r#"{"type":"message_delta","delta":{},"usage":{"output_tokens":42}}"#), Some((0, 42)));
        assert_eq!(parse(Kind::Anthropic, r#"{"type":"message_stop"}"#), None);
        let chat = r#"{"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":6,"total_tokens":17}}"#;
        assert_eq!(parse(Kind::Openai, chat), Some((11, 6)));
        assert_eq!(parse(Kind::OpenaiCompatible, r#"{"choices":[{"delta":{"content":"x"}}],"usage":null}"#), None);
        assert_eq!(parse(Kind::Openai, r#"{"type":"response.completed","response":{"usage":{"input_tokens":4,"output_tokens":9}}}"#), Some((4, 9)));
        let gem = r#"{"candidates":[{"content":{"parts":[{"text":"a"}]}}],"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":3,"thoughtsTokenCount":2}}"#;
        assert_eq!(parse(Kind::Google, gem), Some((8, 5)));
        assert_eq!(parse(Kind::Google, "not json usage"), None);
    }

    #[test]
    fn tally_keeps_the_largest_running_total() {
        let mut t = Tally::default();
        t.absorb(Some((15, 1)));
        t.absorb(Some((0, 42)));
        t.absorb(None);
        assert_eq!((t.input, t.output), (15, 42));
    }

    #[test]
    fn no_prompt_reply_key_or_url_reaches_the_file() {
        let path = temp("privacy");
        record_to(&path, "2026-11", "chat", &model_key(Kind::OpenaiCompatible, "a/b"), 3, 4);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("openai_compatible/a/b"));
        for needle in ["SECRET-PROMPT", "sk-", "http", "Bearer"] {
            assert!(!text.contains(needle));
        }
        assert_eq!(model_key(Kind::Google, "g\nx"), "google/gx");
    }
}
