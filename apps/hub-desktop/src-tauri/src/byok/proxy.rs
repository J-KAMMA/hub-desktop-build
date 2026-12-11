//! Per-run model proxy for "AIの接続" (docs/hub-harness-swap/PLAN.md, decision 3, 2026-10-18).
//!
//! The engine never holds the API key. Each Pi run that names a connection gets its own proxy on
//! `127.0.0.1` and a random one-time token. The engine sends the token where a provider expects
//! its key; the proxy checks it in constant time, replaces it with the key read from the OS
//! credential store, and forwards the request to that connection's upstream only:
//! - one upstream origin, fixed per run (the connection's base URL), no redirects followed;
//! - only the request paths the run's API needs (`POST` to the messages / responses /
//!   chat-completions / generateContent endpoint), only allowlisted request headers;
//! - bounded request size, response size and idle time;
//! - alive only while the run is: dropping the [`ProxyHandle`] (run end or cancel) stops the
//!   listener and every in-flight connection, and the token dies with it.
//! Nothing here logs requests, responses, tokens or keys.

use super::market::{self, ApiReply, ApiRequest, ApiTransport, Listing, Network, Pay, Signer};
use super::market_channel::{Chain, PayPlans};
use super::store::Kind;
use crate::run_budget::{Hold, RunBudget};
use serde_json::{json, Value};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::{AbortHandle, JoinSet};

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_RESPONSE: usize = 64 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(120);
const MAX_CONNECTIONS: usize = 8;
const FORWARDED_HEADERS: [&str; 4] = ["content-type", "accept", "anthropic-version", "anthropic-beta"];

/// What the proxy forwards to. No `Debug`: it carries the key.
pub(super) struct Upstream {
    pub kind: Kind,
    /// Base URL without a trailing slash, already validated by `http::base_url` (or, in tests,
    /// a loopback fixture).
    pub base: String,
    pub model: String,
    /// Empty for a keyless loopback endpoint.
    pub key: String,
}

/// Owning this keeps the run's proxy alive; dropping it stops the proxy.
pub struct ProxyHandle {
    addr: SocketAddr,
    token: String,
    accept: AbortHandle,
    /// Market proxies only: set once a turn was refused because the run's spend cap was used up.
    exhausted: Option<Arc<AtomicBool>>,
}

impl ProxyHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
    /// The one-time token the engine presents. Not the API key.
    pub fn token(&self) -> &str {
        &self.token
    }
    /// A market proxy's "cap used up" flag (`None` for a key proxy). The run's wait task reads it to end the run as
    /// `stopped_budget` instead of `failed`.
    pub fn exhausted_flag(&self) -> Option<Arc<AtomicBool>> {
        self.exhausted.clone()
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        // Aborting the accept task drops its JoinSet, which aborts every in-flight connection.
        self.accept.abort();
    }
}

fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a proxy forwards to: one connection's key upstream, or the run's market listing.
enum Backend {
    Key { upstream: Upstream, client: reqwest::Client },
    Market(MarketUpstream),
}

/// Starts the proxy for one run. Must be called inside a Tokio runtime.
pub(super) fn start(upstream: Upstream) -> Result<ProxyHandle, &'static str> {
    let local = super::http::is_loopback_base(&upstream.base);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .https_only(!local)
        .user_agent("JKammaHubDesktop/1")
        .build()
        .map_err(|_| "byok_proxy_unavailable")?;
    start_backend(Backend::Key { upstream, client }, None)
}

/// Starts the proxy of a `market:` model run (the `Market` upstream kind). It holds no key: the seller is paid, not
/// authenticated.
pub(super) fn start_market(market: MarketUpstream) -> Result<ProxyHandle, &'static str> {
    let exhausted = Arc::clone(&market.exhausted);
    start_backend(Backend::Market(market), Some(exhausted))
}

fn start_backend(backend: Backend, exhausted: Option<Arc<AtomicBool>>) -> Result<ProxyHandle, &'static str> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|_| "byok_proxy_unavailable")?;
    listener.set_nonblocking(true).map_err(|_| "byok_proxy_unavailable")?;
    let addr = listener.local_addr().map_err(|_| "byok_proxy_unavailable")?;
    let listener = TcpListener::from_std(listener).map_err(|_| "byok_proxy_unavailable")?;
    let token = random_token();
    let shared = Arc::new((backend, token.clone(), addr.port()));
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let accept = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let Ok((stream, peer)) = listener.accept().await else { continue };
            while connections.try_join_next().is_some() {}
            if !peer.ip().is_loopback() {
                continue;
            }
            let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else {
                let _ = respond_status(stream, 503).await;
                continue;
            };
            let shared = Arc::clone(&shared);
            connections.spawn(async move {
                let _permit = permit;
                let (backend, token, port) = &*shared;
                let _ = match backend {
                    Backend::Key { upstream, client } => {
                        tokio::time::timeout(IDLE * 4, serve(stream, upstream, token, client, *port)).await
                    }
                    Backend::Market(market) => tokio::time::timeout(IDLE * 4, serve_market(stream, market, token, *port)).await,
                };
            });
        }
    })
    .abort_handle();
    Ok(ProxyHandle { addr, token, accept, exhausted })
}

