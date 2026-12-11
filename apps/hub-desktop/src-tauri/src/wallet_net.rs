//! ソラナ・ビットコインの読み取りに使う通信と、2つの提供元の照合。
//! 通信は既存の Rust の HTTP（匿名モードなら Tor）。窓の CSP は広げず、運営者のサーバーも通さない。
//! 提供元の答えが割れたら、送金は止める（`wallet_providers_disagree`）。

use std::fmt::Debug;
use std::time::Duration;

use serde_json::{json, Value};

#[allow(async_fn_in_trait)]
pub trait Net: Sync {
    async fn get_json(&self, url: &str) -> Result<Value, String>;
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String>;
    async fn post_text(&self, url: &str, body: &str) -> Result<String, String>;
}

/// 本番の通信。`Dest::Rpc` は匿名モードで Tor を通る。
pub struct Live;

const MAX_REPLY: usize = 2 * 1024 * 1024;

fn client() -> Result<reqwest::Client, String> {
    crate::anon_http::shared_client(crate::tor_net::Dest::Rpc, Duration::from_secs(20), true)
        .map_err(|_| "rpc_unavailable".to_owned())
}

async fn read_text(response: reqwest::Response) -> Result<String, String> {
    let status = response.status().as_u16();
    if status == 429 { return Err("rpc_rate_limited".into()); }
    if response.content_length().is_some_and(|len| len as usize > MAX_REPLY) { return Err("rpc_bad_response".into()); }
    let bytes = response.bytes().await.map_err(|_| "rpc_unreachable".to_owned())?;
    if bytes.len() > MAX_REPLY { return Err("rpc_bad_response".into()); }
    let text = String::from_utf8(bytes.to_vec()).map_err(|_| "rpc_bad_response".to_owned())?;
    if !(200..300).contains(&status) { return Err(format!("rpc_status_{status}:{}", text.chars().take(200).collect::<String>())); }
    Ok(text)
}

impl Net for Live {
    async fn get_json(&self, url: &str) -> Result<Value, String> {
        let response = client()?.get(url).header("accept", "application/json").send().await.map_err(|_| "rpc_unreachable".to_owned())?;
        serde_json::from_str(&read_text(response).await?).map_err(|_| "rpc_bad_response".to_owned())
    }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
        let response = client()?.post(url).json(body).send().await.map_err(|_| "rpc_unreachable".to_owned())?;
        serde_json::from_str(&read_text(response).await?).map_err(|_| "rpc_bad_response".to_owned())
    }
    async fn post_text(&self, url: &str, body: &str) -> Result<String, String> {
        // Horizon（Stellar）の取引の送信は、`tx=` で始まるフォーム形式。ほかは平文。
        let content_type = if body.starts_with("tx=") { "application/x-www-form-urlencoded" } else if body.starts_with('{') { "application/json" } else { "text/plain" };
        let response = client()?.post(url).header("content-type", content_type).body(body.to_owned())
            .send().await.map_err(|_| "rpc_unreachable".to_owned())?;
        read_text(response).await
    }
}

/// 2つの答えが揃ったときだけ値を返す。片方でも失敗なら、その失敗を返す。割れたら `wallet_providers_disagree`。
pub fn agree<T: PartialEq + Debug>(first: Result<T, String>, second: Result<T, String>) -> Result<T, String> {
    match (first, second) {
        (Ok(a), Ok(b)) if a == b => Ok(a),
        (Ok(_), Ok(_)) => Err("wallet_providers_disagree".into()),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

/// JSON-RPC 1回。`error` は文字列にして返す。
pub async fn json_rpc<N: Net>(net: &N, endpoint: &str, method: &str, params: Value) -> Result<Value, String> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let reply = net.post_json(endpoint, &body).await?;
    if let Some(error) = reply.get("error") {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        if matches!(code, 429 | -32005) { return Err("rpc_rate_limited".into()); }
        let message = error.get("message").and_then(Value::as_str).unwrap_or("rpc_error");
        return Err(format!("rpc:{}", message.chars().take(200).collect::<String>()));
    }
    reply.get("result").cloned().ok_or_else(|| "rpc_bad_response".to_owned())
}

/// 10進の文字列（先頭0なし）を u64 に。
pub fn parse_u64(raw: &str) -> Result<u64, String> {
    if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|b| b.is_ascii_digit()) || (raw.len() > 1 && raw.starts_with('0')) {
        return Err("wallet_params_invalid".into());
    }
    raw.parse::<u64>().map_err(|_| "wallet_params_invalid".to_owned())
}

