//! Codex as a work engine: a client for `codex app-server` (docs/t3code-merge/CODEX-APP-SERVER.md,
//! decided 2026-11-20).
//!
//! `codex app-server` speaks newline-delimited JSON-RPC 2.0 on stdin/stdout. This module owns only
//! the protocol: the transport (`connect`), the turn driver (`drive`) and the version gate
//! (`locate`). `pi_work_codex.rs` turns it into a Hub work run.
//!
//! The wire shapes are written from the schema the installed Codex emits
//! (`codex app-server generate-json-schema`, checked against codex-cli 0.155.1); nothing here is
//! copied from another client.
//!
//! Rules this module enforces, whatever the server sends:
//! - the thread starts with `approvalPolicy: "on-request"` and `sandbox: "workspace-write"`, and a
//!   reply that says anything looser (never, danger-full-access, an external sandbox, a reviewer
//!   other than the user) ends the run;
//! - only `item/commandExecution/requestApproval` and `item/fileChange/requestApproval` are
//!   answered with `accept`, only after the approver says yes, only for this thread and turn, and
//!   never with `acceptForSession` or an amendment;
//! - an approval with no answer in time, a cancel, a process exit, a malformed line or any other
//!   way out of the driver answers `decline`;
//! - Hub never reads, copies or sends `~/.codex` files; Codex keeps its own login.

use serde_json::{json, Value};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
};

/// The oldest Codex this was checked against.
pub(crate) const MIN_VERSION: (u64, u64, u64) = (0, 155, 1);
/// One protocol line; a longer one is malformed (fail closed), never buffered without bound.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_SUMMARY_CHARS: usize = 400;
const MAX_DETAIL_CHARS: usize = 8 * 1024;

// ---------------------------------------------------------------------------
// Version gate

/// Why Codex cannot be chosen. `code` is a stable id for the window; `detail` is plain Japanese.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unavailable {
    pub code: &'static str,
    pub detail: String,
}

fn unavailable(code: &'static str, detail: &str) -> Unavailable {
    Unavailable { code, detail: detail.to_owned() }
}

/// `((major, minor, patch), is_prerelease)` of the first version-looking word.
fn parse_version(text: &str) -> Option<((u64, u64, u64), bool)> {
    for word in text.split_whitespace() {
        let word = word.trim_start_matches('v');
        let word = word.split('+').next().unwrap_or(word);
        let (core, pre) = match word.split_once('-') {
            Some((core, _)) => (core, true),
            None => (word, false),
        };
        let mut parts = core.split('.');
        let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(a), Ok(b), Ok(c)) = (a.parse(), b.parse(), c.parse()) {
            return Some(((a, b, c), pre));
        }
    }
    None
}

/// `codex --version` output -> the version, or why it is refused. A pre-release of the minimum is
/// older than the minimum.
pub(crate) fn check_version(output: &str) -> Result<String, Unavailable> {
    let Some((version, pre)) = parse_version(output) else {
        return Err(unavailable("codex_version_unreadable", "Codex の版を読み取れません。"));
    };
    let (a, b, c) = version;
    if version > MIN_VERSION || (version == MIN_VERSION && !pre) {
        Ok(format!("{a}.{b}.{c}"))
    } else {
        Err(Unavailable {
            code: "codex_version_too_old",
            detail: format!("Codex {a}.{b}.{c} は古いため使えません。{}.{}.{} 以上に更新してください。", MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2),
        })
    }
}

/// A Codex install that passed the gate.
#[derive(Clone, Debug)]
pub(crate) struct Located {
    pub program: PathBuf,
    pub prefix: Vec<String>,
    pub version: String,
}

/// `run(program, args)` -> `(exited with success, stdout)`, or `None` when it could not run.
pub(crate) fn locate_with(
    command: Option<(PathBuf, Vec<String>)>,
    run: &dyn Fn(&Path, &[String]) -> Option<(bool, String)>,
) -> Result<Located, Unavailable> {
    let (program, prefix) = command.ok_or_else(|| unavailable("codex_not_installed", "Codex が見つかりません。"))?;
    let mut version_args = prefix.clone();
    version_args.push("--version".into());
    let not_runnable = || unavailable("codex_not_runnable", "Codex を起動できません。");
    let (ok, output) = run(&program, &version_args).ok_or_else(not_runnable)?;
    if !ok {
        return Err(not_runnable());
    }
    let version = check_version(&output)?;
    let mut help_args = prefix.clone();
    help_args.extend(["app-server".into(), "--help".into()]);
    if !matches!(run(&program, &help_args), Some((true, _))) {
        return Err(unavailable("codex_app_server_missing", "この Codex には app-server がありません。"));
    }
    Ok(Located { program, prefix, version })
}

pub(crate) fn locate() -> Result<Located, Unavailable> {
    locate_with(crate::local_cli::codex_command(), &run_blocking)
}

/// Blocking probe with a deadline; the child never gets a console window.
fn run_blocking(program: &Path, args: &[String]) -> Option<(bool, String)> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = crate::local_cli::quiet_std_command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = (&mut stdout).take(64 * 1024).read_to_string(&mut text);
        text
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait().ok()? {
            Some(status) => return Some((status.success(), reader.join().ok()?)),
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(40)),
        }
    }
}

#[cfg(windows)]
fn sandbox_args() -> Result<Vec<String>, Unavailable> {
    // Same decision as the development route (`dev_cli::codex_windows_sandbox`): only the
    // operator's own choice, never a silent downgrade.
    let mode = crate::dev_cli::codex_windows_sandbox()
        .map_err(|why| Unavailable { code: "codex_windows_sandbox_unconfigured", detail: format!("Codex の Windows サンドボックスが設定されていません（{why}）。") })?;
    Ok(vec!["-c".into(), format!("windows.sandbox=\"{mode}\"")])
}