struct Request {
    method: String,
    path: String,
    query: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_request(stream: &mut TcpStream) -> Result<Request, u16> {
    let mut buffer = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let count = tokio::time::timeout(IDLE, stream.read(&mut chunk)).await.map_err(|_| 408u16)?.map_err(|_| 400u16)?;
        if count == 0 {
            return Err(400);
        }
        buffer.extend_from_slice(&chunk[..count]);
        if let Some(end) = buffer.windows(4).position(|part| part == b"\r\n\r\n") {
            break end;
        }
        if buffer.len() > MAX_HEAD {
            return Err(431);
        }
    };
    let head = std::str::from_utf8(&buffer[..head_end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut start = lines.next().ok_or(400u16)?.split(' ');
    let method = start.next().ok_or(400u16)?.to_owned();
    let target = start.next().ok_or(400u16)?;
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_owned(), Some(query.to_owned())),
        None => (target.to_owned(), None),
    };
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    if headers.iter().any(|(name, _)| name == "transfer-encoding") {
        return Err(411);
    }
    let length = match headers.iter().find(|(name, _)| name == "content-length") {
        Some((_, value)) => value.parse::<usize>().map_err(|_| 400u16)?,
        None => 0,
    };
    if length > MAX_BODY {
        return Err(413);
    }
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < length {
        let count = tokio::time::timeout(IDLE, stream.read(&mut chunk)).await.map_err(|_| 408u16)?.map_err(|_| 400u16)?;
        if count == 0 {
            return Err(400);
        }
        body.extend_from_slice(&chunk[..count]);
    }
    body.truncate(length);
    Ok(Request { method, path, query, headers, body })
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

/// A web page in a browser (a tab, or any site in the user's normal browser) must not reach the proxy even by
/// DNS rebinding: browsers send `Origin` on cross-origin POSTs and `Sec-Fetch-Site` always (Node fetch sends only `Sec-Fetch-Mode`, so that one is not used), and the `Host` of a
/// rebound name is not the loopback address. The run's SDK sends neither header and the exact loopback host (2026-12-04).
fn from_loopback_client(request: &Request, port: u16) -> bool {
    if header(request, "origin").is_some() || header(request, "sec-fetch-site").is_some() {
        return false;
    }
    header(request, "host").is_some_and(|host| {
        let host = host.to_ascii_lowercase();
        host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
    })
}

/// The token wherever the run's SDK puts a key: `x-api-key`, `Authorization: Bearer`,
/// `x-goog-api-key`, or Gemini's `key=` query parameter.
fn presented_token(request: &Request) -> Option<String> {
    header(request, "x-api-key")
        .or_else(|| header(request, "authorization").and_then(|value| value.strip_prefix("Bearer ")))
        .or_else(|| header(request, "x-goog-api-key"))
        .map(str::to_owned)
        .or_else(|| {
            request.query.as_deref().and_then(|query| {
                query.split('&').find_map(|pair| pair.strip_prefix("key=").map(str::to_owned))
            })
        })
}

fn base_path(base: &str) -> String {
    reqwest::Url::parse(base).map(|url| url.path().trim_end_matches('/').to_owned()).unwrap_or_default()
}

/// Upstream URL for an allowed request, or `None`.
fn allowed_target(upstream: &Upstream, request: &Request) -> Option<String> {
    if request.method != "POST" {
        return None;
    }
    let prefix = base_path(&upstream.base);
    let origin = upstream.base.strip_suffix(prefix.as_str()).unwrap_or(&upstream.base);
    let path = request.path.as_str();
    let query_ok = |allowed: &[&str]| {
        request.query.as_deref().map_or(true, |query| {
            query.split('&').all(|pair| pair.starts_with("key=") || allowed.contains(&pair))
        })
    };
    let (ok, query) = match upstream.kind {
        // The Anthropic SDK posts beta-capable messages as `/v1/messages?beta=true`.
        Kind::Anthropic => {
            let beta = request.query.as_deref() == Some("beta=true");
            (path == format!("{prefix}/v1/messages") && (request.query.is_none() || beta), beta.then_some("beta=true"))
        }
        Kind::Openai => (path == format!("{prefix}/responses") && request.query.is_none(), None),
        Kind::OpenaiCompatible => (path == format!("{prefix}/chat/completions") && request.query.is_none(), None),
        Kind::Google => {
            let model = format!("{prefix}/v1beta/models/{}", upstream.model);
            let stream = path == format!("{model}:streamGenerateContent");
            let once = path == format!("{model}:generateContent");
            let sse = request.query.as_deref().is_some_and(|query| query.split('&').any(|pair| pair == "alt=sse"));
            ((stream || once) && query_ok(&["alt=sse"]), sse.then_some("alt=sse"))
        }
    };
    ok.then(|| match query {
        Some(query) => format!("{origin}{path}?{query}"),
        None => format!("{origin}{path}"),
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

async fn respond_status(mut stream: TcpStream, status: u16) -> std::io::Result<()> {
    let head = format!("HTTP/1.1 {status} {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", reason(status));
    stream.write_all(head.as_bytes()).await?;
    stream.shutdown().await
}

async fn serve(mut stream: TcpStream, upstream: &Upstream, token: &str, client: &reqwest::Client, port: u16) -> std::io::Result<()> {
    let request = match read_request(&mut stream).await {
        Ok(request) => request,
        Err(status) => return respond_status(stream, status).await,
    };
    if !from_loopback_client(&request, port) {
        return respond_status(stream, 403).await;
    }
    let presented = presented_token(&request).unwrap_or_default();
    if presented.len() != token.len() || !bool::from(presented.as_bytes().ct_eq(token.as_bytes())) {
        return respond_status(stream, 401).await;
    }
    let Some(target) = allowed_target(upstream, &request) else {
        return respond_status(stream, 403).await;
    };
    let mut outgoing = client.post(target).body(request.body.clone());
    for name in FORWARDED_HEADERS {
        if let Some(value) = header(&request, name) {
            outgoing = outgoing.header(name, value);
        }
    }
    if !upstream.key.is_empty() {
        outgoing = match upstream.kind {
            Kind::Anthropic => outgoing.header("x-api-key", &upstream.key),
            Kind::Google => outgoing.header("x-goog-api-key", &upstream.key),
            Kind::Openai | Kind::OpenaiCompatible => outgoing.bearer_auth(&upstream.key),
        };
    }
    let mut response = match outgoing.send().await {
        Ok(response) => response,
        Err(_) => return respond_status(stream, 502).await,
    };
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.contains(['\r', '\n']))
        .unwrap_or("application/octet-stream")
        .to_owned();
    let head = format!("HTTP/1.1 {status} {}\r\ncontent-type: {content_type}\r\nconnection: close\r\n\r\n", reason(status));
    stream.write_all(head.as_bytes()).await?;
    let mut sent = 0usize;
    loop {
        let chunk = match tokio::time::timeout(IDLE, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            _ => break,
        };
        sent += chunk.len();
        if sent > MAX_RESPONSE {
            break;
        }
        stream.write_all(&chunk).await?;
    }
    stream.shutdown().await
}

// ---------------------------------------------------------------------------------------------- market upstream

/// The only path (and method) an engine may use against a market-model proxy.
pub(super) const MARKET_PATH: &str = "/v1/chat/completions";
/// The same call under the listing's base URL.
const MARKET_CALL_PATH: &str = "/chat/completions";

/// What a streaming seller reply sends to the engine's connection: the head once, then the body as it arrives.
pub enum Part {
    Head { status: u16, content_type: String },
    Chunk(Vec<u8>),
}

/// What one turn gave back. `streamed`: the body already went to the engine through the sink.
pub struct TurnReply {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub streamed: bool,
    /// What this turn paid the seller (atomic units of the run's asset; 0 for a free answer).
    pub paid: u128,
}

/// One paid chat turn against the run's listing. The real one asks the wallet (`LiveTurns`); a test supplies its own.
pub trait MarketTurns: Send + Sync + 'static {
    /// `body` is the engine's request. `sink` is `Some` only when a seller SSE answer may pass straight through.
    /// The error is a stable code (`agent_market_pay::stable_error` maps it again before the engine sees it).
    fn run<'a>(&'a self, body: Value, sink: Option<mpsc::Sender<Part>>) -> Pin<Box<dyn Future<Output = Result<TurnReply, String>> + Send + 'a>>;
}

/// The `Market` upstream: no key and no base URL here, only the run's model, whether the listing streams, and the turn runner.
pub(super) struct MarketUpstream {
    pub model: String,
    /// The listing declares `stream` (SSE passes through). When it does not, the proxy asks for a plain answer and re-emits it.
    pub stream: bool,
    pub turns: Arc<dyn MarketTurns>,
    /// Set when a turn was refused because the cap is used up.
    pub exhausted: Arc<AtomicBool>,
}

fn clean_content_type(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_control()).take(120).collect();
    if clean.is_empty() { "application/octet-stream".to_owned() } else { clean }
}

fn error_body(code: &str, message: &str) -> String {
    json!({ "error": { "message": message, "type": "hub_market_error", "code": code } }).to_string()
}

async fn respond_body(mut stream: TcpStream, status: u16, content_type: &str, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        reason(status),
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

/// An OpenAI-shaped refusal. Every refusal of ours is a 403 or a 400, never a 402 (the engine must not take it for a seller) and
/// never a 5xx (the engine's retry must not send a paid request again by itself).
async fn respond_error(stream: TcpStream, status: u16, code: &str, message: &str) -> std::io::Result<()> {
    respond_body(stream, status, "application/json", &error_body(code, message)).await
}

fn refusal_message(code: &str) -> &'static str {
    match code {
        "run_budget_exhausted" => "The spend cap of this run is used up. This turn was not sent.",
        "run_budget_unset" => "This run has no spend cap for this listing. This turn was not sent.",
        "approval_denied" => "The payment was not approved. This turn was not sent.",
        "run_cancelled" => "The run was cancelled. This turn was not sent.",
        "market_over_listed_max" => "The price is above the listed maximum. This turn was not paid.",
        "market_private_blocked" => "This run is private and cannot use the market.",
        "market_seller_error" => "The seller failed after the payment. The turn is not repeated automatically.",
        _ => "The market call did not complete.",
    }
}

