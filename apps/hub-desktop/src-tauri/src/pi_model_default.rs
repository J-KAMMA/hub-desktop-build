//! The model a harness run uses when nobody named one: the strongest that is usable right now.
//!
//! Order (2026-12-02, owner plan "モデル" item 4): `PI_WORK_MODEL` (an operator override, kept) -> a configured and usable
//! BYOK connection (the strongest of its default models) -> the largest installed local Ollama model by parameter count ->
//! the old fixed `ollama/qwen2.5:3b`, only when nothing else exists. A model the user picks in the window never reaches
//! this module: an explicit choice always wins. Nothing here reads or returns a key; a BYOK connection is named by its id and
//! model, and the key stays in the credential store until the run's proxy starts.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub const FALLBACK: &str = "ollama/qwen2.5:3b";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Env,
    Byok,
    Local,
    Fallback,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Env => "env",
            Source::Byok => "byok",
            Source::Local => "local",
            Source::Fallback => "fallback",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ByokChoice {
    /// `byok:<connection id>/<model>`
    pub reference: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalModel {
    /// `ollama/<name>`
    pub spec: String,
    pub billions: f64,
    pub bytes: u64,
}

/// A rough rank of a hosted model id, higher is stronger. Names only; no network. Unknown ids sit in the middle.
pub fn model_strength(id: &str) -> u32 {
    let id = id.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| id.contains(n));
    if has(&["mini", "nano", "haiku", "flash", "lite", "small", "tiny", "instant"]) {
        return 30;
    }
    if has(&["opus", "fable", "ultra", "gpt-6", "gpt-5", "o3", "o4", "pro", "gemini-3"]) {
        return 100;
    }
    if has(&["sonnet", "gpt-4", "large", "max", "r1", "reasoner"]) {
        return 80;
    }
    50
}

/// "7.6B" -> 7.6, "494.03M" -> 0.49403, "70b" -> 70. Anything else is None.
pub fn parse_params(text: &str) -> Option<f64> {
    let text = text.trim();
    let (number, unit) = text.split_at(text.find(|c: char| !(c.is_ascii_digit() || c == '.'))?);
    let value: f64 = number.parse().ok()?;
    match unit.trim().to_ascii_lowercase().as_str() {
        "b" => Some(value),
        "m" => Some(value / 1000.0),
        "t" => Some(value * 1000.0),
        _ => None,
    }
}

/// The size in a tag such as `qwen2.5:3b` or `llama3.1:70b-instruct-q4`, when it has one.
pub fn billions_from_name(name: &str) -> Option<f64> {
    let tag = name.split(':').nth(1)?;
    let digits_end = tag.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    if digits_end == 0 || !tag[digits_end..].to_ascii_lowercase().starts_with(['b', 'm']) {
        return None;
    }
    parse_params(&tag[..=digits_end])
}

/// Installed Ollama models out of `/api/tags`, without embedding models. Size comes from `details.parameter_size`, else the tag.
pub fn local_from_tags(body: &Value) -> Vec<LocalModel> {
    body["models"].as_array().into_iter().flatten().filter_map(|item| {
        let name = item["name"].as_str().filter(|name| !name.is_empty() && name.len() <= 64)?;
        let lower = name.to_lowercase();
        let family = item["details"]["family"].as_str().unwrap_or_default().to_lowercase();
        if lower.contains("embed") || family.contains("bert") || lower.contains("rerank") {
            return None;
        }
        let billions = item["details"]["parameter_size"].as_str().and_then(parse_params).or_else(|| billions_from_name(name)).unwrap_or(0.0);
        Some(LocalModel { spec: format!("ollama/{name}"), billions, bytes: item["size"].as_u64().unwrap_or(0) })
    }).collect()
}

/// BYOK first (the strongest default model; the earlier connection wins a tie), else the largest local model, else None.
pub fn pick(byok: &[ByokChoice], local: &[LocalModel]) -> Option<(String, Source)> {
    let mut best: Option<&ByokChoice> = None;
    for choice in byok {
        if best.map_or(true, |current| model_strength(&choice.model) > model_strength(&current.model)) {
            best = Some(choice);
        }
    }
    if let Some(choice) = best {
        return Some((choice.reference.clone(), Source::Byok));
    }
    let mut largest: Option<&LocalModel> = None;
    for model in local {
        let better = largest.map_or(true, |current| (model.billions, model.bytes) > (current.billions, current.bytes));
        if better {
            largest = Some(model);
        }
    }
    largest.map(|model| (model.spec.clone(), Source::Local))
}

