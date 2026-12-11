//! Claude Code as a work engine (`WorkEngine::Claude`, 2026-12-05, owner-approved, personal use).
//!
//! The run is `claude -p --input-format stream-json --output-format stream-json --verbose` in the
//! leased workspace, on the owner's own Claude Code login (the subscription). Hub never reads
//! Claude's credential files and the child never sees an API key: `ANTHROPIC_API_KEY`,
//! `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` and the cloud-provider switches are removed from its
//! environment.
//!
//! Approvals follow the Codex contract (docs/t3code-merge/CODEX-APP-SERVER.md), and the same
//! `pendingActions` seat answered by `pi_work_decide`:
//!
//! - Read, Glob, Grep and LS run by themselves, inside the workspace.
//! - Every Bash / PowerShell call and every Edit, Write, MultiEdit or NotebookEdit call is one pending
//!   action. Claude asks through `--permission-prompt-tool`, an MCP tool on a per-run loopback
//!   server (`claude_permission.rs`); a yes covers that call only. There is no allow-for-session
//!   answer. A change outside the workspace is denied without asking.
//! - No answer in time, a cancel, the process ending or an unreadable request all deny.
//! - Settings files are not loaded (`--setting-sources ""`) so no allow rule or hook of the owner's
//!   can answer for Hub. `Task`, `Agent`, `WebFetch` and `WebSearch` are always disallowed.
//!
//! Resume uses `--resume <session id>` and works while this Desktop still holds the session id of
//! the earlier run (it is not written to disk).

use super::*;
use crate::claude_permission as permission;
use std::collections::VecDeque;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_DIAGNOSTIC_LINES: usize = 40;
const MAX_DIAGNOSTIC_CHARS: usize = 400;
/// One stream-json line; a longer one ends the run.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// No answer by then is a deny.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// After a finished turn Claude gets this long to leave on its own (its transcript is closed by
/// then) before the process tree is stopped.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Removed from the child's environment, so the login is the subscription and never a key.
pub(crate) const SCRUBBED_ENV: [&str; 6] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];
/// Always off, whatever the owner's settings say.
const DISALLOWED_TOOLS: &str = "Task,Agent,WebFetch,WebSearch";

pub(crate) const NOTE: &str = "コマンドの実行とファイルの変更は、1件ずつ確認します。";

// ---------------------------------------------------------------------------
// Availability

#[derive(Debug)]
pub(crate) struct Unavailable {
    pub code: &'static str,
    pub detail: String,
}

fn unavailable(code: &'static str, detail: &str) -> Unavailable {
    Unavailable { code, detail: detail.into() }
}

#[derive(Clone, Debug)]
pub(crate) struct Located {
    pub program: PathBuf,
    /// Arguments that come before Claude's own (a script path when a test double runs on Node).
    pub prefix: Vec<String>,
    pub version: String,
}

pub(crate) fn scrub_env(command: &mut tokio::process::Command) {
    for name in SCRUBBED_ENV {
        command.env_remove(name);
    }
}

/// `2.1.322 (Claude Code)` -> `2.1.322`.
pub(crate) fn parse_version(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?;
    let parts: Vec<&str> = token.split('.').collect();
    (parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.len() <= 6 && part.bytes().all(|byte| byte.is_ascii_digit())))
        .then(|| token.to_owned())
}

pub(crate) async fn availability() -> Result<Located, Unavailable> {
    let program = crate::local_cli::claude_binary().ok_or_else(|| unavailable("claude_not_installed", "claude not found"))?;
    availability_with(program, Vec::new()).await
}