#[cfg(not(windows))]
fn sandbox_args() -> Result<Vec<String>, Unavailable> {
    Ok(Vec::new())
}

/// Everything the window needs before offering Codex: the gate plus the sandbox decision.
pub(crate) fn availability() -> Result<Located, Unavailable> {
    let located = locate()?;
    sandbox_args()?;
    Ok(located)
}

/// `program` and its arguments for the app-server process.
#[cfg(test)]
pub(crate) fn command_line(located: &Located) -> Result<(PathBuf, Vec<String>), Unavailable> {
    command_line_with(located, &[])
}

/// As `command_line`, plus extra `-c` config arguments (never secrets: they show in the process list).
pub(crate) fn command_line_with(located: &Located, extra: &[String]) -> Result<(PathBuf, Vec<String>), Unavailable> {
    let mut args = located.prefix.clone();
    args.push("app-server".into());
    args.extend(sandbox_args()?);
    args.extend(extra.iter().cloned());
    Ok((located.program.clone(), args))
}

// ---------------------------------------------------------------------------
// Transport

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodexError {
    pub code: &'static str,
    pub detail: String,
}

impl CodexError {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self { code, detail: detail.into() }
    }
}

impl std::fmt::Display for CodexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.detail.is_empty() { write!(f, "{}", self.code) } else { write!(f, "{}: {}", self.code, self.detail) }
    }
}

/// What the server sent that is not the answer to one of our requests.
#[derive(Debug)]
pub(crate) enum Incoming {
    Notification { method: String, params: Value },
    Request { id: Value, method: String, params: Value },
    /// A line that is not a valid message; nothing is read after it.
    Malformed(&'static str),
    /// The server's stdout ended.
    Closed,
}

type Writer = Pin<Box<dyn AsyncWrite + Send>>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, CodexError>>>>>;

#[derive(Clone)]
pub(crate) struct Client {
    writer: Arc<tokio::sync::Mutex<Writer>>,
    next: Arc<AtomicU64>,
    pending: Pending,
}

enum Line {
    Data,
    Eof,
    TooLong,
}

async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, line: &mut Vec<u8>) -> std::io::Result<Line> {
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(if line.is_empty() { Line::Eof } else { Line::Data });
        }
        match chunk.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                line.extend_from_slice(&chunk[..index]);
                reader.consume(index + 1);
                return Ok(if line.len() > MAX_LINE_BYTES { Line::TooLong } else { Line::Data });
            }
            None => {
                let length = chunk.len();
                line.extend_from_slice(chunk);
                reader.consume(length);
                if line.len() > MAX_LINE_BYTES {
                    return Ok(Line::TooLong);
                }
            }
        }
    }
}

enum Message {
    Response { id: u64, result: Result<Value, CodexError> },
    Incoming(Incoming),
}

fn classify(text: &str) -> Result<Message, &'static str> {
    let value: Value = serde_json::from_str(text).map_err(|_| "not_json")?;
    let object = value.as_object().ok_or("not_object")?;
    if let Some(method) = object.get("method") {
        let method = method.as_str().ok_or("bad_method")?.to_owned();
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        return match object.get("id") {
            None => Ok(Message::Incoming(Incoming::Notification { method, params })),
            Some(id) if id.is_u64() || id.is_i64() || id.is_string() => {
                Ok(Message::Incoming(Incoming::Request { id: id.clone(), method, params }))
            }
            Some(_) => Err("bad_id"),
        };
    }
    let id = object.get("id").and_then(Value::as_u64).ok_or("unknown_shape")?;
    if let Some(error) = object.get("error") {
        let detail = error.get("message").and_then(Value::as_str).unwrap_or("").chars().take(MAX_SUMMARY_CHARS).collect::<String>();
        return Ok(Message::Response { id, result: Err(CodexError::new("codex_request_failed", detail)) });
    }
    match object.get("result") {
        Some(result) => Ok(Message::Response { id, result: Ok(result.clone()) }),
        None => Err("bad_response"),
    }
}

fn fail_pending(pending: &Pending, code: &'static str) {
    let waiting: Vec<_> = pending.lock().unwrap().drain().collect();
    for (_, sender) in waiting {
        let _ = sender.send(Err(CodexError::new(code, "")));
    }
}

/// Connects a reader task to the server's stdout. Responses reach their `request` call; every
/// other message goes to the returned channel. The task ends after `Malformed` or `Closed`.
pub(crate) fn connect<R, W>(reader: R, writer: W) -> (Client, mpsc::UnboundedReceiver<Incoming>)
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + 'static,
{
    let pending: Pending = Arc::default();
    let (sender, receiver) = mpsc::unbounded_channel();
    let routed = pending.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            line.clear();
            let malformed = |why: &'static str| {
                fail_pending(&routed, "codex_malformed_message");
                let _ = sender.send(Incoming::Malformed(why));
            };
            match read_line(&mut reader, &mut line).await {
                Ok(Line::Data) => {}
                Ok(Line::TooLong) => return malformed("line_too_long"),
                Ok(Line::Eof) | Err(_) => {
                    fail_pending(&routed, "codex_process_exited");
                    let _ = sender.send(Incoming::Closed);
                    return;
                }
            }
            let Ok(text) = std::str::from_utf8(&line) else { return malformed("not_utf8") };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            match classify(text) {
                Ok(Message::Response { id, result }) => {
                    let waiting = routed.lock().unwrap().remove(&id);
                    match waiting {
                        Some(waiting) => {
                            let _ = waiting.send(result);
                        }
                        None => return malformed("unknown_response"),
                    }
                }
                Ok(Message::Incoming(message)) => {
                    if sender.send(message).is_err() {
                        return;
                    }
                }
                Err(why) => return malformed(why),
            }
        }
    });
    (
        Client { writer: Arc::new(tokio::sync::Mutex::new(Box::pin(writer))), next: Arc::new(AtomicU64::new(1)), pending },
        receiver,
    )
}