/// The override, if it is a well-formed model name.
fn env_override() -> Option<String> {
    let raw = std::env::var("PI_WORK_MODEL").ok()?;
    let name = crate::dev_cli::model_name(Some(&raw), "");
    (!name.is_empty()).then_some(name)
}

/// Usable BYOK connections that name a default model, as run references. Names and ids only.
pub fn byok_choices() -> Vec<ByokChoice> {
    let Some(path) = crate::byok::store::default_path() else { return Vec::new() };
    crate::byok::pi::run_choices(&path).iter().filter_map(|choice| {
        let id = choice["id"].as_str()?;
        let model = choice["defaultModel"].as_str().filter(|model| !model.trim().is_empty())?;
        Some(ByokChoice { reference: format!("{}{id}/{model}", crate::byok::pi::PREFIX), model: model.to_owned() })
    }).collect()
}

/// Installed local models (Ollama only; one short request, nothing when it is not running).
pub async fn local_models() -> Vec<LocalModel> {
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(2)).build() {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let Ok(response) = client.get("http://127.0.0.1:11434/api/tags").send().await else { return Vec::new() };
    match response.json::<Value>().await {
        Ok(body) => local_from_tags(&body),
        Err(_) => Vec::new(),
    }
}

/// The default and where it came from.
pub async fn resolve() -> (String, Source) {
    if let Some(name) = env_override() {
        return (name, Source::Env);
    }
    let byok = byok_choices();
    // Local models are only asked about when no connection decides.
    let local = if byok.is_empty() { local_models().await } else { Vec::new() };
    pick(&byok, &local).unwrap_or_else(|| (FALLBACK.to_owned(), Source::Fallback))
}

/// The default for a surface that may never use a connection (the paired panel): the override, else the largest installed
/// local model, else the last resort.
pub async fn resolve_local_only() -> (String, Source) {
    if let Some(name) = env_override() {
        return (name, Source::Env);
    }
    pick(&[], &local_models().await).unwrap_or_else(|| (FALLBACK.to_owned(), Source::Fallback))
}

/// One short line on what a model suits, shown beside the picker. A guide, not a promise. `billions` is the parameter count
/// when known (local models); hosted ids are ranked by name.
pub fn hint(spec: &str, billions: Option<f64>) -> &'static str {
    if spec.starts_with(crate::byok::pi::PREFIX) || !spec.starts_with("ollama/") {
        let id = spec.rsplit('/').next().unwrap_or(spec);
        return match model_strength(id) {
            100 => "長い作業・調査・複数ファイルの変更向け",
            80 => "ふだんの開発作業・要約向け",
            30 => "短い質問・軽い編集向け（速い）",
            _ => "ふだんの作業向け",
        };
    }
    match billions.or_else(|| billions_from_name(spec.trim_start_matches("ollama/"))) {
        Some(b) if b >= 30.0 => "複数ファイルの作業向け（重い）",
        Some(b) if b >= 12.0 => "ふだんの編集・調査向け",
        Some(b) if b >= 6.0 => "小さな編集・要約向け",
        Some(_) => "短い質問・1ファイルの軽い編集向け",
        None => "この端末のモデル（大きさ不明）",
    }
}