/// Installed, runnable and signed in. The login probe runs with the key variables removed, so a
/// key in the environment cannot make the subscription look signed in.
pub(crate) async fn availability_with(program: PathBuf, prefix: Vec<String>) -> Result<Located, Unavailable> {
    let mut version = crate::local_cli::quiet_command(&program);
    version.args(&prefix).arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    scrub_env(&mut version);
    let output = match tokio::time::timeout(Duration::from_secs(5), version.output()).await {
        Err(_) => return Err(unavailable("claude_not_runnable", "claude --version timed out")),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => return Err(unavailable("claude_not_installed", "claude not found")),
        Ok(Err(_)) => return Err(unavailable("claude_not_runnable", "claude did not start")),
        Ok(Ok(output)) => output,
    };
    if !output.status.success() {
        return Err(unavailable("claude_not_runnable", "claude --version failed"));
    }
    let version = parse_version(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| unavailable("claude_version_unreadable", "version not readable"))?;
    let mut status = crate::local_cli::quiet_command(&program);
    status.args(&prefix).args(["auth", "status", "--json"]);
    scrub_env(&mut status);
    match crate::cli_auth::probe_claude_command(status).await {
        crate::cli_auth::AuthState::Configured => Ok(Located { program, prefix, version }),
        crate::cli_auth::AuthState::Missing => Err(unavailable("claude_not_logged_in", "not logged in")),
        _ => Err(unavailable("claude_login_unknown", "login state unknown")),
    }
}

/// The picker row for Claude Code. Display data only; a start runs the gate again.
pub(crate) fn engine_row(result: Result<Located, Unavailable>) -> serde_json::Value {
    match result {
        Ok(located) => serde_json::json!({
            "id": "claude", "label": "Claude Code", "available": true, "version": located.version,
            "reason": null, "detail": null, "note": NOTE,
        }),
        Err(why) => serde_json::json!({
            "id": "claude", "label": "Claude Code", "available": false, "version": null,
            "reason": why.code, "detail": why.detail, "note": NOTE,
        }),
    }
}

#[tauri::command]
pub async fn pi_work_claude_engine(window: tauri::Webview) -> Result<serde_json::Value, String> {
    native_pi(&window)?;
    Ok(engine_row(availability().await))
}

// ---------------------------------------------------------------------------
// Command line

/// `sonnet`, `opus` or `haiku` only; anything else (a Pi model, a BYOK reference, nothing) is
/// `sonnet`. A model name from the window never reaches the command line.
pub(crate) fn model_alias(requested: Option<&str>) -> &'static str {
    let name = requested.map(|model| model.trim().to_ascii_lowercase()).unwrap_or_default();
    match name.strip_prefix("cli:claude/").unwrap_or(&name) {
        "opus" => "opus",
        "haiku" => "haiku",
        _ => "sonnet",
    }
}

/// Session ids are UUIDs; accept only that shape, starting with an alphanumeric, so a value can
/// never be read as a flag.
pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.as_bytes()[0].is_ascii_alphanumeric() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub(crate) fn run_args(model: &str, resume: Option<&str>, mcp_config: &str, prompt_tool: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        model,
        "--disallowedTools",
        DISALLOWED_TOOLS,
        "--permission-mode",
        "default",
        "--permission-prompt-tool",
        prompt_tool,
        "--mcp-config",
        mcp_config,
        "--strict-mcp-config",
        "--setting-sources",
        "",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    if let Some(session) = resume {
        args.extend(["--resume".to_owned(), session.to_owned()]);
    }
    args
}

pub(crate) fn build_command(located: &Located, workspace: &Path, args: &[String], token: &str) -> tokio::process::Command {
    let mut command = crate::local_cli::quiet_command(&located.program);
    command
        .args(&located.prefix)
        .args(args)
        .current_dir(non_verbatim(workspace.to_path_buf()))
        .env(permission::TOKEN_ENV, token)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    scrub_env(&mut command);
    command
}

