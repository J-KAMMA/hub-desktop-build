//! Per-run permission server for Claude Code as a work engine (`pi_work_claude.rs`, 2026-12-05).
//!
//! `claude -p --permission-prompt-tool mcp__hubperm__approve` asks this loopback MCP server before
//! every tool call that would prompt. The answer is Hub's, one call at a time:
//!
//! - read-only tools (Read, Glob, Grep, LS) are allowed without asking, but only inside the
//!   workspace;
//! - Bash and PowerShell calls and every file change (Edit, Write, MultiEdit, NotebookEdit) park in
//!   the run's `pendingActions` seat until `pi_work_decide` answers; a yes covers that one call;
//! - a file change outside the workspace is denied without asking;
//! - any other tool, a call that cannot be read, a timeout, a cancel or a dropped approver is a deny
//!   (fail closed). There is no allow-for-session answer: `updatedInput` is always the input as it
//!   was shown, and no permission update is ever returned.
//!
//! The server listens on 127.0.0.1 on a random port, needs a per-run bearer token (handed to the
//! child only through the `HUB_PERMISSION_TOKEN` environment variable that the MCP header expands)
//! and refuses any request that carries an `Origin` or a foreign `Host`.

use crate::hub_mcp::{bearer_ok, host_allowed, plain, random_token, rpc_error, rpc_response, rpc_result, PROTOCOL_VERSION};
use crate::pi_sidecar::{PiApprovalRequest, PiApprover};
use axum::{
    body::Body,
    extract::State,
    http::{header, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Router,
};
use serde_json::{json, Value};
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{oneshot, watch};

pub(crate) const SERVER_NAME: &str = "hubperm";
pub(crate) const TOOL_NAME: &str = "approve";
/// The environment variable the MCP `Authorization` header expands. Its name contains TOKEN.
pub(crate) const TOKEN_ENV: &str = "HUB_PERMISSION_TOKEN";
/// A Write carries the whole file; the approval request is bounded but not tiny.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_SUMMARY_CHARS: usize = 400;
const MAX_DETAIL_CHARS: usize = 8 * 1024;

pub(crate) const COMMAND_TOOL: &str = "claude_command";
pub(crate) const FILE_CHANGE_TOOL: &str = "claude_file_change";

/// The value of `--permission-prompt-tool`.
pub(crate) fn prompt_tool_name() -> String {
    format!("mcp__{SERVER_NAME}__{TOOL_NAME}")
}

/// The value of `--mcp-config`. The token is not in it: the header names the environment variable.
pub(crate) fn mcp_config(url: &str) -> String {
    json!({"mcpServers": {SERVER_NAME: {
        "type": "http",
        "url": url,
        "headers": {"Authorization": format!("Bearer ${{{TOKEN_ENV}}}")},
    }}})
    .to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKind {
    ReadOnly,
    Command,
    FileChange,
    Other,
}

pub(crate) fn classify(tool: &str) -> ToolKind {
    match tool {
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" => ToolKind::ReadOnly,
        "Bash" | "PowerShell" => ToolKind::Command,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ToolKind::FileChange,
        _ => ToolKind::Other,
    }
}

fn clip(text: &str, limit: usize) -> String {
    let mut clipped: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        clipped.push('…');
    }
    clipped
}

// ---------------------------------------------------------------------------
// Workspace containment

fn lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => out.push(part.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(name) => out.push(name),
        }
    }
    Some(out)
}

fn plain_path(path: PathBuf) -> PathBuf {
    crate::pi_work::non_verbatim(path)
}

/// Whether `raw` (absolute, or relative to the workspace) lands inside `workspace`, also through
/// links and junctions: the deepest existing ancestor is resolved before comparing.
pub(crate) fn inside_workspace(workspace: &Path, raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    let Ok(root) = workspace.canonicalize().map(plain_path) else {
        return false;
    };
    let given = Path::new(raw);
    let joined = if given.is_absolute() { given.to_path_buf() } else { root.join(given) };
    let Some(target) = lexical(&joined) else {
        return false;
    };
    let mut existing = target.as_path();
    let mut tail = Vec::new();
    loop {
        if existing.exists() {
            break;
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return false;
        };
        tail.push(name.to_owned());
        existing = parent;
    }
    let Ok(mut resolved) = existing.canonicalize().map(plain_path) else {
        return false;
    };
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    resolved.starts_with(&root)
}