/// Seller's chat completion (one JSON object) as one OpenAI SSE chunk plus `[DONE]`. Tool calls keep their OpenAI shape; the
/// streaming form only adds the per-call `index` its readers expect. `None` when the answer is not a chat completion.
pub(crate) fn sse_from_completion(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let choices = value.get("choices")?.as_array()?;
    let mut out_choices = Vec::new();
    for (i, choice) in choices.iter().enumerate() {
        let message = choice.get("message").cloned().unwrap_or(Value::Null);
        let mut delta = serde_json::Map::new();
        delta.insert("role".into(), json!("assistant"));
        for key in ["content", "reasoning_content", "refusal"] {
            if let Some(text) = message.get(key).filter(|v| !v.is_null()) {
                delta.insert(key.into(), text.clone());
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            let calls: Vec<Value> = calls
                .iter()
                .enumerate()
                .map(|(n, call)| {
                    let mut call = call.clone();
                    if let Some(map) = call.as_object_mut() {
                        map.insert("index".into(), json!(n));
                    }
                    call
                })
                .collect();
            if !calls.is_empty() {
                delta.insert("tool_calls".into(), Value::Array(calls));
            }
        }
        let finish = choice.get("finish_reason").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!("stop"));
        out_choices.push(json!({ "index": choice.get("index").cloned().unwrap_or(json!(i)), "delta": Value::Object(delta), "finish_reason": finish }));
    }
    let mut chunk = json!({
        "id": value.get("id").cloned().unwrap_or(json!("market")),
        "object": "chat.completion.chunk",
        "created": value.get("created").cloned().unwrap_or(json!(0)),
        "model": value.get("model").cloned().unwrap_or(json!("")),
        "choices": out_choices,
    });
    if let Some(usage) = value.get("usage").filter(|u| u.is_object()) {
        chunk["usage"] = usage.clone();
    }
    Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
}

async fn write_parts(stream: &mut TcpStream, mut rx: mpsc::Receiver<Part>) -> bool {
    let mut head_written = false;
    while let Some(part) = rx.recv().await {
        let written = match part {
            Part::Head { status, content_type } => {
                head_written = true;
                let head = format!(
                    "HTTP/1.1 {status} {}\r\ncontent-type: {}\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n",
                    reason(status),
                    clean_content_type(&content_type)
                );
                stream.write_all(head.as_bytes()).await.is_ok()
            }
            Part::Chunk(bytes) => stream.write_all(&bytes).await.is_ok(),
        };
        if !written {
            // The engine is gone. Returning drops the receiver, so the seller read stops; the turn is still settled.
            break;
        }
    }
    head_written
}

async fn serve_market(mut stream: TcpStream, market: &MarketUpstream, token: &str, port: u16) -> std::io::Result<()> {
    let request = match read_request(&mut stream).await {
        Ok(request) => request,
        Err(status) => return respond_status(stream, status).await,
    };
    if !from_loopback_client(&request, port) {
        return respond_status(stream, 403).await;
    }
    let presented = presented_token(&request).unwrap_or_default();
    if presented.len() != token.len() || !bool::from(presented.as_bytes().ct_eq(token.as_bytes())) {
        return respond_status(stream, 401).await;
    }
    if request.method != "POST" || request.path != MARKET_PATH || request.query.is_some() {
        return respond_status(stream, 403).await;
    }
    let Ok(mut body) = serde_json::from_slice::<Value>(&request.body) else {
        return respond_error(stream, 400, "invalid_request", "The request body is not JSON.").await;
    };
    if body.get("model").and_then(Value::as_str) != Some(market.model.as_str()) {
        return respond_error(stream, 403, "market_model_not_allowed", "This run may use only its own model.").await;
    }
    let wants_stream = body.get("stream").and_then(Value::as_bool) == Some(true);
    if wants_stream && !market.stream {
        // The listing does not stream: ask the seller for a plain answer. This is the one change made to the body.
        if let Some(map) = body.as_object_mut() {
            map.insert("stream".into(), Value::Bool(false));
            map.remove("stream_options");
        }
    }
    let (tx, rx) = mpsc::channel::<Part>(32);
    let sink = (wants_stream && market.stream).then_some(tx);
    let (result, head_written) = {
        let writer = write_parts(&mut stream, rx);
        tokio::join!(market.turns.run(body, sink), writer)
    };
    let reply = match result {
        Ok(reply) => reply,
        Err(error) => {
            let code = crate::agent_market_pay::stable_error(&error);
            if code == "run_budget_exhausted" {
                market.exhausted.store(true, Ordering::SeqCst);
            }
            if head_written {
                return stream.shutdown().await;
            }
            return respond_error(stream, 403, &code, refusal_message(&code)).await;
        }
    };
    if reply.streamed {
        return stream.shutdown().await;
    }
    // A seller error after a payment must not look like a transient server error: the engine retries those by itself, and every
    // retry would be a new paid request. It becomes a plain 400 that no engine retries.
    if reply.paid > 0 && (reply.status == 429 || reply.status >= 500) {
        return respond_error(stream, 400, "market_seller_error", refusal_message("market_seller_error")).await;
    }
    if wants_stream && (200..300).contains(&reply.status) {
        // A plain answer to a streaming request: one SSE chunk, then [DONE]. The payment is already settled either way.
        return match sse_from_completion(&reply.body) {
            Some(sse) => {
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
                stream.write_all(head.as_bytes()).await?;
                stream.write_all(sse.as_bytes()).await?;
                stream.shutdown().await
            }
            None => respond_error(stream, 403, "market_bad_reply", "The seller answer was not a chat completion.").await,
        };
    }
    respond_body(stream, reply.status, &clean_content_type(&reply.content_type), &reply.body).await
}

/// The client every market turn uses: https only (loopback http only for the local test chain), no redirects, no total timeout
/// (a streamed answer may be long; each read has its own idle limit).
pub(crate) fn seller_client(local: bool) -> Result<reqwest::Client, &'static str> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .https_only(!local)
        .user_agent("JKammaHubDesktop/1");
    if local {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| "byok_unreachable")
}

/// Seller transport of a market turn. A 2xx `text/event-stream` answer goes to the engine as it arrives (when there is a sink);
/// everything else, including a 402, is read whole like `market::HttpApiTransport`.
pub(crate) struct SellerTransport {
    client: reqwest::Client,
    sink: Option<mpsc::Sender<Part>>,
    streamed: AtomicBool,
}

impl SellerTransport {
    pub(crate) fn new(client: reqwest::Client, sink: Option<mpsc::Sender<Part>>) -> SellerTransport {
        SellerTransport { client, sink, streamed: AtomicBool::new(false) }
    }

    pub(crate) fn streamed(&self) -> bool {
        self.streamed.load(Ordering::SeqCst)
    }
}