// ---------------------------------------------------------------------------
// stream-json

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    Session(String),
    /// An assistant text block, or the final answer.
    Text(String),
    ToolStarted { id: String, tool: String, detail: String },
    ToolDone { id: String, ok: bool, preview: Option<String> },
    Usage { requests: u64, input: u64, output: u64, cached: u64, written: u64 },
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outcome {
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Message {
    Event(Event),
    Done(Outcome),
}

fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn tool_detail(tool: &str, input: &serde_json::Value) -> String {
    let field = |name: &str| input.get(name).and_then(|value| value.as_str()).unwrap_or("");
    let text = match tool {
        "Bash" | "PowerShell" => field("command"),
        "Glob" | "Grep" => field("pattern"),
        "LS" => field("path"),
        _ => [field("file_path"), field("notebook_path")].into_iter().find(|value| !value.is_empty()).unwrap_or(""),
    };
    clip(text, 400)
}

fn result_preview(content: &serde_json::Value) -> Option<String> {
    let text = match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks.iter().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    let text = text.trim();
    (!text.is_empty()).then(|| clip(text, 200))
}

fn count(usage: &serde_json::Value, key: &str) -> u64 {
    usage[key].as_u64().unwrap_or(0)
}

/// One stream-json line -> what it means for the run. `None` is a line that is not a JSON object.
pub(crate) fn parse_line(line: &str) -> Option<Vec<Message>> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    let mut messages = Vec::new();
    match object.get("type").and_then(|kind| kind.as_str()) {
        Some("system") if object.get("subtype").and_then(|kind| kind.as_str()) == Some("init") => {
            if let Some(session) = object.get("session_id").and_then(|id| id.as_str()).filter(|id| valid_session_id(id)) {
                messages.push(Message::Event(Event::Session(session.to_owned())));
            }
        }
        Some("assistant") => {
            for block in value["message"]["content"].as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(text) = block["text"].as_str().filter(|text| !text.trim().is_empty()) {
                            messages.push(Message::Event(Event::Text(text.to_owned())));
                        }
                    }
                    Some("tool_use") => {
                        let tool = block["name"].as_str().unwrap_or("");
                        messages.push(Message::Event(Event::ToolStarted {
                            id: block["id"].as_str().unwrap_or("").to_owned(),
                            tool: tool.to_owned(),
                            detail: tool_detail(tool, &block["input"]),
                        }));
                    }
                    _ => {}
                }
            }
        }
        Some("user") => {
            for block in value["message"]["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result" {
                    messages.push(Message::Event(Event::ToolDone {
                        id: block["tool_use_id"].as_str().unwrap_or("").to_owned(),
                        ok: block["is_error"].as_bool() != Some(true),
                        preview: result_preview(&block["content"]),
                    }));
                }
            }
        }
        Some("result") => {
            if let Some(session) = object.get("session_id").and_then(|id| id.as_str()).filter(|id| valid_session_id(id)) {
                messages.push(Message::Event(Event::Session(session.to_owned())));
            }
            let usage = &value["usage"];
            if usage.is_object() {
                messages.push(Message::Event(Event::Usage {
                    requests: value["num_turns"].as_u64().unwrap_or(1),
                    input: count(usage, "input_tokens"),
                    output: count(usage, "output_tokens"),
                    cached: count(usage, "cache_read_input_tokens"),
                    written: count(usage, "cache_creation_input_tokens"),
                }));
            }
            let text = value["result"].as_str().unwrap_or("").to_owned();
            let failed = value["is_error"].as_bool() == Some(true) || value["subtype"].as_str().is_some_and(|kind| kind != "success");
            let error = failed.then(|| if text.is_empty() { value["subtype"].as_str().unwrap_or("error").to_owned() } else { text.clone() });
            messages.push(Message::Done(Outcome { ok: !failed, text, error }));
        }
        _ => {}
    }
    Some(messages)
}

/// A finished turn that failed for lack of a login is reported as that, not as a generic failure.
fn failure_code(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if lower.contains("not logged in") || lower.contains("/login") || lower.contains("invalid api key") || lower.contains("authentication") {
        "claude_not_logged_in"
    } else {
        "claude_turn_failed"
    }
}