/// 最小単位 `atomic` を `decimals` 桁の10進表記に（末尾の0は落とす）。
pub fn format_units(atomic: u128, decimals: u32) -> String {
    // 整数の文字列を桁で切る。冪乗を使わないので、どの桁数でも溢れず割れず、値は正確。
    let digits = atomic.to_string();
    let decimals = decimals as usize;
    if decimals == 0 { return digits; }
    let padded = if digits.len() <= decimals { format!("{}{digits}", "0".repeat(decimals + 1 - digits.len())) } else { digits };
    let (whole, frac) = padded.split_at(padded.len() - decimals);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() { whole.to_owned() } else { format!("{whole}.{frac}") }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// 試験用の通信。URL（と JSON-RPC の method）ごとの答えを登録する。実通信はしない。
    pub type RpcScript = Box<dyn Fn(&str, &str, &Value) -> Result<Value, String> + Send + Sync>;

    pub struct Fake {
        pub routes: Mutex<Vec<(String, Result<Value, String>)>>,
        pub log: Mutex<Vec<String>>,
        /// JSON-RPC の台本: (url, method, params) -> result。Err は通信の失敗として返す。
        pub rpc: Mutex<Option<RpcScript>>,
    }

    impl Fake {
        pub fn new() -> Self { Fake { routes: Mutex::new(Vec::new()), log: Mutex::new(Vec::new()), rpc: Mutex::new(None) } }
        pub fn on(&self, key: &str, reply: Result<Value, String>) { self.routes.lock().unwrap().push((key.to_owned(), reply)); }
        fn lookup(&self, key: &str) -> Result<Value, String> {
            self.log.lock().unwrap().push(key.to_owned());
            self.routes.lock().unwrap().iter().find(|(k, _)| k == key || k.strip_suffix('*').is_some_and(|prefix| key.starts_with(prefix))).map(|(_, v)| v.clone())
                .unwrap_or_else(|| Err(format!("fake_no_route:{key}")))
        }
    }

    impl Net for Fake {
        async fn get_json(&self, url: &str) -> Result<Value, String> { self.lookup(url) }
        async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
            let method = body.get("method").and_then(Value::as_str).unwrap_or("");
            let key = format!("{url}#{method}");
            if let Some(script) = self.rpc.lock().unwrap().as_ref() {
                self.log.lock().unwrap().push(key);
                return script(url, method, body.get("params").unwrap_or(&Value::Null)).map(|result| json!({"result": result}));
            }
            self.lookup(&key)
        }
        async fn post_text(&self, url: &str, _body: &str) -> Result<String, String> {
            self.lookup(url).map(|v| v.as_str().unwrap_or_default().to_owned())
        }
    }
}

#[cfg(test)]
mod wallet_net_tests {
    use super::*;

    #[test]
    fn wallet_agree_requires_equal_answers() {
        assert_eq!(agree(Ok(5u64), Ok(5)).unwrap(), 5);
        assert_eq!(agree(Ok(5u64), Ok(6)).unwrap_err(), "wallet_providers_disagree");
        assert_eq!(agree::<u64>(Err("rpc_unreachable".into()), Ok(6)).unwrap_err(), "rpc_unreachable");
        assert_eq!(agree::<u64>(Ok(1), Err("rpc_bad_response".into())).unwrap_err(), "rpc_bad_response");
    }

    #[test]
    fn wallet_units_format() {
        assert_eq!(format_units(1_500_000_000, 9), "1.5");
        assert_eq!(format_units(5, 8), "0.00000005");
        assert_eq!(format_units(100_000_000, 8), "1");
        assert_eq!(format_units(7, 0), "7");
        assert_eq!(format_units(1, 39), format!("0.{}1", "0".repeat(38)));
        assert_eq!(format_units(u128::MAX, 0), u128::MAX.to_string());
        assert_eq!(format_units(120, 2), "1.2");
        assert_eq!(format_units(0, 255), "0");
        assert!(format_units(5, 255).starts_with("0.") && format_units(5, 255).ends_with('5'));
    }

    #[test]
    fn wallet_parse_u64_strict() {
        assert_eq!(parse_u64("10").unwrap(), 10);
        assert!(parse_u64("").is_err() && parse_u64("01").is_err() && parse_u64("-1").is_err() && parse_u64("1.5").is_err());
        assert!(parse_u64("18446744073709551616").is_err());
    }
}