impl ApiTransport for SellerTransport {
    async fn send(&self, method: &str, url: &str, json_body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
        let method = if method == "GET" { reqwest::Method::GET } else { reqwest::Method::POST };
        let accept = if self.sink.is_some() { "text/event-stream, application/json" } else { "application/json" };
        let mut request = self.client.request(method, url).header("accept", accept);
        if let Some(text) = json_body {
            request = request.header("content-type", "application/json").body(text.to_owned());
        }
        if let Some((name, value, key)) = pay {
            request = request.header(name, value);
            if let Some(key) = key {
                request = request.header("hub-idempotency-key", key);
            }
        }
        let mut response = tokio::time::timeout(Duration::from_secs(120), request.send())
            .await
            .map_err(|_| "byok_timeout".to_owned())?
            .map_err(|_| "byok_unreachable".to_owned())?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let payment_required = header("payment-required");
        let payment_response = header("payment-response").or_else(|| header("x-payment-response"));
        let content_type = header("content-type");
        let subscription = header("hub-subscription");
        let payment_status = header("hub-payment-status");
        let retry_after = header("retry-after").and_then(|v| v.trim().parse::<u64>().ok());
        let sse = content_type.as_deref().is_some_and(|c| c.to_ascii_lowercase().starts_with("text/event-stream"));
        if let (Some(sink), true, true) = (&self.sink, (200..300).contains(&status), sse) {
            let head = Part::Head { status, content_type: content_type.clone().unwrap_or_default() };
            if sink.send(head).await.is_ok() {
                let mut sent = 0usize;
                loop {
                    let chunk = match tokio::time::timeout(IDLE, response.chunk()).await {
                        Ok(Ok(Some(chunk))) => chunk,
                        _ => break,
                    };
                    sent += chunk.len();
                    if sent > MAX_RESPONSE || sink.send(Part::Chunk(chunk.to_vec())).await.is_err() {
                        break;
                    }
                }
                self.streamed.store(true, Ordering::SeqCst);
            }
            return Ok(ApiReply { status, payment_required, payment_response, payment_status, content_type, body: Vec::new(), truncated: false, subscription, retry_after });
        }
        let mut body = Vec::new();
        let mut truncated = false;
        loop {
            let chunk = match tokio::time::timeout(IDLE, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => break,
                _ => return Err("byok_connection_lost".to_owned()),
            };
            let room = market::MAX_API_TEXT_BYTES - body.len();
            if chunk.len() > room {
                body.extend_from_slice(&chunk[..room]);
                truncated = true;
                break;
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ApiReply { status, payment_required, payment_response, payment_status, content_type, body, truncated, subscription, retry_after })
    }
}

/// What a turn needs to know about the run's listing. Built once, at start, from the checked listing.
pub(crate) struct TurnSpec {
    pub listing: Listing,
    /// The asset the run pays in for this listing (the first, in the fixed order, that the listing accepts and the run has a cap for).
    pub asset: &'static str,
    /// The listing's declared maximum per call in `asset`.
    pub per_call_max: u128,
    pub nets: Vec<Network>,
}

pub(crate) struct TurnDone {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub truncated: bool,
    pub paid: u128,
}

/// One turn, in the order of DESIGN section 6: reserve (refuse with nothing sent when the cap cannot cover it), send the body, pay a
/// 402 through Lane 1's flow and retry once, settle what was paid and release the rest. Every payment is checked against the
/// reservation before it is signed.
pub(crate) async fn market_turn<T: ApiTransport, S: Signer, C: Chain>(
    spec: &TurnSpec,
    transport: &T,
    signer: &S,
    plans: Option<&PayPlans<'_, C>>,
    budget: &RunBudget,
    body: Value,
) -> Result<TurnDone, String> {
    let left = budget.remaining().get(spec.asset).copied().unwrap_or(0);
    let wanted = spec.per_call_max.min(left);
    if wanted == 0 {
        return Err(if budget.cap(spec.asset) == 0 { "run_budget_unset" } else { "run_budget_exhausted" }.into());
    }
    let hold = Hold::reserve(budget, spec.asset, wanted)?;
    match paid_turn(spec, transport, signer, plans, budget, body, &hold).await {
        Ok(done) => {
            hold.finish_ok(done.paid);
            Ok(done)
        }
        Err(error) => {
            hold.finish_err(&error);
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn paid_turn<T: ApiTransport, S: Signer, C: Chain>(
    spec: &TurnSpec,
    transport: &T,
    signer: &S,
    plans: Option<&PayPlans<'_, C>>,
    budget: &RunBudget,
    body: Value,
    hold: &Hold<'_>,
) -> Result<TurnDone, String> {
    let asset_id = market::AssetId::parse(&spec.asset.to_ascii_lowercase()).ok_or_else(|| "market_request_invalid".to_owned())?;
    // Every other asset's budget is 0, so nothing but the reserved asset can be paid (no conversion between assets).
    let chosen = (asset_id != market::AssetId::Usdc).then(|| asset_id.as_str());
    // The call's own maximum is the listing's; what the run may actually pay is the reservation (hold), which every payment is
    // checked against before it is signed (so a 402 above what is left ends as run_budget_exhausted).
    let limit = spec.per_call_max;
    let mut prefs = market::prefs_from_ui(limit.min(market::hard_cap_of("USDC").unwrap_or(0)).max(1), None, chosen, None)?;
    for other in market::AssetId::ALL {
        prefs.set_budget(other, if other == asset_id { limit } else { 0 });
    }
    let request = ApiRequest {
        method: "POST".into(),
        path: MARKET_CALL_PATH.into(),
        query: None,
        json_body: Some(body),
        max_atomic: limit,
        prefs: Some(prefs),
        pay_again: false,
    };
    let out = market::request_run(&spec.nets, transport, signer, plans, &spec.listing, &request, Some(hold)).await?;
    let paid: u128 = out.paid_atomic.parse().unwrap_or(0);
    if paid > 0 {
        market::record_run_usage(&spec.listing, MARKET_CALL_PATH, &out.paid_asset, &out.paid_atomic, &budget.run_id());
    }
    Ok(TurnDone { status: out.status, content_type: out.content_type, body: out.body, truncated: out.truncated, paid })
}

/// The real turn runner: the Desktop wallet signs (and prompts unless the device's own auto-approve limits cover it).
pub(crate) struct LiveTurns {
    pub spec: TurnSpec,
    pub budget: Arc<RunBudget>,
    pub app: tauri::AppHandle,
    pub client: reqwest::Client,
}

impl MarketTurns for LiveTurns {
    fn run<'a>(&'a self, body: Value, sink: Option<mpsc::Sender<Part>>) -> Pin<Box<dyn Future<Output = Result<TurnReply, String>> + Send + 'a>> {
        Box::pin(async move {
            let transport = SellerTransport::new(self.client.clone(), sink);
            let signer = market::WalletSigner { app: &self.app };
            let done = match super::market_channel::Store::default_dir() {
                Some(store) => {
                    let plans = PayPlans { chain: &super::market_channel::RpcChain, store: &store, cache: super::market_channel::info_cache() };
                    market_turn(&self.spec, &transport, &signer, Some(&plans), &self.budget, body).await?
                }
                None => market_turn::<_, _, super::market_channel::NoChain>(&self.spec, &transport, &signer, None, &self.budget, body).await?,
            };
            Ok(reply_of(done, transport.streamed()))
        })
    }
}

/// A finished turn as the proxy hands it to the engine.
pub(crate) fn reply_of(done: TurnDone, streamed: bool) -> TurnReply {
    TurnReply { status: done.status, content_type: done.content_type, body: done.body, streamed, paid: done.paid }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const KEY: &str = "sk-ant-fixture-PROXY-KEY-0123456789";

    /// A loopback "provider" that records each request head and answers with a small SSE body.
    async fn fake_upstream() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { break };
                let record = Arc::clone(&record);
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 65536];
                    let mut total = 0;
                    loop {
                        let count = stream.read(&mut buffer[total..]).await.unwrap_or(0);
                        if count == 0 { break; }
                        total += count;
                        let text = String::from_utf8_lossy(&buffer[..total]).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let length = text[..end].lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                            if total >= end + 4 + length { record.lock().unwrap().push(text); break; }
                        }
                    }
                    let body = "data: {\"ok\":true}\n\n";
                    let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    async fn post(addr: SocketAddr, path: &str, auth: Option<(&str, &str)>, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let auth = auth.map(|(name, value)| format!("{name}: {value}\r\n")).unwrap_or_default();
        let request = format!("POST {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n{auth}content-length: {}\r\n\r\n{body}", body.len());
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        let status = reply.split(' ').nth(1).unwrap().parse().unwrap();
        (status, reply)
    }