// ---------------------------------------------------------------------------
// Driver

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    Completed,
    Failed(String),
    /// The caller cancelled; open asks were denied by the same flag.
    Cancelled,
}

pub(crate) type Observer = Arc<dyn Fn(Event) + Send + Sync>;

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

enum Line {
    Eof,
    TooLong,
    Text(String),
}

async fn read_line<R: AsyncBufReadExt + Unpin>(reader: &mut R, buffer: &mut Vec<u8>) -> std::io::Result<Line> {
    buffer.clear();
    let read = (&mut *reader).take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', buffer).await?;
    if read == 0 {
        return Ok(Line::Eof);
    }
    if buffer.len() > MAX_LINE_BYTES {
        return Ok(Line::TooLong);
    }
    Ok(Line::Text(String::from_utf8_lossy(buffer).trim().to_owned()))
}

fn user_message(prompt: &str) -> String {
    let mut line = serde_json::json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}}).to_string();
    line.push('\n');
    line
}

/// Sends the prompt and reads the turn to its `result`. Approvals do not pass through here: Claude
/// asks the permission server, which shares `cancel`.
pub(crate) async fn drive<R, W>(stdout: R, mut stdin: W, prompt: &str, observe: &Observer, mut cancel: watch::Receiver<bool>) -> Result<Finish, &'static str>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if stdin.write_all(user_message(prompt).as_bytes()).await.is_err() || stdin.flush().await.is_err() {
        return Err("claude_process_exited");
    }
    let mut reader = tokio::io::BufReader::new(stdout);
    let mut buffer = Vec::new();
    loop {
        let line = tokio::select! {
            biased;
            _ = flagged(&mut cancel) => return Ok(Finish::Cancelled),
            line = read_line(&mut reader, &mut buffer) => line,
        };
        let text = match line {
            Err(_) | Ok(Line::Eof) => return Err("claude_process_exited"),
            Ok(Line::TooLong) => return Err("claude_message_too_long"),
            Ok(Line::Text(text)) => text,
        };
        if text.is_empty() {
            continue;
        }
        let Some(messages) = parse_line(&text) else {
            observe(Event::Error("claude_unreadable_line".into()));
            continue;
        };
        for message in messages {
            match message {
                Message::Event(event) => observe(event),
                Message::Done(outcome) => {
                    if !outcome.text.is_empty() {
                        observe(Event::Text(outcome.text.clone()));
                    }
                    // Closing stdin lets Claude finish and leave.
                    drop(stdin);
                    return Ok(match outcome.error {
                        None => Finish::Completed,
                        Some(error) => Finish::Failed(error),
                    });
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Run record

fn diagnostic(buffer: &Mutex<VecDeque<String>>, line: &str) {
    let mut buffer = buffer.lock().unwrap();
    if buffer.len() >= MAX_DIAGNOSTIC_LINES {
        buffer.pop_front();
    }
    buffer.push_back(line.chars().take(MAX_DIAGNOSTIC_CHARS).collect());
}

fn call_name(tool: &str) -> &'static str {
    match tool {
        "Bash" | "PowerShell" => permission::COMMAND_TOOL,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => permission::FILE_CHANGE_TOOL,
        "Read" | "NotebookRead" => "claude_read",
        "Glob" | "LS" => "claude_list",
        "Grep" => "claude_search",
        _ => "claude_other",
    }
}

fn push_call(state: &mut PiRunState, call: PiToolCall) {
    if state.tool_calls.len() >= MAX_TOOL_CALLS {
        state.tool_calls.remove(0);
    }
    state.tool_calls.push(call);
}

/// One event -> the run record, in the shapes the Codex engine leaves, so the transcript shows it
/// unchanged.
fn apply_event(state: &mut PiRunState, stderr: &Mutex<VecDeque<String>>, event: Event) {
    state.agent_events += 1;
    match event {
        Event::Session(_) => {}
        Event::Text(text) => {
            state.final_output = clip(&text, MAX_PARTIAL_OUTPUT_CHARS);
            state.partial_output.clear();
        }
        Event::ToolStarted { id, tool, detail } => push_call(
            state,
            PiToolCall { id, name: call_name(&tool).into(), detail: (!detail.is_empty()).then_some(detail), ok: None, preview: None },
        ),
        Event::ToolDone { id, ok, preview } => {
            if let Some(call) = state.tool_calls.iter_mut().rev().find(|call| call.id == id) {
                call.ok = Some(ok);
                call.preview = preview;
            }
        }
        Event::Usage { requests, input, output, cached, written } => {
            state.usage.requests = state.usage.requests.saturating_add(requests);
            state.usage.input = input;
            state.usage.output = output;
            state.usage.cache_read = cached;
            state.usage.cache_write = written;
        }
        Event::Error(message) => diagnostic(stderr, &message),
    }
}

/// A connected `claude` (or a test double speaking the same lines).
pub(super) struct Process {
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub child: Option<tokio::process::Child>,
    pub stderr: Arc<Mutex<VecDeque<String>>>,
    /// Closed with the run.
    pub permission: Option<permission::PermissionServer>,
}

fn spawn_process(located: &Located, workspace: &Path, args: &[String], server: permission::PermissionServer) -> Result<Process, String> {
    let mut child = build_command(located, workspace, args, server.token()).spawn().map_err(|_| "claude_spawn_failed".to_owned())?;
    let (Some(stdin), Some(stdout), Some(stderr_pipe)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        return Err("claude_spawn_failed".into());
    };
    let stderr = Arc::new(Mutex::new(VecDeque::new()));
    let drain = stderr.clone();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stderr_pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            diagnostic(&drain, &line);
        }
    });
    Ok(Process { stdout: Box::new(stdout), stdin: Box::new(stdin), child: Some(child), stderr, permission: Some(server) })
}