impl Client {
    async fn send(&self, value: &Value) -> Result<(), CodexError> {
        let mut bytes = serde_json::to_vec(value).map_err(|_| CodexError::new("codex_write_failed", "encode"))?;
        bytes.push(b'\n');
        let mut writer = self.writer.lock().await;
        writer.write_all(&bytes).await.map_err(|_| CodexError::new("codex_write_failed", ""))?;
        writer.flush().await.map_err(|_| CodexError::new("codex_write_failed", ""))
    }

    pub(crate) async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, CodexError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, sender);
        if let Err(error) = self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CodexError::new("codex_process_exited", "")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(CodexError::new("codex_request_timeout", method))
            }
        }
    }

    pub(crate) async fn notify(&self, method: &str) -> Result<(), CodexError> {
        self.send(&json!({"jsonrpc": "2.0", "method": method})).await
    }

    async fn respond(&self, id: &Value, result: Value) -> Result<(), CodexError> {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result})).await
    }

    async fn respond_error(&self, id: &Value, code: i64, message: &str) -> Result<(), CodexError> {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).await
    }
}

// ---------------------------------------------------------------------------
// Driver

/// What the window can be asked to approve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalKind {
    Command,
    FileChange,
}

impl ApprovalKind {
    pub(crate) fn tool(self) -> &'static str {
        match self {
            ApprovalKind::Command => "codex_command",
            ApprovalKind::FileChange => "codex_file_change",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ApprovalAsk {
    pub kind: ApprovalKind,
    /// One plain line.
    pub summary: String,
    /// Display data only (command, folder, paths, reason, diff text).
    pub detail: Value,
}

/// `true` only for an explicit yes; dropping the future is a no.
pub(crate) type Approver = Arc<dyn Fn(ApprovalAsk) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// What happened, in terms the run record understands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    AgentDelta(String),
    AgentMessage(String),
    Reasoning,
    CommandStarted { id: String, command: String },
    CommandDone { id: String, ok: bool, exit_code: Option<i64> },
    FileChangeStarted { id: String, paths: Vec<String> },
    FileChangeDone { id: String, ok: bool },
    Usage { input: u64, output: u64, cached: u64 },
    /// Any other item or notification worth counting as progress.
    Activity,
    /// A message for the run's diagnostic tail.
    Error(String),
}

pub(crate) type Observer = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    Completed,
    Interrupted,
    Failed(String),
    /// The caller cancelled; declines were sent and `turn/interrupt` was attempted.
    Cancelled,
}

#[derive(Clone, Debug)]
pub(crate) struct DriveConfig {
    pub cwd: String,
    pub prompt: String,
    /// No answer by then is a decline.
    pub approval_timeout: Duration,
    pub request_timeout: Duration,
    pub interrupt_grace: Duration,
    /// The one MCP server (Hub's own, `hub_mcp`) whose per-tool confirmation prompts are
    /// accepted: the real, per-call approval is Hub's `PendingActionsGate`. Any other server's
    /// prompt is declined.
    pub trusted_mcp_server: Option<String>,
}

impl DriveConfig {
    pub(crate) fn new(cwd: String, prompt: String) -> Self {
        Self {
            cwd,
            prompt,
            approval_timeout: Duration::from_secs(10 * 60),
            request_timeout: Duration::from_secs(60),
            interrupt_grace: Duration::from_secs(5),
            trusted_mcp_server: None,
        }
    }
}

/// Answer to `mcpServer/elicitation/request`: accept only a plain confirmation (no form fields)
/// from the trusted server on our own thread; everything else is declined.
fn elicitation_answer(params: &Value, thread: &str, trusted: Option<&str>) -> Value {
    let plain = params["mode"].as_str() == Some("form")
        && params["requestedSchema"]["properties"].as_object().is_none_or(|fields| fields.is_empty());
    let ours = trusted.is_some_and(|name| params["serverName"].as_str() == Some(name))
        && params["threadId"].as_str() == Some(thread);
    if plain && ours { json!({"action": "accept", "content": null}) } else { json!({"action": "decline"}) }
}