// ---------------------------------------------------------------------------
// The decision

/// What one run's server needs to decide.
#[derive(Clone)]
pub(crate) struct Policy {
    pub workspace: PathBuf,
    pub approver: PiApprover,
    /// Raised by cancel: every open ask answers deny.
    pub stop: watch::Receiver<bool>,
    pub timeout: Duration,
}

fn deny(message: &str) -> Value {
    json!({"behavior": "deny", "message": message})
}

fn allow(input: &Value) -> Value {
    json!({"behavior": "allow", "updatedInput": input})
}

fn str_field<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

fn change_path(input: &Value) -> Option<&str> {
    str_field(input, "file_path").or_else(|| str_field(input, "notebook_path"))
}

fn diff_lines(old: &str, new: &str) -> String {
    let side = |prefix: &str, text: &str| text.lines().map(|line| format!("{prefix} {line}")).collect::<Vec<_>>().join("\n");
    [side("-", old), side("+", new)].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The text the window shows under an approval: what will change, as plainly as Claude sent it.
fn change_text(tool: &str, input: &Value, path: &str) -> String {
    let body = match tool {
        "Edit" => diff_lines(str_field(input, "old_string").unwrap_or(""), str_field(input, "new_string").unwrap_or("")),
        "MultiEdit" => input
            .get("edits")
            .and_then(Value::as_array)
            .map(|edits| {
                edits
                    .iter()
                    .map(|edit| diff_lines(str_field(edit, "old_string").unwrap_or(""), str_field(edit, "new_string").unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n…\n")
            })
            .unwrap_or_default(),
        "Write" => str_field(input, "content").unwrap_or("").lines().map(|line| format!("+ {line}")).collect::<Vec<_>>().join("\n"),
        _ => str_field(input, "new_source").unwrap_or("").lines().map(|line| format!("+ {line}")).collect::<Vec<_>>().join("\n"),
    };
    clip(&format!("{path}\n{body}"), MAX_DETAIL_CHARS)
}

fn read_only_allowed(workspace: &Path, tool: &str, input: &Value) -> bool {
    for key in ["file_path", "notebook_path", "path"] {
        if let Some(path) = input.get(key) {
            // A path that is not a plain string cannot be checked: refuse.
            match path.as_str() {
                Some(path) if !path.is_empty() => {
                    if !inside_workspace(workspace, path) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    if tool == "Glob" {
        if let Some(pattern) = str_field(input, "pattern") {
            let pattern_path = Path::new(pattern);
            if pattern_path.is_absolute() || pattern.starts_with('/') || pattern.starts_with('\\') || pattern_path.components().any(|part| matches!(part, Component::ParentDir)) {
                return false;
            }
        }
    }
    true
}

async fn ask(policy: &Policy, request: PiApprovalRequest) -> bool {
    let mut stop = policy.stop.clone();
    let wait = async {
        loop {
            if *stop.borrow() {
                return;
            }
            if stop.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        biased;
        _ = wait => false,
        answer = tokio::time::timeout(policy.timeout, (policy.approver)(request)) => answer.map(|decision| decision.approved).unwrap_or(false),
    }
}

/// The verdict for one `approve` call. `arguments` is `{tool_name, input, tool_use_id}`.
pub(crate) async fn decide(policy: &Policy, arguments: &Value) -> Value {
    let Some(tool) = str_field(arguments, "tool_name") else {
        return deny("読み取れない要求のため断りました。");
    };
    let input = arguments.get("input").cloned().unwrap_or(Value::Null);
    if !input.is_object() {
        return deny("読み取れない要求のため断りました。");
    }
    match classify(tool) {
        ToolKind::ReadOnly => {
            if read_only_allowed(&policy.workspace, tool, &input) {
                allow(&input)
            } else {
                deny("作業フォルダの外は読めません。")
            }
        }
        ToolKind::Command => {
            let Some(command) = str_field(&input, "command").filter(|command| !command.is_empty()) else {
                return deny("コマンドが読み取れないため断りました。");
            };
            let description = str_field(&input, "description").unwrap_or("");
            let request = PiApprovalRequest {
                tool: COMMAND_TOOL.into(),
                summary: format!("コマンドを実行: {}", clip(command, MAX_SUMMARY_CHARS)),
                detail: json!({
                    "command": clip(command, MAX_DETAIL_CHARS),
                    "cwd": policy.workspace.to_string_lossy(),
                    "tool": tool,
                    "text": clip(&[command, description].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("\n\n"), MAX_DETAIL_CHARS),
                }),
            };
            if ask(policy, request).await { allow(&input) } else { deny("利用者が許可しませんでした。") }
        }
        ToolKind::FileChange => {
            let Some(path) = change_path(&input).filter(|path| !path.is_empty()) else {
                return deny("変更先が読み取れないため断りました。");
            };
            if !inside_workspace(&policy.workspace, path) {
                return deny("作業フォルダの外は変更できません。");
            }
            let request = PiApprovalRequest {
                tool: FILE_CHANGE_TOOL.into(),
                summary: format!("ファイルを変更: {}", clip(path, MAX_SUMMARY_CHARS)),
                detail: json!({"paths": [path], "tool": tool, "text": change_text(tool, &input, path)}),
            };
            if ask(policy, request).await { allow(&input) } else { deny("利用者が許可しませんでした。") }
        }
        ToolKind::Other => deny("この作業では使えない道具です。"),
    }
}

// ---------------------------------------------------------------------------
// The loopback MCP server

struct Shared {
    token: String,
    port: u16,
    policy: Policy,
}

/// Open while the run lives; dropping it closes the listener.
pub(crate) struct PermissionServer {
    url: String,
    token: String,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl PermissionServer {
    pub(crate) async fn start(policy: Policy) -> Result<Self, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|_| "claude_permission_bind_failed".to_owned())?;
        let port = listener.local_addr().map_err(|_| "claude_permission_bind_failed".to_owned())?.port();
        let token = random_token();
        let shared = Arc::new(Shared { token: token.clone(), port, policy });
        let app = Router::new().route("/mcp", any(handle)).with_state(shared);
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Self { url: format!("http://127.0.0.1:{port}/mcp"), token, stop: Some(stop), task })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// Goes to the child only through its environment; never logged.
    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for PermissionServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

fn tool_def() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Hub decides whether one tool call may run.",
        "inputSchema": {"type": "object", "properties": {
            "tool_name": {"type": "string"},
            "input": {"type": "object"},
            "tool_use_id": {"type": "string"},
        }, "required": ["tool_name", "input"]},
    })
}

async fn handle(State(shared): State<Arc<Shared>>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    if parts.headers.contains_key(header::ORIGIN) || !host_allowed(&parts.headers, shared.port) {
        return plain(StatusCode::FORBIDDEN);
    }
    if !bearer_ok(&parts.headers, &shared.token) {
        let mut response = plain(StatusCode::UNAUTHORIZED);
        response.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
        return response;
    }
    if parts.method != Method::POST {
        let mut response = plain(StatusCode::METHOD_NOT_ALLOWED);
        response.headers_mut().insert(header::ALLOW, header::HeaderValue::from_static("POST"));
        return response;
    }
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return plain(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
        return rpc_response(rpc_error(Value::Null, -32700, "parse error"));
    };
    let Some(object) = message.as_object() else {
        return rpc_response(rpc_error(Value::Null, -32600, "invalid request"));
    };
    let method = object.get("method").and_then(Value::as_str).unwrap_or("");
    let Some(id) = object.get("id").cloned().filter(|id| id.is_string() || id.is_number()) else {
        // A notification or a response: nothing to answer.
        return (StatusCode::ACCEPTED, "").into_response();
    };
    if method.is_empty() {
        return rpc_response(rpc_error(id, -32600, "invalid request"));
    }
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    let reply = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = ["2025-11-25", "2025-06-18", "2025-03-26"].into_iter().find(|version| *version == asked).unwrap_or(PROTOCOL_VERSION);
            rpc_result(id, json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "hub-desktop-permission", "version": env!("CARGO_PKG_VERSION")},
            }))
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({"tools": [tool_def()]})),
        "tools/call" => {
            if params.get("name").and_then(Value::as_str) != Some(TOOL_NAME) {
                rpc_error(id, -32602, "unknown tool")
            } else {
                let verdict = decide(&shared.policy, params.get("arguments").unwrap_or(&Value::Null)).await;
                rpc_result(id, json!({"content": [{"type": "text", "text": verdict.to_string()}]}))
            }
        }
        _ => rpc_error(id, -32601, "method not found"),
    };
    rpc_response(reply)
}

#[cfg(test)]
#[path = "claude_permission_tests.rs"]
mod tests;