/// A finished turn lets Claude leave by itself for a moment; everything else stops the tree now.
async fn stop_child(child: &mut tokio::process::Child, finished_cleanly: bool) {
    if finished_cleanly && tokio::time::timeout(EXIT_GRACE, child.wait()).await.is_ok() {
        return;
    }
    crate::dev_cli::terminate_process_tree(child).await;
}

impl PiWorkService {
    /// The session id of an earlier Claude run, only for a resume in the same workspace.
    fn claude_session_for(&self, run_id: &str, workspace: &Path) -> Option<String> {
        let (saved_workspace, session) = self.claude_sessions.lock().unwrap().get(run_id).cloned()?;
        (non_verbatim(saved_workspace) == non_verbatim(workspace.to_path_buf()) && valid_session_id(&session)).then_some(session)
    }

    /// Starts a Claude Code run in `workspace`: the availability gate, the permission server, the
    /// process, then the run.
    pub(crate) async fn start_claude(
        &self,
        workspace: PathBuf,
        prompt: &str,
        model: Option<&str>,
        resume_id: Option<&str>,
        leases: &Arc<tokio::sync::Mutex<DevRuns>>,
    ) -> Result<PiRunState, String> {
        let located = availability().await.map_err(|why| why.code.to_owned())?;
        self.start_claude_located(located, workspace, prompt, model, resume_id, leases).await
    }

    pub(super) async fn start_claude_located(
        &self,
        located: Located,
        workspace: PathBuf,
        prompt: &str,
        model: Option<&str>,
        resume_id: Option<&str>,
        leases: &Arc<tokio::sync::Mutex<DevRuns>>,
    ) -> Result<PiRunState, String> {
        let session = match resume_id {
            None => None,
            Some(id) => Some(self.claude_session_for(id, &workspace).ok_or("claude_resume_unavailable")?),
        };
        let alias = model_alias(model);
        let cwd = workspace.clone();
        self.begin_claude(workspace, prompt.to_owned(), resume_id.map(str::to_owned), alias, leases, move |policy| async move {
            let server = permission::PermissionServer::start(policy).await?;
            let args = run_args(alias, session.as_deref(), &permission::mcp_config(server.url()), &permission::prompt_tool_name());
            spawn_process(&located, &cwd, &args, server)
        })
        .await
    }