async fn flagged(receiver: &mut watch::Receiver<bool>) {
    loop {
        if *receiver.borrow() {
            return;
        }
        if receiver.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn clip(text: &str, limit: usize) -> String {
    let mut clipped: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        clipped.push('…');
    }
    clipped
}

struct Turn {
    thread: String,
    turn: String,
    /// `fileChange` item id -> "path\ndiff" blocks, shown with its approval.
    file_changes: HashMap<String, (Vec<String>, String)>,
}

fn applies(params: &Value, turn: &Turn) -> bool {
    params["threadId"].as_str() == Some(turn.thread.as_str()) && params["turnId"].as_str() == Some(turn.turn.as_str())
}

fn approval_ask(method: &str, params: &Value, turn: &Turn) -> Option<ApprovalAsk> {
    match method {
        "item/commandExecution/requestApproval" => {
            let command = params["command"].as_str().unwrap_or("");
            let reason = params["reason"].as_str().unwrap_or("");
            let kind = params["kind"].as_str().unwrap_or("command");
            let summary = if command.is_empty() {
                if kind == "command" { "コマンドの実行（内容不明）".to_owned() } else { format!("追加の許可（{}）", clip(kind, 40)) }
            } else {
                format!("コマンドを実行: {}", clip(command, MAX_SUMMARY_CHARS))
            };
            Some(ApprovalAsk {
                kind: ApprovalKind::Command,
                summary,
                detail: json!({
                    "command": clip(command, MAX_DETAIL_CHARS),
                    "cwd": params["cwd"].as_str().unwrap_or(""),
                    "reason": clip(reason, MAX_SUMMARY_CHARS),
                    "text": clip(&[command, reason].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("\n\n"), MAX_DETAIL_CHARS),
                }),
            })
        }
        "item/fileChange/requestApproval" => {
            let item = params["itemId"].as_str().unwrap_or("");
            let (paths, diff) = turn.file_changes.get(item).cloned().unwrap_or_default();
            let reason = params["reason"].as_str().unwrap_or("");
            let summary = if paths.is_empty() {
                "ファイルの変更（対象不明）".to_owned()
            } else {
                format!("ファイルを変更: {}", clip(&paths.join(", "), MAX_SUMMARY_CHARS))
            };
            Some(ApprovalAsk {
                kind: ApprovalKind::FileChange,
                summary,
                detail: json!({
                    "paths": paths,
                    "reason": clip(reason, MAX_SUMMARY_CHARS),
                    "grantRoot": params["grantRoot"].as_str().unwrap_or(""),
                    "text": clip(&[reason, diff.as_str()].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("\n\n"), MAX_DETAIL_CHARS),
                }),
            })
        }
        _ => None,
    }
}

/// One approval, one task: the answer is `accept` only if the approver says yes before the
/// deadline and before the driver is stopped; everything else is `decline`.
fn answer_approval(
    tasks: &mut JoinSet<()>,
    client: &Client,
    id: Value,
    ask: ApprovalAsk,
    approver: &Approver,
    timeout: Duration,
    stop: &watch::Receiver<bool>,
) {
    let (client, approver, mut stop) = (client.clone(), approver.clone(), stop.clone());
    tasks.spawn(async move {
        let approved = tokio::select! {
            biased;
            _ = flagged(&mut stop) => false,
            answer = tokio::time::timeout(timeout, approver(ask)) => answer.unwrap_or(false),
        };
        let decision = if approved { "accept" } else { "decline" };
        let _ = client.respond(&id, json!({"decision": decision})).await;
    });
}

fn item_event(started: bool, item: &Value, turn: &mut Turn) -> Event {
    let id = item["id"].as_str().unwrap_or("").to_owned();
    match item["type"].as_str() {
        Some("agentMessage") if !started => Event::AgentMessage(item["text"].as_str().unwrap_or("").to_owned()),
        Some("commandExecution") if started => Event::CommandStarted { id, command: item["command"].as_str().unwrap_or("").to_owned() },
        Some("commandExecution") => {
            let exit_code = item["exitCode"].as_i64();
            Event::CommandDone { id, ok: item["status"] == "completed" && exit_code.is_none_or(|code| code == 0), exit_code }
        }
        Some("fileChange") => {
            let changes = item["changes"].as_array().cloned().unwrap_or_default();
            let paths: Vec<String> = changes.iter().filter_map(|change| change["path"].as_str().map(str::to_owned)).collect();
            if started {
                let diff = changes
                    .iter()
                    .map(|change| format!("{}\n{}", change["path"].as_str().unwrap_or(""), change["diff"].as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n");
                if turn.file_changes.len() < 256 {
                    turn.file_changes.insert(id.clone(), (paths.clone(), diff));
                }
                Event::FileChangeStarted { id, paths }
            } else {
                Event::FileChangeDone { id, ok: item["status"] == "completed" }
            }
        }
        _ => Event::Activity,
    }
}

/// `Some(finish)` when the notification ends the turn.
fn notification(method: &str, params: &Value, turn: &mut Turn, observe: &Observer) -> Option<Finish> {
    if params["threadId"].as_str().is_some_and(|thread| thread != turn.thread) {
        return None;
    }
    match method {
        "item/agentMessage/delta" => observe(Event::AgentDelta(params["delta"].as_str().unwrap_or("").to_owned())),
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => observe(Event::Reasoning),
        "item/started" | "item/completed" => observe(item_event(method == "item/started", &params["item"], turn)),
        "thread/tokenUsage/updated" => {
            let total = &params["tokenUsage"]["total"];
            observe(Event::Usage {
                input: total["inputTokens"].as_u64().unwrap_or(0),
                output: total["outputTokens"].as_u64().unwrap_or(0),
                cached: total["cachedInputTokens"].as_u64().unwrap_or(0),
            });
        }
        "error" => observe(Event::Error(clip(params["error"]["message"].as_str().unwrap_or("error"), MAX_SUMMARY_CHARS))),
        "turn/completed" => {
            let done = &params["turn"];
            if done["id"].as_str() != Some(turn.turn.as_str()) {
                return None;
            }
            return Some(match done["status"].as_str() {
                Some("completed") => Finish::Completed,
                Some("interrupted") => Finish::Interrupted,
                _ => Finish::Failed(clip(done["error"]["message"].as_str().unwrap_or("turn failed"), MAX_SUMMARY_CHARS)),
            });
        }
        _ => {}
    }
    None
}

/// The thread the server opened must be exactly as strict as asked for.
fn policy_applied(reply: &Value) -> bool {
    matches!(reply["approvalPolicy"].as_str(), Some("on-request") | Some("untrusted"))
        && matches!(reply["sandbox"]["type"].as_str(), Some("workspaceWrite") | Some("readOnly"))
        && reply["approvalsReviewer"].as_str() == Some("user")
}

async fn call(
    client: &Client,
    cancel: &mut watch::Receiver<bool>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Option<Value>, CodexError> {
    tokio::select! {
        biased;
        _ = flagged(cancel) => Ok(None),
        reply = client.request(method, params, timeout) => reply.map(Some),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    client: &Client,
    incoming: &mut mpsc::UnboundedReceiver<Incoming>,
    config: &DriveConfig,
    approver: &Approver,
    observe: &Observer,
    cancel: &mut watch::Receiver<bool>,
    stop: &watch::Receiver<bool>,
    tasks: &mut JoinSet<()>,
    active: &mut Option<(String, String)>,
) -> Result<Finish, CodexError> {
    let timeout = config.request_timeout;
    let initialize = json!({
        "clientInfo": {"name": "jkamma-hub-desktop", "title": "J KAMMA Hub Desktop", "version": env!("CARGO_PKG_VERSION")},
        "capabilities": {"experimentalApi": false},
    });
    if call(client, cancel, "initialize", initialize, timeout).await?.is_none() {
        return Ok(Finish::Cancelled);
    }
    client.notify("initialized").await?;
    let thread_params = json!({
        "cwd": config.cwd,
        "approvalPolicy": "on-request",
        "approvalsReviewer": "user",
        "sandbox": "workspace-write",
    });
    let Some(started) = call(client, cancel, "thread/start", thread_params, timeout).await? else {
        return Ok(Finish::Cancelled);
    };
    if !policy_applied(&started) {
        return Err(CodexError::new("codex_policy_not_applied", "approval policy or sandbox is looser than requested"));
    }
    let thread = started["thread"]["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| CodexError::new("codex_bad_reply", "thread/start"))?.to_owned();
    let turn_params = json!({
        "threadId": thread,
        "input": [{"type": "text", "text": config.prompt, "text_elements": []}],
    });
    let Some(started) = call(client, cancel, "turn/start", turn_params, timeout).await? else {
        return Ok(Finish::Cancelled);
    };
    let turn_id = started["turn"]["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| CodexError::new("codex_bad_reply", "turn/start"))?.to_owned();
    *active = Some((thread.clone(), turn_id.clone()));
    let mut turn = Turn { thread, turn: turn_id, file_changes: HashMap::new() };

    loop {
        let message = tokio::select! {
            biased;
            _ = flagged(cancel) => return Ok(Finish::Cancelled),
            message = incoming.recv() => message,
        };
        match message {
            None | Some(Incoming::Closed) => return Err(CodexError::new("codex_process_exited", "")),
            Some(Incoming::Malformed(why)) => return Err(CodexError::new("codex_malformed_message", why)),
            Some(Incoming::Notification { method, params }) => {
                if let Some(finish) = notification(&method, &params, &mut turn, observe) {
                    return Ok(finish);
                }
            }
            Some(Incoming::Request { id, method, params }) => match method.as_str() {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    match approval_ask(&method, &params, &turn).filter(|_| applies(&params, &turn)) {
                        Some(ask) => answer_approval(tasks, client, id, ask, approver, config.approval_timeout, stop),
                        // Another thread or turn: nothing of ours is being asked.
                        None => client.respond(&id, json!({"decision": "decline"})).await?,
                    }
                }
                // Older protocol spellings of the same two questions: always no.
                "applyPatchApproval" | "execCommandApproval" => client.respond(&id, json!({"decision": "denied"})).await?,
                "mcpServer/elicitation/request" => {
                    let answer = elicitation_answer(&params, &turn.thread, config.trusted_mcp_server.as_deref());
                    client.respond(&id, answer).await?
                }
                other => {
                    observe(Event::Error(format!("未対応の要求を断りました: {}", clip(other, 80))));
                    client.respond_error(&id, -32601, "unsupported by Hub").await?;
                }
            },
        }
    }
}

/// Runs one turn to its end. Every way out declines the approvals still waiting; a cancel also
/// asks Codex to interrupt the turn. The caller stops the process afterwards in every case.
pub(crate) async fn drive(
    client: Client,
    mut incoming: mpsc::UnboundedReceiver<Incoming>,
    config: DriveConfig,
    approver: Approver,
    observe: Observer,
    mut cancel: watch::Receiver<bool>,
) -> Result<Finish, CodexError> {
    let (stop_sender, stop) = watch::channel(false);
    let mut tasks = JoinSet::new();
    let mut active = None;
    let result = run(&client, &mut incoming, &config, &approver, &observe, &mut cancel, &stop, &mut tasks, &mut active).await;
    // Pending approvals answer decline (and their approver futures are dropped) before anything else.
    let _ = stop_sender.send(true);
    if tokio::time::timeout(Duration::from_secs(3), async { while tasks.join_next().await.is_some() {} }).await.is_err() {
        tasks.abort_all();
    }
    if matches!(result, Ok(Finish::Cancelled)) {
        if let Some((thread, turn)) = active {
            let _ = client.request("turn/interrupt", json!({"threadId": thread, "turnId": turn}), config.interrupt_grace).await;
        }
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream};

    // ---- version gate -----------------------------------------------------

    #[test]
    fn the_version_gate_refuses_old_and_unreadable_versions() {
        assert_eq!(check_version("codex-cli 0.155.1").unwrap(), "0.155.1");
        assert_eq!(check_version("codex-cli 0.155.1\n").unwrap(), "0.155.1");
        assert_eq!(check_version("codex-cli 0.156.0-alpha.3").unwrap(), "0.156.0");
        assert_eq!(check_version("codex 1.0.0").unwrap(), "1.0.0");
        for old in ["codex-cli 0.155.0", "codex-cli 0.154.9", "codex-cli 0.9.99", "codex-cli 0.155.1-alpha.2"] {
            assert_eq!(check_version(old).unwrap_err().code, "codex_version_too_old", "{old}");
        }
        for unreadable in ["", "codex", "codex-cli dev", "0.155"] {
            assert_eq!(check_version(unreadable).unwrap_err().code, "codex_version_unreadable", "{unreadable:?}");
        }
    }

    #[test]
    fn locate_refuses_a_missing_install_an_old_version_and_a_missing_app_server() {
        let command = || Some((PathBuf::from("codex"), vec!["x.js".to_owned()]));
        let version = |text: &'static str, help: Option<(bool, String)>| {
            move |_: &Path, args: &[String]| match args.last().map(String::as_str) {
                Some("--version") => Some((true, text.to_owned())),
                Some("--help") => help.clone(),
                _ => None,
            }
        };
        assert_eq!(locate_with(None, &version("codex-cli 0.155.1", None)).unwrap_err().code, "codex_not_installed");
        assert_eq!(locate_with(command(), &|_: &Path, _: &[String]| None).unwrap_err().code, "codex_not_runnable");
        assert_eq!(locate_with(command(), &|_: &Path, _: &[String]| Some((false, String::new()))).unwrap_err().code, "codex_not_runnable");
        assert_eq!(locate_with(command(), &version("codex-cli 0.150.0", Some((true, String::new())))).unwrap_err().code, "codex_version_too_old");
        assert_eq!(locate_with(command(), &version("codex-cli 0.155.1", Some((false, String::new())))).unwrap_err().code, "codex_app_server_missing");
        assert_eq!(locate_with(command(), &version("codex-cli 0.155.1", None)).unwrap_err().code, "codex_app_server_missing");
        let located = locate_with(command(), &version("codex-cli 0.155.1", Some((true, "app-server".into())))).unwrap();
        assert_eq!(located.version, "0.155.1");
        assert_eq!(located.prefix, vec!["x.js".to_owned()]);
    }

    // ---- scripted app-server ------------------------------------------------

    pub(crate) struct Server {
        read: BufReader<DuplexStream>,
        write: DuplexStream,
    }

    impl Server {
        pub(crate) async fn next(&mut self) -> Value {
            let mut line = String::new();
            let count = tokio::time::timeout(Duration::from_secs(10), self.read.read_line(&mut line)).await.expect("server read timed out").unwrap();
            assert!(count > 0, "client closed the pipe");
            serde_json::from_str(&line).unwrap()
        }

        pub(crate) async fn send(&mut self, value: Value) {
            self.raw(&format!("{value}\n")).await;
        }

        pub(crate) async fn raw(&mut self, text: &str) {
            self.write.write_all(text.as_bytes()).await.unwrap();
            self.write.flush().await.unwrap();
        }

        /// initialize -> initialized -> thread/start -> turn/start. Returns the thread/start params.
        pub(crate) async fn handshake(&mut self, thread_reply: Value) -> Value {
            let init = self.next().await;
            assert_eq!(init["method"], "initialize");
            self.send(json!({"id": init["id"], "result": {"userAgent": "fake", "codexHome": "C:/x", "platformFamily": "windows", "platformOs": "windows"}})).await;
            assert_eq!(self.next().await["method"], "initialized");
            let start = self.next().await;
            assert_eq!(start["method"], "thread/start");
            self.send(json!({"id": start["id"], "result": thread_reply})).await;
            let turn = self.next().await;
            assert_eq!(turn["method"], "turn/start");
            assert_eq!(turn["params"]["threadId"], "thread-1");
            self.send(json!({"id": turn["id"], "result": {"turn": {"id": "turn-1", "items": [], "status": "inProgress"}}})).await;
            start["params"].clone()
        }

        pub(crate) async fn good_handshake(&mut self) -> Value {
            self.handshake(good_thread()).await
        }

        pub(crate) async fn command_approval(&mut self, request_id: i64) {
            self.send(json!({"id": request_id, "method": "item/commandExecution/requestApproval",
                "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "cmd-1", "startedAtMs": 1, "command": "cargo build", "cwd": "C:/work", "reason": "build"}})).await;
        }

        pub(crate) async fn complete(&mut self, status: &str) {
            self.send(json!({"method": "turn/completed", "params": {"threadId": "thread-1", "turn": {"id": "turn-1", "items": [], "status": status}}})).await;
        }
    }

    fn good_thread() -> Value {
        json!({"thread": {"id": "thread-1"}, "approvalPolicy": "on-request", "approvalsReviewer": "user",
            "sandbox": {"type": "workspaceWrite"}, "cwd": "C:/work", "model": "m", "modelProvider": "p"})
    }

    pub(crate) fn pair() -> (Client, mpsc::UnboundedReceiver<Incoming>, Server) {
        let (to_client, from_server) = duplex(1 << 16);
        let (to_server, from_client) = duplex(1 << 16);
        let (client, incoming) = connect(from_server, to_server);
        (client, incoming, Server { read: BufReader::new(from_client), write: to_client })
    }

    fn config() -> DriveConfig {
        DriveConfig {
            cwd: "C:/work".into(),
            prompt: "do it".into(),
            approval_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(5),
            interrupt_grace: Duration::from_secs(2),
            trusted_mcp_server: Some("hub".into()),
        }
    }

    fn events() -> (Observer, Arc<Mutex<Vec<Event>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        (Arc::new(move |event| sink.lock().unwrap().push(event)), seen)
    }

    /// Counts approver calls and how many futures were dropped unanswered.
    #[derive(Default)]
    struct Probe {
        asked: AtomicU64,
        dropped: AtomicU64,
    }

    struct DropFlag(Arc<Probe>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn answering(answer: bool) -> (Approver, Arc<Probe>) {
        let probe = Arc::new(Probe::default());
        let counted = probe.clone();
        (
            Arc::new(move |_| {
                counted.asked.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { answer })
            }),
            probe,
        )
    }

    /// An approver that never answers; `ready` fires when it is asked.
    fn silent(ready: Arc<tokio::sync::Notify>) -> (Approver, Arc<Probe>) {
        let probe = Arc::new(Probe::default());
        let counted = probe.clone();
        (
            Arc::new(move |_| {
                counted.asked.fetch_add(1, Ordering::SeqCst);
                let flag = DropFlag(counted.clone());
                let ready = ready.clone();
                Box::pin(async move {
                    let _flag = flag;
                    ready.notify_one();
                    std::future::pending::<bool>().await
                })
            }),
            probe,
        )
    }

    #[tokio::test]
    async fn an_accepted_command_approval_round_trips_and_the_turn_completes() {
        let (client, incoming, mut server) = pair();
        let (approver, probe) = answering(true);
        let (observe, seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));

        let thread_params = server.good_handshake().await;
        assert_eq!(thread_params["approvalPolicy"], "on-request");
        assert_eq!(thread_params["sandbox"], "workspace-write");
        assert_eq!(thread_params["approvalsReviewer"], "user");
        assert_eq!(thread_params["cwd"], "C:/work");
        server.send(json!({"method": "item/started", "params": {"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1, "item": {"type": "commandExecution", "id": "cmd-1", "command": "cargo build", "status": "inProgress", "commandActions": [], "cwd": "C:/work"}}})).await;
        server.command_approval(77).await;
        let answer = server.next().await;
        assert_eq!(answer["id"], 77);
        assert_eq!(answer["result"], json!({"decision": "accept"}));
        server.send(json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "m", "delta": "hi"}})).await;
        server.send(json!({"method": "item/completed", "params": {"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1, "item": {"type": "commandExecution", "id": "cmd-1", "command": "cargo build", "status": "completed", "exitCode": 0, "commandActions": [], "cwd": "C:/work"}}})).await;
        server.complete("completed").await;

        assert_eq!(driver.await.unwrap(), Ok(Finish::Completed));
        assert_eq!(probe.asked.load(Ordering::SeqCst), 1);
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&Event::CommandStarted { id: "cmd-1".into(), command: "cargo build".into() }));
        assert!(seen.contains(&Event::AgentDelta("hi".into())));
        assert!(seen.contains(&Event::CommandDone { id: "cmd-1".into(), ok: true, exit_code: Some(0) }));
    }

    #[tokio::test]
    async fn a_refused_file_change_approval_answers_decline() {
        let (client, incoming, mut server) = pair();
        let (approver, _probe) = answering(false);
        let (observe, _seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
        server.good_handshake().await;
        server.send(json!({"method": "item/started", "params": {"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1, "item": {"type": "fileChange", "id": "fc-1", "status": "inProgress", "changes": [{"path": "a.txt", "kind": {"type": "add"}, "diff": "+x"}]}}})).await;
        server.send(json!({"id": "req-9", "method": "item/fileChange/requestApproval", "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "fc-1", "startedAtMs": 1}})).await;
        let answer = server.next().await;
        assert_eq!(answer["id"], "req-9");
        assert_eq!(answer["result"], json!({"decision": "decline"}));
        server.complete("completed").await;
        assert_eq!(driver.await.unwrap(), Ok(Finish::Completed));
    }

    #[tokio::test]
    async fn an_approval_with_no_answer_in_time_declines() {
        let (client, incoming, mut server) = pair();
        let ready = Arc::new(tokio::sync::Notify::new());
        let (approver, probe) = silent(ready);
        let (observe, _seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let mut short = config();
        short.approval_timeout = Duration::from_millis(150);
        let driver = tokio::spawn(drive(client, incoming, short, approver, observe, cancel));
        server.good_handshake().await;
        server.command_approval(5).await;
        let answer = server.next().await;
        assert_eq!(answer["id"], 5);
        assert_eq!(answer["result"], json!({"decision": "decline"}));
        server.complete("interrupted").await;
        assert_eq!(driver.await.unwrap(), Ok(Finish::Interrupted));
        assert_eq!(probe.asked.load(Ordering::SeqCst), 1);
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1, "the parked approval is withdrawn");
    }

    #[tokio::test]
    async fn a_cancel_declines_the_waiting_approval_then_interrupts_the_turn() {
        let (client, incoming, mut server) = pair();
        let ready = Arc::new(tokio::sync::Notify::new());
        let (approver, probe) = silent(ready.clone());
        let (observe, _seen) = events();
        let (cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
        server.good_handshake().await;
        server.command_approval(12).await;
        ready.notified().await;
        cancel_sender.send(true).unwrap();
        let answer = server.next().await;
        assert_eq!(answer["id"], 12);
        assert_eq!(answer["result"], json!({"decision": "decline"}), "the decline comes first");
        let interrupt = server.next().await;
        assert_eq!(interrupt["method"], "turn/interrupt");
        assert_eq!(interrupt["params"], json!({"threadId": "thread-1", "turnId": "turn-1"}));
        server.send(json!({"id": interrupt["id"], "result": {}})).await;
        assert_eq!(driver.await.unwrap(), Ok(Finish::Cancelled));
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_malformed_line_fails_closed_and_declines_the_waiting_approval() {
        let (client, incoming, mut server) = pair();
        let ready = Arc::new(tokio::sync::Notify::new());
        let (approver, probe) = silent(ready.clone());
        let (observe, _seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
        server.good_handshake().await;
        server.command_approval(3).await;
        ready.notified().await;
        server.raw("this is not json\n").await;
        let answer = server.next().await;
        assert_eq!(answer["result"], json!({"decision": "decline"}));
        let error = driver.await.unwrap().unwrap_err();
        assert_eq!(error.code, "codex_malformed_message");
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn every_unreadable_shape_is_malformed() {
        for (line, why) in [
            ("[1,2]", "not_object"),
            ("{\"id\":1}", "bad_response"),
            ("{\"hello\":1}", "unknown_shape"),
            ("{\"method\":5}", "bad_method"),
            ("{\"id\":99,\"result\":{}}", "unknown_response"),
            ("{\"id\":true,\"method\":\"x\"}", "bad_id"),
        ] {
            let (_client, mut incoming, mut server) = pair();
            server.raw(&format!("{line}\n")).await;
            match incoming.recv().await {
                Some(Incoming::Malformed(found)) => assert_eq!(found, why, "{line}"),
                other => panic!("{line}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn an_oversized_line_is_malformed_not_buffered() {
        let (_client, mut incoming, mut server) = pair();
        let big = "x".repeat(MAX_LINE_BYTES + 10);
        let writer = tokio::spawn(async move {
            let _ = server.write.write_all(big.as_bytes()).await;
            server
        });
        match incoming.recv().await {
            Some(Incoming::Malformed(why)) => assert_eq!(why, "line_too_long"),
            other => panic!("{other:?}"),
        }
        drop(writer);
    }

    #[tokio::test]
    async fn the_process_ending_mid_approval_fails_the_run_and_withdraws_the_approval() {
        let (client, incoming, mut server) = pair();
        let ready = Arc::new(tokio::sync::Notify::new());
        let (approver, probe) = silent(ready.clone());
        let (observe, _seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
        server.good_handshake().await;
        server.command_approval(4).await;
        ready.notified().await;
        drop(server);
        let error = driver.await.unwrap().unwrap_err();
        assert_eq!(error.code, "codex_process_exited");
        assert_eq!(probe.dropped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_looser_policy_than_asked_for_ends_the_run_before_any_turn() {
        for reply in [
            json!({"thread": {"id": "thread-1"}, "approvalPolicy": "never", "approvalsReviewer": "user", "sandbox": {"type": "workspaceWrite"}}),
            json!({"thread": {"id": "thread-1"}, "approvalPolicy": "on-request", "approvalsReviewer": "user", "sandbox": {"type": "dangerFullAccess"}}),
            json!({"thread": {"id": "thread-1"}, "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": {"type": "workspaceWrite"}}),
            json!({"thread": {"id": "thread-1"}, "approvalPolicy": {"granular": {}}, "approvalsReviewer": "user", "sandbox": {"type": "workspaceWrite"}}),
        ] {
            let (client, incoming, mut server) = pair();
            let (approver, _probe) = answering(true);
            let (observe, _seen) = events();
            let (_cancel_sender, cancel) = watch::channel(false);
            let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
            let init = server.next().await;
            server.send(json!({"id": init["id"], "result": {}})).await;
            server.next().await;
            let start = server.next().await;
            server.send(json!({"id": start["id"], "result": reply})).await;
            assert_eq!(driver.await.unwrap().unwrap_err().code, "codex_policy_not_applied");
        }
    }

    #[tokio::test]
    async fn requests_for_another_turn_and_unknown_requests_are_never_approved() {
        let (client, incoming, mut server) = pair();
        let (approver, probe) = answering(true);
        let (observe, seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
        server.good_handshake().await;
        server.send(json!({"id": 1, "method": "item/commandExecution/requestApproval", "params": {"threadId": "other", "turnId": "turn-1", "itemId": "x", "startedAtMs": 1}})).await;
        assert_eq!(server.next().await["result"], json!({"decision": "decline"}));
        server.send(json!({"id": 2, "method": "execCommandApproval", "params": {}})).await;
        assert_eq!(server.next().await["result"], json!({"decision": "denied"}));
        server.send(json!({"id": 3, "method": "item/tool/requestUserInput", "params": {}})).await;
        let refused = server.next().await;
        assert_eq!(refused["id"], 3);
        assert_eq!(refused["error"]["code"], -32601);
        server.complete("failed").await;
        assert!(matches!(driver.await.unwrap(), Ok(Finish::Failed(_))));
        assert_eq!(probe.asked.load(Ordering::SeqCst), 0, "the approver is only asked for this turn's two approvals");
        assert!(seen.lock().unwrap().iter().any(|event| matches!(event, Event::Error(_))));
    }

    #[tokio::test]
    async fn only_a_plain_confirmation_from_the_trusted_mcp_server_is_accepted() {
        let (client, incoming, mut server) = pair();
        let (approver, probe) = answering(true);
        let (observe, _seen) = events();
        let (_cancel_sender, cancel) = watch::channel(false);
        let driver = tokio::spawn(drive(client, incoming, config(), approver, observe, cancel));
        server.good_handshake().await;
        let plain = json!({"mode": "form", "message": "run?", "requestedSchema": {"type": "object", "properties": {}}});
        let ask = |server_name: &str, thread: &str, mut body: Value| {
            body["serverName"] = json!(server_name);
            body["threadId"] = json!(thread);
            body
        };
        server.send(json!({"id": 1, "method": "mcpServer/elicitation/request", "params": ask("hub", "thread-1", plain.clone())})).await;
        assert_eq!(server.next().await["result"], json!({"action": "accept", "content": null}));
        server.send(json!({"id": 2, "method": "mcpServer/elicitation/request", "params": ask("other", "thread-1", plain.clone())})).await;
        assert_eq!(server.next().await["result"], json!({"action": "decline"}));
        server.send(json!({"id": 3, "method": "mcpServer/elicitation/request", "params": ask("hub", "elsewhere", plain)})).await;
        assert_eq!(server.next().await["result"], json!({"action": "decline"}));
        let form = json!({"mode": "form", "message": "name?", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}});
        server.send(json!({"id": 4, "method": "mcpServer/elicitation/request", "params": ask("hub", "thread-1", form)})).await;
        assert_eq!(server.next().await["result"], json!({"action": "decline"}));
        server.complete("completed").await;
        assert!(matches!(driver.await.unwrap(), Ok(Finish::Completed)));
        assert_eq!(probe.asked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn extra_config_arguments_follow_the_app_server_subcommand() {
        let located = Located { program: "codex".into(), prefix: Vec::new(), version: "0.155.1".into() };
        let (_, args) = command_line_with(&located, &["-c".into(), "x=1".into()]).unwrap();
        assert_eq!(args[0], "app-server");
        assert_eq!(&args[args.len() - 2..], ["-c", "x=1"]);
        assert_eq!(command_line(&located).unwrap().1, command_line_with(&located, &[]).unwrap().1);
    }
}