    fn upstream(kind: Kind, base: &str) -> Upstream {
        Upstream { kind, base: base.into(), model: "fixture-model".into(), key: KEY.into() }
    }

    #[tokio::test]
    async fn swaps_the_run_token_for_the_key_and_forwards_only_to_the_connection() {
        let (base, seen) = fake_upstream().await;
        let proxy = start(upstream(Kind::Anthropic, &base)).unwrap();
        assert_eq!(proxy.token().len(), 64);
        assert!(!proxy.token().contains(KEY));
        let (status, reply) = post(proxy.addr(), "/v1/messages", Some(("x-api-key", proxy.token())), "{\"model\":\"m\"}").await;
        assert_eq!(status, 200, "{reply}");
        assert!(reply.contains("data: {\"ok\":true}"));
        let request = seen.lock().unwrap()[0].clone();
        assert!(request.contains(&format!("x-api-key: {KEY}")), "upstream gets the real key");
        assert!(!request.contains(proxy.token()), "the token never leaves the proxy");
        assert!(request.starts_with("POST /v1/messages "));
        assert_eq!(post(proxy.addr(), "/v1/messages?beta=true", Some(("x-api-key", proxy.token())), "{}").await.0, 200);
        assert!(seen.lock().unwrap()[1].starts_with("POST /v1/messages?beta=true "));
        for path in ["/v1/messages?beta=true&x=1", "/v1/messages/count_tokens?beta=true", "/v1/complete"] {
            assert_eq!(post(proxy.addr(), path, Some(("x-api-key", proxy.token())), "{}").await.0, 403, "{path}");
        }
    }

    #[tokio::test]
    async fn browsers_and_rebound_hosts_are_refused_even_with_the_right_token() {
        let (base, seen) = fake_upstream().await;
        let proxy = start(upstream(Kind::Anthropic, &base)).unwrap();
        let addr = proxy.addr();
        let body = "{\"model\":\"m\"}";
        let send = |extra: &'static str, host: String| {
            let token = proxy.token().to_owned();
            async move {
                let mut stream = TcpStream::connect(addr).await.unwrap();
                let request = format!("POST /v1/messages HTTP/1.1\r\nhost: {host}\r\nx-api-key: {token}\r\n{extra}content-length: {}\r\n\r\n{body}", body.len());
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut reply = String::new();
                stream.read_to_string(&mut reply).await.unwrap();
                reply.split(' ').nth(1).unwrap().parse::<u16>().unwrap()
            }
        };
        assert_eq!(send("", addr.to_string()).await, 200);
        assert_eq!(send("", format!("localhost:{}", addr.port())).await, 200);
        assert_eq!(send("origin: https://evil.example\r\n", addr.to_string()).await, 403);
        assert_eq!(send("sec-fetch-site: cross-site\r\n", addr.to_string()).await, 403);
        assert_eq!(send("", format!("rebind.evil.example:{}", addr.port())).await, 403);
        assert_eq!(send("", "127.0.0.1".to_owned()).await, 403);
        assert_eq!(send("", format!("127.0.0.1:{}", addr.port() ^ 1)).await, 403);
        // CORS preflight is never answered with permission and never forwarded.
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(format!("OPTIONS /v1/messages HTTP/1.1\r\nhost: {addr}\r\norigin: https://evil.example\r\naccess-control-request-method: POST\r\ncontent-length: 0\r\n\r\n").as_bytes()).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 403") && !reply.to_ascii_lowercase().contains("access-control-allow"), "{reply}");
        assert_eq!(seen.lock().unwrap().len(), 2, "only the two legitimate calls reached the provider");
    }

    #[tokio::test]
    async fn wrong_missing_or_other_run_tokens_get_401_and_nothing_is_forwarded() {
        let (base, seen) = fake_upstream().await;
        let first = start(upstream(Kind::Openai, &format!("{base}/v1"))).unwrap();
        let second = start(upstream(Kind::Openai, &format!("{base}/v1"))).unwrap();
        assert_ne!(first.token(), second.token(), "each run gets its own token");
        for auth in [None, Some(("authorization", "Bearer nope")), Some(("authorization", &format!("Bearer {}", second.token())[..])),
            Some(("authorization", &format!("Bearer {KEY}")[..]))] {
            assert_eq!(post(first.addr(), "/v1/responses", auth, "{}").await.0, 401);
        }
        assert_eq!(post(first.addr(), "/v1/responses", Some(("authorization", &format!("Bearer {}", first.token()))), "{}").await.0, 200);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn only_the_run_api_endpoint_is_reachable() {
        let (base, seen) = fake_upstream().await;
        let proxy = start(upstream(Kind::OpenaiCompatible, &format!("{base}/api/v1"))).unwrap();
        let auth = format!("Bearer {}", proxy.token());
        for path in ["/api/v1/models", "/api/v1/chat/completions?x=1", "/v1/chat/completions", "/api/v1/files", "/api/v1/../v1/chat/completions"] {
            assert_eq!(post(proxy.addr(), path, Some(("authorization", &auth)), "{}").await.0, 403, "{path}");
        }
        assert_eq!(post(proxy.addr(), "/api/v1/chat/completions", Some(("authorization", &auth)), "{}").await.0, 200);
        assert_eq!(seen.lock().unwrap().len(), 1);
        let google = start(upstream(Kind::Google, &base)).unwrap();
        let good = format!("/v1beta/models/fixture-model:streamGenerateContent?alt=sse&key={}", google.token());
        assert_eq!(post(google.addr(), &good, None, "{}").await.0, 200);
        let other = format!("/v1beta/models/other-model:streamGenerateContent?alt=sse&key={}", google.token());
        assert_eq!(post(google.addr(), &other, None, "{}").await.0, 403, "another model is not this run's");
        let forwarded = seen.lock().unwrap()[1].clone();
        assert!(forwarded.contains(&format!("x-goog-api-key: {KEY}")) && !forwarded.contains(google.token()));
    }

    #[tokio::test]
    async fn the_proxy_dies_with_its_handle() {
        let (base, _) = fake_upstream().await;
        let proxy = start(upstream(Kind::Anthropic, &base)).unwrap();
        let addr = proxy.addr();
        assert_eq!(post(addr, "/v1/messages", Some(("x-api-key", proxy.token())), "{}").await.0, 200);
        drop(proxy);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(TcpStream::connect(addr).await.is_err(), "no listener after the run ends");
    }
}