    pub(super) async fn begin_claude<F, Fut>(
        &self,
        workspace: PathBuf,
        prompt: String,
        resumed_from: Option<String>,
        model: &str,
        leases: &Arc<tokio::sync::Mutex<DevRuns>>,
        spawn: F,
    ) -> Result<PiRunState, String>
    where
        F: FnOnce(permission::Policy) -> Fut,
        Fut: std::future::Future<Output = Result<Process, String>>,
    {
        let id = uuid::Uuid::new_v4().to_string();
        leases.lock().await.reserve_work(&workspace, &id).map_err(str::to_owned)?;
        let mut initialization = PiInitializationGuard::new(self, leases, &workspace, &id);
        let file_changes = Arc::new(Mutex::new(PiChangeArchive::new()));
        let state = Arc::new(Mutex::new(PiRunState {
            image_receipt_valid: true,
            image_attachments: Vec::new(),
            image_context_refs: Vec::new(),
            prompt_image_ids: Vec::new(),
            reattached_image_ids: Vec::new(),
            image_request_id: None,
            generation: None,
            supports_steering: false,
            instructions: Vec::new(),
            changes: file_changes.lock().unwrap().summary(),
            verification: None,
            fast_check: None,
            compaction: None,
            plan: Vec::new(),
            drafts: Vec::new(),
            best_of: None,
            engine: WorkEngine::Claude,
            usage: PiUsage::default(),
            continuation: PiContinuation { available: false, resumed_from: resumed_from.clone(), error: None },
            final_output: String::new(),
            id: id.clone(),
            workspace: non_verbatim(workspace.clone()).to_string_lossy().into_owned(),
            script: "claude -p".into(),
            model: format!("claude/{model}"),
            prompt: prompt.clone(),
            // Nothing is pre-approved: every command and file change asks.
            allow_write: false,
            allow_exec: false,
            allow_http: false,
            allow_test: false,
            status: "running".into(),
            hello: None,
            tool_calls: Vec::new(),
            pending_actions: Vec::new(),
            agent_events: 0,
            partial_output: String::new(),
            outcome: None,
            stderr_tail: String::new(),
            started_at_ms: now_ms(),
            ended_at_ms: None,
        }));
        let journal = self.start_journal(&id);
        if let Some(journal) = &journal {
            let _ = journal
                .session(serde_json::json!({
                    "runId": id, "workspace": workspace.to_string_lossy(), "engine": "Claude", "model": format!("claude/{model}"),
                    "resumedFrom": resumed_from, "allowWrite": false, "allowExec": false, "allowHttp": false,
                }))
                .and_then(|_| journal.user_input(&prompt));
        }
        let decisions = Arc::new(Mutex::new(HashMap::<String, oneshot::Sender<PiDecision>>::new()));
        let (changes, _) = watch::channel(0u64);
        let pi_approver = approver_with_journal(state.clone(), decisions.clone(), changes.clone(), journal);
        let (cancel_sender, cancel) = watch::channel(false);
        let policy = permission::Policy {
            workspace: workspace.clone(),
            approver: pi_approver,
            stop: cancel.clone(),
            timeout: APPROVAL_TIMEOUT,
        };
        let process = match spawn(policy).await {
            Ok(process) => process,
            Err(error) => {
                self.close_journal(&id, "failed", false);
                return Err(error);
            }
        };
        let observe: Observer = {
            let (state, stderr, changes, sessions) = (state.clone(), process.stderr.clone(), changes.clone(), self.claude_sessions.clone());
            let (run_id, session_workspace) = (id.clone(), workspace.clone());
            Arc::new(move |event| {
                if let Event::Session(session) = &event {
                    sessions.lock().unwrap().insert(run_id.clone(), (session_workspace.clone(), session.clone()));
                }
                {
                    let mut state = state.lock().unwrap();
                    if state.status != "running" {
                        return;
                    }
                    apply_event(&mut state, &stderr, event);
                }
                changes.send_modify(|version| *version += 1);
            })
        };
        // The Codex engine's cancel path serves this one too: one flag per run, raised by `cancel`.
        self.codex_cancels.lock().unwrap().insert(id.clone(), cancel_sender);

        let run = Arc::new(PiRun {
            steering: None,
            steering_checkpoint: None,
            steering_ledger: Mutex::default(),
            steering_gate: tokio::sync::Mutex::new(()),
            file_changes,
            state: state.clone(),
            workspace: workspace.clone(),
            stderr: process.stderr.clone(),
            decisions: decisions.clone(),
            wait: Mutex::new(None),
            recorded: Arc::new(AtomicBool::new(false)),
            changes: changes.clone(),
        });
        // Registered before the task can finish; cancel never sees an unassigned handle.
        let mut wait = run.wait.lock().unwrap();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.order.push(id.clone());
            inner.runs.insert(id.clone(), run.clone());
        }
        let (service, leases_for_task, recorded, stderr) = (self.clone(), leases.clone(), run.recorded.clone(), process.stderr.clone());
        let (task_state, task_workspace, task_id) = (state.clone(), workspace.clone(), id.clone());
        *wait = Some(tokio::spawn(async move {
            let mut child = process.child;
            let permission_server = process.permission;
            let result = drive(process.stdout, process.stdin, &prompt, &observe, cancel).await;
            if let Some(child) = child.as_mut() {
                stop_child(child, matches!(result, Ok(Finish::Completed | Finish::Failed(_)))).await;
            }
            // The permission server lives exactly as long as the run.
            drop(permission_server);
            service.codex_cancels.lock().unwrap().remove(&task_id);
            if matches!(result, Ok(Finish::Cancelled)) {
                // `cancel` owns the terminal transition.
                return;
            }
            if let Err(error) = &result {
                diagnostic(&stderr, error);
            }
            let has_session = service.claude_sessions.lock().unwrap().contains_key(&task_id);
            let mut snapshot = {
                let mut state = task_state.lock().unwrap();
                state.ended_at_ms = Some(now_ms());
                clear_transient(&mut state);
                state.continuation.available = has_session;
                let (status, error) = match result {
                    Ok(Finish::Completed) => ("done", None),
                    Ok(Finish::Failed(message)) => {
                        diagnostic(&stderr, &message);
                        ("failed", Some(failure_code(&message).to_owned()))
                    }
                    Ok(Finish::Cancelled) => ("cancelled", None),
                    Err(code) => ("failed", Some(code.to_owned())),
                };
                state.status = status.into();
                state.outcome = Some(PiOutcome { ok: status == "done", verified: false, exit_code: None, error });
                state.clone()
            };
            changes.send_modify(|version| *version += 1);
            snapshot.stderr_tail = stderr.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
            service.record_terminal(&recorded, &snapshot);
            // Terminal status already blocks new approvals; dropping the senders fails any
            // receiver still waiting closed.
            decisions.lock().unwrap().clear();
            leases_for_task.lock().await.release_work(&task_workspace, &task_id);
            let finished = service.status(&task_id).unwrap_or(snapshot);
            queue_runtime::after_terminal(service, leases_for_task, &finished);
        }));
        drop(wait);
        initialization.disarm();
        let snapshot = state.lock().unwrap().clone();
        Ok(snapshot)
    }
}

#[cfg(test)]
#[path = "pi_work_claude_tests.rs"]
mod tests;