/// Hints for every spec the picker lists (plus the default), keyed by spec.
pub fn hints(specs: &[String], local: &[LocalModel]) -> Value {
    let sizes: HashMap<&str, f64> = local.iter().map(|m| (m.spec.as_str(), m.billions)).collect();
    let mut map = serde_json::Map::new();
    for spec in specs {
        let known = sizes.get(spec.as_str()).copied().filter(|b| *b > 0.0);
        map.insert(spec.clone(), json!(hint(spec, known)));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn byok(id: &str, model: &str) -> ByokChoice {
        ByokChoice { reference: format!("byok:{id}/{model}"), model: model.into() }
    }
    fn local(name: &str, billions: f64, bytes: u64) -> LocalModel {
        LocalModel { spec: format!("ollama/{name}"), billions, bytes }
    }

    #[test]
    fn parameter_sizes_parse() {
        assert_eq!(parse_params("7.6B"), Some(7.6));
        assert_eq!(parse_params("70b"), Some(70.0));
        assert!((parse_params("494.03M").unwrap() - 0.49403).abs() < 1e-9);
        assert_eq!(parse_params("unknown"), None);
        assert_eq!(parse_params(""), None);
        assert_eq!(billions_from_name("qwen2.5:3b"), Some(3.0));
        assert_eq!(billions_from_name("llama3.1:70b-instruct-q4_0"), Some(70.0));
        assert_eq!(billions_from_name("gemma3:27b"), Some(27.0));
        assert_eq!(billions_from_name("llama3:latest"), None);
        assert_eq!(billions_from_name("nomic-embed-text"), None);
    }

    #[test]
    fn a_byok_connection_beats_any_local_model() {
        let picked = pick(&[byok("c1", "claude-sonnet-5")], &[local("llama3.1:70b", 70.0, 40_000_000_000)]);
        assert_eq!(picked, Some(("byok:c1/claude-sonnet-5".to_owned(), Source::Byok)));
    }

    #[test]
    fn among_connections_the_strongest_model_wins_and_ties_keep_the_first() {
        let choices = [byok("a", "gpt-5-mini"), byok("b", "claude-opus-5"), byok("c", "claude-opus-5-1"), byok("d", "claude-haiku-5")];
        assert_eq!(pick(&choices, &[]).unwrap().0, "byok:b/claude-opus-5");
        assert_eq!(pick(&[byok("x", "mystery-1")], &[]).unwrap().1, Source::Byok);
    }

    #[test]
    fn without_a_connection_the_largest_installed_model_is_chosen() {
        let installed = [local("qwen2.5:3b", 3.0, 1_900_000_000), local("gemma3:27b", 27.0, 17_000_000_000), local("llama3.1:8b", 8.0, 4_900_000_000)];
        assert_eq!(pick(&[], &installed), Some(("ollama/gemma3:27b".to_owned(), Source::Local)));
        // equal parameter counts: the bigger file (a heavier quantisation) wins
        let tied = [local("a:7b-q4", 7.0, 4_000_000_000), local("a:7b-q8", 7.0, 8_000_000_000)];
        assert_eq!(pick(&[], &tied).unwrap().0, "ollama/a:7b-q8");
        assert_eq!(pick(&[], &[]), None);
    }

    #[test]
    fn tags_become_local_models_without_embedders() {
        let body = json!({"models":[
            {"name":"qwen2.5:3b","size":1_900_000_000u64,"details":{"family":"qwen2","parameter_size":"3.1B"}},
            {"name":"nomic-embed-text:latest","size":274_000_000u64,"details":{"family":"nomic-bert","parameter_size":"137M"}},
            {"name":"llama3.1:70b","size":40_000_000_000u64,"details":{"family":"llama"}},
            {"name":"","size":1}, {"size":2}
        ]});
        let found = local_from_tags(&body);
        assert_eq!(found.iter().map(|m| m.spec.as_str()).collect::<Vec<_>>(), ["ollama/qwen2.5:3b", "ollama/llama3.1:70b"]);
        assert_eq!(found[0].billions, 3.1);
        assert_eq!(found[1].billions, 70.0, "falls back to the tag when details carry no size");
        assert_eq!(pick(&[], &found).unwrap().0, "ollama/llama3.1:70b");
    }

    #[test]
    fn the_old_default_is_only_the_last_resort() {
        assert_eq!(FALLBACK, "ollama/qwen2.5:3b");
        assert_eq!(pick(&[], &[]).map(|p| p.0), None, "pick itself never invents one");
    }

    #[test]
    fn every_model_gets_a_one_line_hint() {
        assert_eq!(hint("ollama/qwen2.5:3b", None), "短い質問・1ファイルの軽い編集向け");
        assert_eq!(hint("ollama/llama3.1:8b", None), "小さな編集・要約向け");
        assert_eq!(hint("ollama/gemma3:27b", None), "ふだんの編集・調査向け");
        assert_eq!(hint("ollama/llama3.1:70b", None), "複数ファイルの作業向け（重い）");
        assert_eq!(hint("ollama/mystery:latest", Some(32.0)), "複数ファイルの作業向け（重い）");
        assert_eq!(hint("ollama/mystery:latest", None), "この端末のモデル（大きさ不明）");
        assert_eq!(hint("byok:c1/claude-opus-5", None), "長い作業・調査・複数ファイルの変更向け");
        assert_eq!(hint("byok:c1/claude-haiku-5", None), "短い質問・軽い編集向け（速い）");
        let map = hints(&["ollama/a:7b".to_owned(), "ollama/b:latest".to_owned()], &[local("b:latest", 40.0, 1)]);
        assert_eq!(map["ollama/a:7b"], "小さな編集・要約向け");
        assert_eq!(map["ollama/b:latest"], "複数ファイルの作業向け（重い）");
    }
}