/// The `Market` upstream, end to end over loopback: a real engine-side socket, the real proxy, the real seller transport and the
/// real payment flow (DESIGN section 9: positive, 10-13, 17). The wallet is a mock that signs a fixed string; no chain is touched.
#[cfg(test)]
mod market_tests {
    use super::*;
    use crate::byok::market::LOCAL_NETWORK;
    use crate::byok::market_channel::NoChain;
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use std::sync::atomic::AtomicU32;
    use std::sync::Mutex;
    use std::time::Instant;

    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const WALLET: &str = "0x00000000000000000000000000000000000a11ce";
    const FACTORY: &str = "0x00000000000000000000000000000000000f4c71";
    const USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";
    const ZERO: &str = "0x0000000000000000000000000000000000000000";
    const ZERO_HASH: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";
    const ID: &str = "11111111-2222-3333-4444-555555555555";
    const SIGNATURE: &str = "0xdeadbeefsignature";
    const MODEL: &str = "fixture-model";

    fn local_net() -> Network {
        Network {
            id: LOCAL_NETWORK.into(),
            chain_id: 31337,
            usdc: USDC.into(),
            domain_name: "USD Coin".into(),
            domain_version: "2".into(),
            factory: FACTORY.into(),
            factory_v2: ZERO.into(),
            init_hash_v2: ZERO_HASH.into(),
            channel: ZERO.into(),
        }
    }

    fn payee() -> String {
        local_net().payee_of(SELLER).unwrap()
    }

    fn listing(port: u16) -> Listing {
        serde_json::from_value(json!({
            "id": ID, "providerName": "Fixture AI", "baseUrl": format!("http://127.0.0.1:{port}/v1"), "network": LOCAL_NETWORK,
            "maxPriceAtomic": 100_000, "payeeAddress": payee(), "sellerAddress": SELLER
        }))
        .unwrap()
    }

    fn payment_required(amount: u128) -> String {
        let quote = json!({ "x402Version": 2, "accepts": [{
            "scheme": "exact", "network": LOCAL_NETWORK, "amount": amount.to_string(), "asset": USDC, "payTo": payee(),
            "maxTimeoutSeconds": 300, "extra": { "name": "USD Coin", "version": "2" } }] });
        B64.encode(quote.to_string())
    }

    // ---- a scripted seller on loopback

    enum Piece {
        Raw(Vec<u8>),
        Pause(u64),
    }

    type Script = Arc<dyn Fn(&str, &Value) -> Vec<Piece> + Send + Sync>;

    struct Seller {
        addr: SocketAddr,
        /// (request head, request body) of everything that reached it.
        log: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl Seller {
        fn hits(&self) -> usize {
            self.log.lock().unwrap().len()
        }
    }

    async fn seller(script: Script) -> Seller {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&log);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { break };
                let (record, script) = (Arc::clone(&record), Arc::clone(&script));
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 16384];
                    let (head, body) = loop {
                        let count = stream.read(&mut chunk).await.unwrap_or(0);
                        if count == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..count]);
                        let text = String::from_utf8_lossy(&buffer).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let head = text[..end].to_ascii_lowercase();
                            let length = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                            if buffer.len() >= end + 4 + length {
                                break (head, text[end + 4..].to_owned());
                            }
                        }
                    };
                    record.lock().unwrap().push((head.clone(), body.clone()));
                    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    for piece in script(&head, &parsed) {
                        match piece {
                            Piece::Raw(bytes) => {
                                if stream.write_all(&bytes).await.is_err() {
                                    return;
                                }
                            }
                            Piece::Pause(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                        }
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        Seller { addr, log }
    }

    fn json_reply(status: u16, body: &str, extra: &str) -> Vec<Piece> {
        let head = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n", body.len());
        vec![Piece::Raw(head.into_bytes()), Piece::Raw(body.as_bytes().to_vec())]
    }

    fn sse_frame(delta: &str, finish: &str) -> String {
        format!("data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"{MODEL}\",\"choices\":[{{\"index\":0,\"delta\":{delta},\"finish_reason\":{finish}}}]}}\n\n")
    }

    fn sse_reply(frames: &[String], pause_ms: u64) -> Vec<Piece> {
        let mut pieces = vec![Piece::Raw(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n".to_vec())];
        for (i, frame) in frames.iter().enumerate() {
            if i > 0 {
                pieces.push(Piece::Pause(pause_ms));
            }
            pieces.push(Piece::Raw(frame.as_bytes().to_vec()));
        }
        pieces.push(Piece::Raw(b"data: [DONE]\n\n".to_vec()));
        pieces
    }

    /// 402 for an unpaid request, then `paid` for one that carries a payment signature.
    fn priced(amount: u128, paid: impl Fn(&Value) -> Vec<Piece> + Send + Sync + 'static) -> Script {
        Arc::new(move |head, body| {
            if head.contains("payment-signature") {
                paid(body)
            } else {
                json_reply(402, "{}", &format!("payment-required: {}\r\n", payment_required(amount)))
            }
        })
    }

    // ---- the run

    struct Wallet {
        signed: AtomicU32,
    }

    impl Signer for Wallet {
        async fn from_address(&self) -> Result<String, String> {
            Ok(WALLET.to_owned())
        }
        async fn sign(&self, _detail: &str, _typed: &Value) -> Result<String, String> {
            self.signed.fetch_add(1, Ordering::SeqCst);
            Ok(SIGNATURE.to_owned())
        }
    }

    struct LocalTurns {
        spec: TurnSpec,
        budget: Arc<RunBudget>,
        wallet: Arc<Wallet>,
    }

    impl MarketTurns for LocalTurns {
        fn run<'a>(&'a self, body: Value, sink: Option<mpsc::Sender<Part>>) -> Pin<Box<dyn Future<Output = Result<TurnReply, String>> + Send + 'a>> {
            Box::pin(async move {
                let transport = SellerTransport::new(seller_client(true).unwrap(), sink);
                let done = market_turn::<_, _, NoChain>(&self.spec, &transport, &*self.wallet, None, &self.budget, body).await?;
                Ok(reply_of(done, transport.streamed()))
            })
        }
    }

    /// A turn runner that answers with a fixed seller reply (no seller, no wallet).
    struct FixedTurns {
        status: u16,
        paid: u128,
    }

    impl MarketTurns for FixedTurns {
        fn run<'a>(&'a self, _body: Value, _sink: Option<mpsc::Sender<Part>>) -> Pin<Box<dyn Future<Output = Result<TurnReply, String>> + Send + 'a>> {
            Box::pin(async move { Ok(TurnReply { status: self.status, content_type: "text/plain".into(), body: "seller says no".into(), streamed: false, paid: self.paid }) })
        }
    }

    #[tokio::test]
    async fn after_a_payment_a_seller_5xx_or_429_never_reaches_the_engine_as_a_retriable_status() {
        // (seller status, paid, status the engine sees)
        for (status, paid, seen) in [(500, 1_000, 400), (503, 1_000, 400), (429, 1_000, 400), (599, 1_000, 400), (500, 0, 500), (429, 0, 429), (404, 1_000, 404), (200, 1_000, 200)] {
            let turns = Arc::new(FixedTurns { status, paid });
            let proxy = start_market(MarketUpstream { model: MODEL.into(), stream: false, turns, exhausted: Arc::new(AtomicBool::new(false)) }).unwrap();
            let answer = chat(proxy.addr(), Some(proxy.token()), "POST", MARKET_PATH, &engine_body(false), "").await;
            assert_eq!(answer.status, seen, "seller {status}, paid {paid}");
            if seen == 400 {
                assert_eq!(answer.json()["error"]["code"], "market_seller_error");
                assert!(!answer.text.contains("seller says no"), "the seller's own words are not passed on");
            }
        }
    }

    struct Rig {
        proxy: ProxyHandle,
        budget: Arc<RunBudget>,
        wallet: Arc<Wallet>,
        seller: Seller,
        dir: std::path::PathBuf,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn rig(script: Script, caps: &[(&str, u128)], stream: bool) -> Rig {
        let seller = seller(script).await;
        let dir = std::env::temp_dir().join(format!("hub-market-proxy-{}", uuid::Uuid::new_v4()));
        let caps = caps.iter().map(|(a, v)| ((*a).to_owned(), *v)).collect();
        let budget = Arc::new(RunBudget::open(&dir, caps).unwrap());
        let wallet = Arc::new(Wallet { signed: AtomicU32::new(0) });
        let spec = TurnSpec { listing: listing(seller.addr.port()), asset: "USDC", per_call_max: 100_000, nets: vec![local_net()] };
        let turns = Arc::new(LocalTurns { spec, budget: Arc::clone(&budget), wallet: Arc::clone(&wallet) });
        let proxy = start_market(MarketUpstream { model: MODEL.into(), stream, turns, exhausted: Arc::new(AtomicBool::new(false)) }).unwrap();
        Rig { proxy, budget, wallet, seller, dir }
    }

    struct Answer {
        status: u16,
        text: String,
        /// When the first byte of the body that contains `watch` arrived, and when the connection ended.
        first_seen: Option<Duration>,
        ended: Duration,
    }

    impl Answer {
        fn json(&self) -> Value {
            serde_json::from_str(self.text.split_once("\r\n\r\n").map_or("", |(_, body)| body)).unwrap_or(Value::Null)
        }
        fn body(&self) -> &str {
            self.text.split_once("\r\n\r\n").map_or("", |(_, body)| body)
        }
    }

    async fn chat(addr: SocketAddr, auth: Option<&str>, method: &str, path: &str, body: &Value, watch: &str) -> Answer {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let auth = auth.map(|t| format!("authorization: Bearer {t}\r\n")).unwrap_or_default();
        let text = body.to_string();
        let request = format!("{method} {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n{auth}content-length: {}\r\n\r\n{text}", text.len());
        stream.write_all(request.as_bytes()).await.unwrap();
        let started = Instant::now();
        let (mut reply, mut first_seen) = (String::new(), None);
        let mut chunk = [0u8; 4096];
        loop {
            let count = stream.read(&mut chunk).await.unwrap_or(0);
            if count == 0 {
                break;
            }
            reply.push_str(&String::from_utf8_lossy(&chunk[..count]));
            if first_seen.is_none() && !watch.is_empty() && reply.contains(watch) {
                first_seen = Some(started.elapsed());
            }
        }
        let status = reply.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        Answer { status, text: reply, first_seen, ended: started.elapsed() }
    }

    fn engine_body(stream: bool) -> Value {
        let mut body = json!({
            "model": MODEL,
            "messages": [{ "role": "user", "content": "ENGINE-PROMPT read a.txt" }],
            "tools": [{ "type": "function", "function": { "name": "read", "parameters": { "type": "object" } } }],
        });
        if stream {
            body["stream"] = json!(true);
            body["stream_options"] = json!({ "include_usage": true });
        }
        body
    }

    async fn ask(rig: &Rig, stream: bool, watch: &str) -> Answer {
        chat(rig.proxy.addr(), Some(rig.proxy.token()), "POST", MARKET_PATH, &engine_body(stream), watch).await
    }

    fn completion_with_tool_call() -> String {
        json!({
            "id": "cmpl-1", "object": "chat.completion", "created": 7, "model": MODEL,
            "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": { "role": "assistant", "content": null,
                "tool_calls": [{ "id": "call_1", "type": "function", "function": { "name": "read", "arguments": "{\"path\":\"a.txt\"}" } }] } }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 5, "total_tokens": 16 }
        })
        .to_string()
    }

    #[tokio::test]
    async fn a_streaming_seller_is_passed_through_as_it_arrives_and_the_402_is_paid_once() {
        let frames = vec![sse_frame("{\"role\":\"assistant\",\"content\":\"chunk-one\"}", "null"), sse_frame("{\"content\":\" chunk-two\"}", "null"), sse_frame("{}", "\"stop\"")];
        let rig = rig(priced(10_000, move |_| sse_reply(&frames, 400)), &[("USDC", 5_000_000)], true).await;
        let answer = ask(&rig, true, "chunk-one").await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        assert!(answer.text.contains("text/event-stream"));
        let body = answer.body();
        let (one, two, done) = (body.find("chunk-one").unwrap(), body.find("chunk-two").unwrap(), body.find("data: [DONE]").unwrap());
        assert!(one < two && two < done, "the seller's own frames arrive in order: {body}");
        assert!(answer.first_seen.unwrap() + Duration::from_millis(250) < answer.ended, "the first frame reached the engine before the seller finished");
        // One unpaid request, one paid retry; the body is the engine's, unchanged in meaning; no key or token went upstream.
        let log = rig.seller.log.lock().unwrap().clone();
        assert_eq!(log.len(), 2);
        assert!(!log[0].0.contains("payment-signature") && log[1].0.contains("payment-signature"));
        for (head, sent) in &log {
            assert_eq!(serde_json::from_str::<Value>(sent).unwrap(), engine_body(true), "the body is forwarded as the engine sent it");
            assert!(!head.contains(rig.proxy.token()) && !head.contains("authorization"), "no run token and no key reaches the seller: {head}");
        }
        assert_eq!(rig.wallet.signed.load(Ordering::SeqCst), 1);
        let summary = rig.budget.summary();
        assert_eq!(summary["USDC"]["settled"], "10000");
        assert_eq!(rig.budget.remaining()["USDC"], 4_990_000);
        // Test 17: the signature went to the seller only. The engine's answer, the ledger and the proxy's token hold none of it.
        let ledger = std::fs::read_to_string(rig.budget.ledger_path()).unwrap();
        for text in [answer.text.as_str(), ledger.as_str(), rig.proxy.token()] {
            assert!(!text.contains(SIGNATURE) && !text.contains(WALLET) && !text.contains("0x"), "{text}");
        }
        assert!(log[1].0.contains("payment-signature"), "the signature is in the paid request to the seller");
    }

    #[tokio::test]
    async fn a_listing_without_stream_gets_a_plain_request_and_the_answer_is_one_sse_chunk_with_tool_calls_intact() {
        let body = completion_with_tool_call();
        let rig = rig(priced(10_000, move |_| json_reply(200, &body, "")), &[("USDC", 5_000_000)], false).await;
        let answer = ask(&rig, true, "").await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        assert!(answer.text.contains("text/event-stream"));
        let frames: Vec<&str> = answer.body().split("\n\n").filter(|f| !f.is_empty()).collect();
        assert_eq!(frames.len(), 2, "one chunk and [DONE]: {frames:?}");
        assert_eq!(frames[1], "data: [DONE]");
        let chunk: Value = serde_json::from_str(frames[0].strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(chunk["object"], "chat.completion.chunk");
        assert_eq!(chunk["choices"][0]["finish_reason"], "tool_calls");
        let call = &chunk["choices"][0]["delta"]["tool_calls"][0];
        assert_eq!((call["index"].clone(), call["id"].clone(), call["function"]["name"].clone()), (json!(0), json!("call_1"), json!("read")));
        assert_eq!(call["function"]["arguments"], "{\"path\":\"a.txt\"}", "the tool call is not rewritten");
        assert_eq!(chunk["usage"]["total_tokens"], 16);
        // The seller was asked for a plain answer: the one change to the body.
        let sent: Value = serde_json::from_str(&rig.seller.log.lock().unwrap()[1].1).unwrap();
        assert_eq!(sent["stream"], false);
        assert!(sent.get("stream_options").is_none());
        assert_eq!(sent["messages"], engine_body(true)["messages"]);
        assert_eq!(sent["tools"], engine_body(true)["tools"], "tool definitions are not rewritten");
        assert_eq!(rig.budget.summary()["USDC"]["settled"], "10000");
    }

    #[tokio::test]
    async fn a_non_streaming_request_gets_the_sellers_json_back_unchanged() {
        let body = completion_with_tool_call();
        let sent = body.clone();
        let rig = rig(Arc::new(move |_, _| json_reply(200, &sent, "")), &[("USDC", 5_000_000)], true).await;
        let answer = ask(&rig, false, "").await;
        assert_eq!(answer.status, 200);
        assert!(answer.text.contains("application/json"));
        assert_eq!(answer.body(), body, "a free answer is returned as it came");
        assert_eq!(rig.wallet.signed.load(Ordering::SeqCst), 0);
        assert_eq!(rig.budget.remaining()["USDC"], 5_000_000, "a free turn costs nothing");
        assert_eq!(rig.budget.summary()["USDC"]["settled"], "0");
    }

    #[tokio::test]
    async fn an_exhausted_cap_answers_403_in_the_openai_shape_and_sends_nothing_upstream() {
        let rig = rig(priced(10_000, |_| json_reply(200, "{}", "")), &[("USDC", 5_000)], true).await;
        let id = rig.budget.reserve("USDC", 5_000).unwrap();
        rig.budget.signed(id, 5_000).unwrap();
        rig.budget.settle(id, 5_000);
        let answer = ask(&rig, true, "").await;
        assert_eq!(answer.status, 403, "403, not 402: the engine must not take it for a seller");
        let error = &answer.json()["error"];
        assert_eq!(error["code"], "run_budget_exhausted");
        assert!(error["message"].is_string() && error["type"].is_string());
        assert_eq!(rig.seller.hits(), 0, "nothing was sent upstream");
        assert_eq!(rig.wallet.signed.load(Ordering::SeqCst), 0);
        assert!(rig.proxy.exhausted_flag().unwrap().load(Ordering::SeqCst), "the run learns that its cap ran out");
        // The message holds no word the engine's retry logic would read as temporary.
        let message = error["message"].as_str().unwrap().to_ascii_lowercase();
        assert!(["overloaded", "rate limit", "timeout", "unavailable", "try again"].iter().all(|w| !message.contains(w)), "{message}");
    }

    #[tokio::test]
    async fn a_402_above_what_is_left_is_refused_before_signing_and_the_reservation_goes_back() {
        let rig = rig(priced(10_000, |_| json_reply(200, "{}", "")), &[("USDC", 5_000)], true).await;
        let answer = ask(&rig, true, "").await;
        assert_eq!(answer.status, 403);
        assert_eq!(answer.json()["error"]["code"], "run_budget_exhausted");
        assert_eq!(rig.seller.hits(), 1, "only the unpaid request was sent");
        assert_eq!(rig.wallet.signed.load(Ordering::SeqCst), 0);
        assert_eq!(rig.budget.remaining()["USDC"], 5_000);
        assert!(rig.proxy.exhausted_flag().unwrap().load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn only_post_chat_completions_with_the_run_token_and_the_runs_model_gets_through() {
        let rig = rig(Arc::new(|_, _| json_reply(200, "{}", "")), &[("USDC", 5_000_000)], true).await;
        let addr = rig.proxy.addr();
        let body = engine_body(false);
        assert_eq!(chat(addr, None, "POST", MARKET_PATH, &body, "").await.status, 401);
        assert_eq!(chat(addr, Some("nope"), "POST", MARKET_PATH, &body, "").await.status, 401);
        assert_eq!(chat(addr, Some(rig.proxy.token()), "GET", MARKET_PATH, &body, "").await.status, 403);
        for path in ["/v1/models", "/v1/responses", "/v1/chat/completions?x=1", "/chat/completions", "/v1/chat/completions/x"] {
            assert_eq!(chat(addr, Some(rig.proxy.token()), "POST", path, &body, "").await.status, 403, "{path}");
        }
        let mut other = body.clone();
        other["model"] = json!("some-other-model");
        let refused = chat(addr, Some(rig.proxy.token()), "POST", MARKET_PATH, &other, "").await;
        assert_eq!((refused.status, refused.json()["error"]["code"].clone()), (403, json!("market_model_not_allowed")));
        assert_eq!(rig.seller.hits(), 0);
        assert_eq!(chat(addr, Some(rig.proxy.token()), "POST", MARKET_PATH, &body, "").await.status, 200);
        assert_eq!(rig.seller.hits(), 1);
    }

    #[tokio::test]
    async fn a_redirect_from_the_seller_is_never_followed_and_nothing_is_paid() {
        let elsewhere = seller(Arc::new(|_, _| json_reply(200, "{}", ""))).await;
        let target = format!("http://127.0.0.1:{}/v1/chat/completions", elsewhere.addr.port());
        let rig = rig(Arc::new(move |_, _| json_reply(302, "", &format!("location: {target}\r\n"))), &[("USDC", 5_000_000)], true).await;
        let answer = ask(&rig, true, "").await;
        assert_eq!(answer.status, 403);
        assert_eq!(answer.json()["error"]["code"], "market_unavailable");
        assert_eq!(elsewhere.hits(), 0, "the redirect target was never contacted");
        assert_eq!(rig.wallet.signed.load(Ordering::SeqCst), 0);
        assert_eq!(rig.budget.remaining()["USDC"], 5_000_000);
    }

    #[tokio::test]
    async fn an_answer_that_is_not_a_chat_completion_is_reported_but_the_payment_stays_settled() {
        let rig = rig(priced(10_000, |_| json_reply(200, "{\"hello\":1}", "")), &[("USDC", 5_000_000)], false).await;
        let answer = ask(&rig, true, "").await;
        assert_eq!((answer.status, answer.json()["error"]["code"].clone()), (403, json!("market_bad_reply")));
        assert_eq!(rig.budget.summary()["USDC"]["settled"], "10000", "a paid turn is settled as paid, never retried");
        assert_eq!(rig.seller.hits(), 2);
    }

    #[test]
    fn the_sse_form_of_a_completion_has_one_chunk_per_answer_and_indexes_every_tool_call() {
        let completion = json!({ "id": "x", "created": 3, "model": "m", "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": { "role": "assistant",
            "content": "hi", "tool_calls": [{ "id": "a", "type": "function", "function": { "name": "f", "arguments": "{}" } }, { "id": "b", "type": "function", "function": { "name": "g", "arguments": "{}" } }] } }] });
        let sse = sse_from_completion(&completion.to_string()).unwrap();
        assert!(sse.ends_with("data: [DONE]\n\n") && sse.matches("data: {").count() == 1);
        let chunk: Value = serde_json::from_str(sse.lines().next().unwrap().strip_prefix("data: ").unwrap()).unwrap();
        let calls = chunk["choices"][0]["delta"]["tool_calls"].as_array().unwrap();
        assert_eq!((calls[0]["index"].clone(), calls[1]["index"].clone(), calls[1]["id"].clone()), (json!(0), json!(1), json!("b")));
        assert_eq!(chunk["choices"][0]["delta"]["content"], "hi");
        assert!(sse_from_completion("not json").is_none() && sse_from_completion("{\"hello\":1}").is_none());
    }
}
