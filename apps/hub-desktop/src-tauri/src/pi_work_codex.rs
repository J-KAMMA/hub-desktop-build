//! Codex as a work engine (`WorkEngine::Codex`; docs/t3code-merge/CODEX-APP-SERVER.md).
//!
//! `codex_app_server.rs` speaks the protocol; this file makes one Codex turn a Hub work run:
//! the same run record, the same `pendingActions` seat for approvals (answered by
//! `pi_work_decide`), the same history line and the same workspace lease as the other engines.
//!
//! - Codex asks before every command and every file change; each ask is one pending action
//!   (`codex_command`, `codex_file_change`). A yes is `accept` for that one item, never for the
//!   session.
//! - No answer in time, a cancel, the process ending or a message Hub cannot read all answer
//!   `decline` and end the run as failed or cancelled.
//! - Cancel asks Codex to interrupt first, then the process tree is stopped.
//! - There is no resume: a Codex run keeps no checkpoint, so `continuation.available` is false.
//!   Hub-side change tracking is not wired either (`changes` stays untracked); Codex's own file
//!   change items show up as tool calls.

use super::*;
use crate::codex_app_server as codex;
use crate::hub_mcp::{HubClientFetcher, HubMcpConfig, HubMcpHandle, HubMcpServer, PendingActionsGate, WorkspaceMarket};
use std::collections::VecDeque;

/// The name Codex sees for Hub's tool server (`mcp__hub__hub_search`, ...).
const HUB_MCP_NAME: &str = "hub";
/// The environment variable that carries the bearer token to the app-server process. Its name
/// contains TOKEN, so Codex's default shell policy also keeps it out of the commands it runs.
const HUB_MCP_TOKEN_ENV: &str = "HUB_MCP_TOKEN";

/// One run's Hub tool server. Dropping it closes the server; the gate answers deny until the
/// run's approver is bound.
pub(super) struct HubMcpRun {
    handle: HubMcpHandle,
    gate: Arc<PendingActionsGate>,
}

/// `-c` arguments that add the server to the app-server. The URL is not a secret; the token
/// goes only through the environment variable named here, never through arguments.
pub(super) fn hub_mcp_args(url: &str) -> Vec<String> {
    vec![
        "-c".into(),
        format!("mcp_servers.{HUB_MCP_NAME}.url=\"{url}\""),
        "-c".into(),
        format!("mcp_servers.{HUB_MCP_NAME}.bearer_token_env_var=\"{HUB_MCP_TOKEN_ENV}\""),
    ]
}

/// Hub's tools are offered only when this Desktop has an enrolled account.
pub(super) fn account_allows_hub_tools(state: &str) -> bool {
    state == "registered"
}

async fn start_hub_mcp(workspace: &std::path::Path) -> Option<HubMcpRun> {
    let base = crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref());
    let state = tokio::task::spawn_blocking(move || crate::desktop_account::status(&base).map(|status| status.state.to_owned()))
        .await
        .ok()?
        .ok()?;
    if !account_allows_hub_tools(&state) {
        return None;
    }
    let gate = Arc::new(PendingActionsGate::unbound());
    let config = HubMcpConfig { market: Some(Arc::new(WorkspaceMarket { workspace: workspace.to_path_buf() })), ..Default::default() };
    let handle = HubMcpServer::start_with(Arc::new(HubClientFetcher::from_env()), gate.clone(), config).await.ok()?;
    Some(HubMcpRun { handle, gate })
}

const MAX_DIAGNOSTIC_LINES: usize = 40;
const MAX_DIAGNOSTIC_CHARS: usize = 400;
/// How long `cancel` waits for the decline, `turn/interrupt` and process stop before it aborts.
pub(super) const CANCEL_GRACE: Duration = Duration::from_secs(8);

/// A connected `codex app-server` (or a test double speaking the same lines).
pub(super) struct Process {
    pub client: codex::Client,
    pub incoming: tokio::sync::mpsc::UnboundedReceiver<codex::Incoming>,
    pub child: Option<tokio::process::Child>,
    pub stderr: Arc<Mutex<VecDeque<String>>>,
    /// Hub's tool server for this run (signed-in Desktop only); closed when the run ends.
    pub hub_mcp: Option<HubMcpRun>,
}

fn diagnostic(buffer: &Mutex<VecDeque<String>>, line: &str) {
    let mut buffer = buffer.lock().unwrap();
    if buffer.len() >= MAX_DIAGNOSTIC_LINES {
        buffer.pop_front();
    }
    buffer.push_back(line.chars().take(MAX_DIAGNOSTIC_CHARS).collect());
}

fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn push_call(state: &mut PiRunState, call: PiToolCall) {
    if state.tool_calls.len() >= MAX_TOOL_CALLS {
        state.tool_calls.remove(0);
    }
    state.tool_calls.push(call);
}

fn settle_call(state: &mut PiRunState, id: &str, ok: bool, preview: Option<String>) {
    if let Some(call) = state.tool_calls.iter_mut().rev().find(|call| call.id == id) {
        call.ok = Some(ok);
        call.preview = preview;
    }
}

/// One Codex notification -> the run record. Reasoning only counts as progress (its text is not
/// kept); a streamed answer is the live tail until Codex finishes the message.
fn apply_event(state: &mut PiRunState, stderr: &Mutex<VecDeque<String>>, event: codex::Event) {
    state.agent_events += 1;
    match event {
        codex::Event::AgentDelta(text) => push_partial(state, &text),
        codex::Event::AgentMessage(text) => {
            state.final_output = clip(&text, MAX_PARTIAL_OUTPUT_CHARS);
            state.partial_output.clear();
        }
        codex::Event::Reasoning | codex::Event::Activity => {}
        codex::Event::CommandStarted { id, command } => push_call(
            state,
            PiToolCall { id, name: "codex_command".into(), detail: Some(clip(&command, 400)), ok: None, preview: None },
        ),
        codex::Event::CommandDone { id, ok, exit_code } => {
            settle_call(state, &id, ok, exit_code.map(|code| format!("exit {code}")));
        }
        codex::Event::FileChangeStarted { id, paths } => push_call(
            state,
            PiToolCall { id, name: "codex_file_change".into(), detail: Some(clip(&paths.join(", "), 400)), ok: None, preview: None },
        ),
        codex::Event::FileChangeDone { id, ok } => settle_call(state, &id, ok, None),
        codex::Event::Usage { input, output, cached } => {
            state.usage.requests = state.usage.requests.saturating_add(1);
            state.usage.input = input;
            state.usage.output = output;
            state.usage.cache_read = cached;
        }
        codex::Event::Error(message) => diagnostic(stderr, &message),
    }
}

impl PiWorkService {
    /// Starts a Codex run in `workspace`: the version gate, the process, then the run.
    pub(crate) async fn start_codex(
        &self,
        workspace: PathBuf,
        prompt: &str,
        leases: &Arc<tokio::sync::Mutex<DevRuns>>,
    ) -> Result<PiRunState, String> {
        let located = tokio::task::spawn_blocking(codex::availability)
            .await
            .map_err(|_| "codex_unavailable".to_owned())?
            .map_err(|why| why.code.to_owned())?;
        let hub_mcp = start_hub_mcp(&workspace).await;
        let extra = hub_mcp.as_ref().map(|run| hub_mcp_args(run.handle.url())).unwrap_or_default();
        let (program, args) = codex::command_line_with(&located, &extra).map_err(|why| why.code.to_owned())?;
        // The app-server is started in the leased folder with kill-on-drop; stopping it also ends
        // its children (`terminate_process_tree`).
        let mut command = crate::local_cli::quiet_command(program);
        if let Some(run) = &hub_mcp {
            command.env(HUB_MCP_TOKEN_ENV, run.handle.token());
        }
        let mut child = command
            .args(args)
            .current_dir(&workspace)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "codex_spawn_failed".to_owned())?;
        let (Some(stdin), Some(stdout), Some(stderr_pipe)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            return Err("codex_spawn_failed".into());
        };
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let drain = stderr.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                diagnostic(&drain, &line);
            }
        });
        let (client, incoming) = codex::connect(stdout, stdin);
        let cwd = non_verbatim(workspace.clone()).to_string_lossy().into_owned();
        let mut config = codex::DriveConfig::new(cwd, prompt.to_owned());
        if hub_mcp.is_some() {
            config.trusted_mcp_server = Some(HUB_MCP_NAME.to_owned());
        }
        self.begin_codex(
            workspace,
            prompt.to_owned(),
            leases,
            Process { client, incoming, child: Some(child), stderr, hub_mcp },
            config,
        )
        .await
    }

    pub(super) async fn begin_codex(
        &self,
        workspace: PathBuf,
        prompt: String,
        leases: &Arc<tokio::sync::Mutex<DevRuns>>,
        process: Process,
        config: codex::DriveConfig,
    ) -> Result<PiRunState, String> {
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
            engine: WorkEngine::Codex,
            usage: PiUsage::default(),
            continuation: PiContinuation::default(),
            final_output: String::new(),
            id: id.clone(),
            workspace: non_verbatim(workspace.clone()).to_string_lossy().into_owned(),
            script: "codex app-server".into(),
            model: "codex".into(),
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
                    "runId": id, "workspace": workspace.to_string_lossy(), "engine": "Codex", "model": "codex",
                    "allowWrite": false, "allowExec": false, "allowHttp": false,
                }))
                .and_then(|_| journal.user_input(&prompt));
        }
        let decisions = Arc::new(Mutex::new(HashMap::<String, oneshot::Sender<PiDecision>>::new()));
        let (changes, _) = watch::channel(0u64);
        let pi_approver = approver_with_journal(state.clone(), decisions.clone(), changes.clone(), journal);
        // Hub's write tools park in the same `pendingActions` seat as Codex's own asks.
        if let Some(run) = &process.hub_mcp {
            run.gate.bind(pi_approver.clone());
        }
        let approver: codex::Approver = Arc::new(move |ask: codex::ApprovalAsk| {
            let pi_approver = pi_approver.clone();
            Box::pin(async move {
                pi_approver(PiApprovalRequest { tool: ask.kind.tool().into(), summary: ask.summary, detail: ask.detail })
                    .await
                    .approved
            })
        });
        let observe: codex::Observer = {
            let (state, stderr, changes) = (state.clone(), process.stderr.clone(), changes.clone());
            Arc::new(move |event| {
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
        let (cancel_sender, cancel) = watch::channel(false);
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
            let hub_mcp = process.hub_mcp;
            let result = codex::drive(process.client, process.incoming, config, approver, observe, cancel).await;
            if let Some(child) = child.as_mut() {
                crate::dev_cli::terminate_process_tree(child).await;
            }
            // The tool server lives exactly as long as the run.
            drop(hub_mcp);
            service.codex_cancels.lock().unwrap().remove(&task_id);
            if matches!(result, Ok(codex::Finish::Cancelled)) {
                // `cancel` owns the terminal transition.
                return;
            }
            if let Err(error) = &result {
                diagnostic(&stderr, &error.to_string());
            }
            let mut snapshot = {
                let mut state = task_state.lock().unwrap();
                state.ended_at_ms = Some(now_ms());
                clear_transient(&mut state);
                let (status, error) = match result {
                    Ok(codex::Finish::Completed) => ("done", None),
                    Ok(codex::Finish::Interrupted) => ("failed", Some("codex_turn_interrupted".to_owned())),
                    Ok(codex::Finish::Failed(message)) => {
                        diagnostic(&stderr, &message);
                        ("failed", Some("codex_turn_failed".to_owned()))
                    }
                    Ok(codex::Finish::Cancelled) => ("cancelled", None),
                    Err(error) => ("failed", Some(error.code.to_owned())),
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

/// The picker row for Codex: whether it can be chosen and why not. Display data only; a start
/// runs the gate again.
pub(crate) fn engine_row(result: Result<codex::Located, codex::Unavailable>) -> serde_json::Value {
    const NOTE: &str = "コマンドの実行とファイルの変更は、1件ずつ確認します。作業フォルダの中だけで動きます。";
    match result {
        Ok(located) => serde_json::json!({
            "id": "codex", "label": "Codex", "available": true, "version": located.version,
            "reason": null, "detail": null, "note": NOTE,
        }),
        Err(why) => serde_json::json!({
            "id": "codex", "label": "Codex", "available": false, "version": null,
            "reason": why.code, "detail": why.detail, "note": NOTE,
        }),
    }
}

#[tauri::command]
pub async fn pi_work_codex_engine(window: tauri::Webview) -> Result<serde_json::Value, String> {
    native_pi(&window)?;
    let result = tokio::task::spawn_blocking(codex::availability).await.map_err(|_| "codex_unavailable".to_owned())?;
    Ok(engine_row(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_app_server::tests::{pair, Server};
    use serde_json::json;

    fn config() -> codex::DriveConfig {
        let mut config = codex::DriveConfig::new("C:/work".into(), "do it".into());
        config.approval_timeout = Duration::from_secs(30);
        config.request_timeout = Duration::from_secs(5);
        config.interrupt_grace = Duration::from_secs(2);
        config
    }

    fn workspace() -> PathBuf {
        let path = std::env::temp_dir().join(format!("hub-codex-run-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        path.canonicalize().unwrap()
    }

    async fn start(service: &PiWorkService, leases: &Arc<tokio::sync::Mutex<DevRuns>>) -> (PiRunState, Server, PathBuf) {
        let (client, incoming, mut server) = pair();
        let root = workspace();
        let process = Process { client, incoming, child: None, stderr: Arc::default(), hub_mcp: None };
        let started = service.begin_codex(root.clone(), "do it".into(), leases, process, config()).await.unwrap();
        server.good_handshake().await;
        (started, server, root)
    }

    async fn pending(service: &PiWorkService, id: &str) -> PiPendingAction {
        for _ in 0..400 {
            if let Some(action) = service.status(id).and_then(|state| state.pending_actions.into_iter().next()) {
                return action;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending action appeared");
    }

    async fn finished(service: &PiWorkService, id: &str) -> PiRunState {
        for _ in 0..400 {
            if let Some(state) = service.status(id).filter(|state| state.status != "running") {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("run did not finish");
    }

    fn lease_is_free(leases: &Arc<tokio::sync::Mutex<DevRuns>>, root: &Path) -> bool {
        let mut leases = leases.try_lock().unwrap();
        let probe = uuid::Uuid::new_v4().to_string();
        let free = leases.reserve_work(root, &probe).is_ok();
        leases.release_work(root, &probe);
        free
    }

    #[tokio::test]
    async fn an_approval_parks_in_pending_actions_is_decided_by_the_window_and_the_run_completes() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root) = start(&service, &leases).await;
        assert_eq!(started.engine, WorkEngine::Codex);
        assert!(!started.continuation.available, "no resume for Codex in this first step");
        server.command_approval(21).await;
        let action = pending(&service, &started.id).await;
        assert_eq!(action.tool, "codex_command");
        assert!(action.summary.contains("cargo build"), "{}", action.summary);
        // The same seat as Pi: nothing is answered until pi_work_decide.
        service.decide_from_window(&started.id, &action.id, true, None).unwrap();
        let answer = server.next().await;
        assert_eq!((answer["id"].clone(), answer["result"].clone()), (json!(21), json!({"decision": "accept"})));
        server.send(json!({"method": "item/agentMessage/delta", "params": {"threadId": "thread-1", "turnId": "turn-1", "itemId": "m", "delta": "partial"}})).await;
        server.send(json!({"method": "item/completed", "params": {"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1, "item": {"type": "agentMessage", "id": "m", "text": "all done"}}})).await;
        server.complete("completed").await;
        let done = finished(&service, &started.id).await;
        assert_eq!(done.status, "done");
        assert_eq!(done.final_output, "all done");
        assert!(done.pending_actions.is_empty() && done.partial_output.is_empty());
        assert_eq!(done.outcome.as_ref().map(|outcome| outcome.ok), Some(true));
        assert!(lease_is_free(&leases, &root));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_refusal_in_the_window_answers_decline() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root) = start(&service, &leases).await;
        server.command_approval(8).await;
        let action = pending(&service, &started.id).await;
        service.decide_from_window(&started.id, &action.id, false, None).unwrap();
        assert_eq!(server.next().await["result"], json!({"decision": "decline"}));
        server.complete("completed").await;
        assert_eq!(finished(&service, &started.id).await.status, "done");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn cancel_declines_the_approval_interrupts_the_turn_and_marks_the_run_cancelled() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root) = start(&service, &leases).await;
        server.command_approval(30).await;
        pending(&service, &started.id).await;
        let cancelling = {
            let (service, leases, id) = (service.clone(), leases.clone(), started.id.clone());
            tokio::spawn(async move { service.cancel(&id, &leases).await })
        };
        let answer = server.next().await;
        assert_eq!((answer["id"].clone(), answer["result"].clone()), (json!(30), json!({"decision": "decline"})));
        let interrupt = server.next().await;
        assert_eq!(interrupt["method"], "turn/interrupt");
        server.send(json!({"id": interrupt["id"], "result": {}})).await;
        let state = cancelling.await.unwrap().unwrap();
        assert_eq!(state.status, "cancelled");
        assert!(state.pending_actions.is_empty());
        assert!(lease_is_free(&leases, &root));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_malformed_line_fails_the_run_closed() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root) = start(&service, &leases).await;
        server.command_approval(40).await;
        pending(&service, &started.id).await;
        server.raw("{broken\n").await;
        assert_eq!(server.next().await["result"], json!({"decision": "decline"}));
        let state = finished(&service, &started.id).await;
        assert_eq!(state.status, "failed");
        assert_eq!(state.outcome.and_then(|outcome| outcome.error).as_deref(), Some("codex_malformed_message"));
        assert!(state.pending_actions.is_empty());
        assert!(lease_is_free(&leases, &root));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn the_process_ending_fails_the_run_and_a_late_decision_is_refused() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root) = start(&service, &leases).await;
        server.command_approval(50).await;
        let action = pending(&service, &started.id).await;
        drop(server);
        let state = finished(&service, &started.id).await;
        assert_eq!(state.status, "failed");
        assert_eq!(state.outcome.and_then(|outcome| outcome.error).as_deref(), Some("codex_process_exited"));
        assert_eq!(service.decide(&started.id, &action.id, true, None).unwrap_err(), "pi_action_not_found");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn codex_never_resumes_and_never_starts_from_the_paired_panel() {
        assert_eq!(validate_engine(WorkEngine::Codex, Some("saved")).unwrap_err(), "codex_resume_unavailable");
        assert!(validate_engine(WorkEngine::Codex, None).is_ok());
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let error = launch(&service, &leases, workspace(), "x", None, None, false, false, false, None, WorkEngine::Codex, None, Vec::new(), None)
            .await
            .unwrap_err();
        assert_eq!(error, "codex_native_only");
    }

    #[test]
    fn the_engine_row_says_why_codex_cannot_be_chosen() {
        let missing = engine_row(Err(codex::Unavailable { code: "codex_not_installed", detail: "x".into() }));
        assert_eq!((missing["id"].clone(), missing["available"].clone(), missing["reason"].clone()), (json!("codex"), json!(false), json!("codex_not_installed")));
        let ready = engine_row(Ok(codex::Located { program: "codex".into(), prefix: Vec::new(), version: "0.155.1".into() }));
        assert_eq!((ready["available"].clone(), ready["version"].clone()), (json!(true), json!("0.155.1")));
    }

    // ---- Hub tools (hub_mcp) on a Codex run --------------------------------

    use crate::hub_mcp::{BoxFut, HubFetcher, HubMcpConfig};

    #[derive(Default)]
    struct FakeHub {
        posts: Mutex<Vec<String>>,
    }
    impl HubFetcher for FakeHub {
        fn resource<'a>(&'a self, _: &'a str, _: &'a str, _: Option<&'a str>) -> BoxFut<'a, Result<serde_json::Value, String>> {
            Box::pin(async { Ok(json!({"items": []})) })
        }
        fn detail<'a>(&'a self, _: &'a str, _: &'a [String]) -> BoxFut<'a, Result<serde_json::Value, String>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn create_post<'a>(&'a self, text: &'a str, _: &'a str) -> BoxFut<'a, Result<serde_json::Value, String>> {
            self.posts.lock().unwrap().push(text.to_owned());
            Box::pin(async { Ok(json!({"id": "new1"})) })
        }
    }

    async fn start_with_hub(
        service: &PiWorkService,
        leases: &Arc<tokio::sync::Mutex<DevRuns>>,
        gate_timeout: Duration,
    ) -> (PiRunState, Server, PathBuf, Arc<FakeHub>, String, String) {
        let hub = Arc::new(FakeHub::default());
        let gate = Arc::new(PendingActionsGate::unbound());
        let handle = HubMcpServer::start_with(hub.clone(), gate.clone(), HubMcpConfig { gate_timeout, ..Default::default() }).await.unwrap();
        let (url, token) = (handle.url().to_owned(), handle.token().to_owned());
        let (client, incoming, mut server) = pair();
        let root = workspace();
        let process = Process { client, incoming, child: None, stderr: Arc::default(), hub_mcp: Some(HubMcpRun { handle, gate }) };
        let started = service.begin_codex(root.clone(), "do it".into(), leases, process, config()).await.unwrap();
        server.good_handshake().await;
        (started, server, root, hub, url, token)
    }

    fn post_call(url: String, token: String, text: &str) -> tokio::task::JoinHandle<Option<serde_json::Value>> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "hub_create_post", "arguments": {"text": text}}});
        tokio::spawn(async move {
            let reply = reqwest::Client::new().post(url).bearer_auth(token).json(&body).send().await.ok()?;
            reply.json::<serde_json::Value>().await.ok()
        })
    }

    #[tokio::test]
    async fn an_approved_hub_post_runs_the_tool_after_the_window_says_yes() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root, hub, url, token) = start_with_hub(&service, &leases, Duration::from_secs(20)).await;
        let call = post_call(url, token, "hello hub");
        let action = pending(&service, &started.id).await;
        assert_eq!(action.tool, "hub_create_post");
        assert!(action.summary.contains("hello hub"), "{}", action.summary);
        assert!(hub.posts.lock().unwrap().is_empty(), "nothing is posted before the answer");
        service.decide_from_window(&started.id, &action.id, true, None).unwrap();
        let reply = call.await.unwrap().unwrap();
        assert_eq!(reply["result"]["isError"], json!(false), "{reply}");
        assert_eq!(*hub.posts.lock().unwrap(), vec!["hello hub".to_owned()]);
        server.complete("completed").await;
        assert_eq!(finished(&service, &started.id).await.status, "done");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_declined_hub_post_is_a_tool_error_and_never_reaches_hub() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root, hub, url, token) = start_with_hub(&service, &leases, Duration::from_secs(20)).await;
        let call = post_call(url, token, "no thanks");
        let action = pending(&service, &started.id).await;
        service.decide_from_window(&started.id, &action.id, false, None).unwrap();
        let reply = call.await.unwrap().unwrap();
        assert_eq!(reply["result"]["isError"], json!(true), "{reply}");
        assert!(hub.posts.lock().unwrap().is_empty());
        server.complete("completed").await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn an_unanswered_hub_post_times_out_as_a_refusal_and_leaves_no_pending_action() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root, hub, url, token) = start_with_hub(&service, &leases, Duration::from_millis(250)).await;
        let call = post_call(url, token, "too slow");
        pending(&service, &started.id).await;
        let reply = call.await.unwrap().unwrap();
        assert_eq!(reply["result"]["isError"], json!(true), "{reply}");
        assert!(hub.posts.lock().unwrap().is_empty());
        assert!(service.status(&started.id).unwrap().pending_actions.is_empty());
        server.complete("completed").await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn cancelling_the_run_refuses_a_waiting_hub_post() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root, hub, url, token) = start_with_hub(&service, &leases, Duration::from_secs(20)).await;
        let call = post_call(url, token, "cancel me");
        pending(&service, &started.id).await;
        let cancelling = {
            let (service, leases, id) = (service.clone(), leases.clone(), started.id.clone());
            tokio::spawn(async move { service.cancel(&id, &leases).await })
        };
        let interrupt = server.next().await;
        assert_eq!(interrupt["method"], "turn/interrupt");
        server.send(json!({"id": interrupt["id"], "result": {}})).await;
        assert_eq!(cancelling.await.unwrap().unwrap().status, "cancelled");
        // Either a refusal comes back or the server is already gone; the post never happens.
        if let Some(reply) = call.await.unwrap() {
            assert_eq!(reply["result"]["isError"], json!(true), "{reply}");
        }
        assert!(hub.posts.lock().unwrap().is_empty());
        assert!(service.status(&started.id).unwrap().pending_actions.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn the_run_ending_closes_the_tool_server() {
        let (service, leases) = (PiWorkService::default(), Arc::new(tokio::sync::Mutex::new(DevRuns::default())));
        let (started, mut server, root, _hub, url, token) = start_with_hub(&service, &leases, Duration::from_secs(20)).await;
        server.complete("completed").await;
        assert_eq!(finished(&service, &started.id).await.status, "done");
        let mut closed = false;
        for _ in 0..100 {
            let attempt = reqwest::Client::new().post(&url).bearer_auth(&token).json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).send().await;
            if attempt.is_err() {
                closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(closed, "the per-run server must be dropped with the run");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn codex_receives_the_hub_url_in_arguments_and_the_token_only_through_the_environment() {
        let secret = "0123456789abcdef-secret-token";
        let args = hub_mcp_args("http://127.0.0.1:4242/mcp");
        assert!(args.iter().any(|arg| arg == "mcp_servers.hub.url=\"http://127.0.0.1:4242/mcp\""), "{args:?}");
        assert!(args.iter().any(|arg| arg == "mcp_servers.hub.bearer_token_env_var=\"HUB_MCP_TOKEN\""), "{args:?}");
        let located = codex::Located { program: "codex".into(), prefix: Vec::new(), version: "0.155.1".into() };
        let (_, full) = codex::command_line_with(&located, &args).unwrap();
        assert!(full.iter().any(|arg| arg.contains("127.0.0.1:4242")));
        assert!(!full.iter().any(|arg| arg.contains(secret) || arg.to_ascii_lowercase().contains("bearer ")), "{full:?}");
    }

    #[tokio::test]
    async fn a_live_server_token_never_appears_in_the_launch_arguments() {
        let handle = HubMcpServer::start(Arc::new(FakeHub::default()), Arc::new(PendingActionsGate::unbound())).await.unwrap();
        let args = hub_mcp_args(handle.url());
        assert!(args.iter().all(|arg| !arg.contains(handle.token())));
        assert!(!format!("{handle:?}").contains(handle.token()));
    }

    #[test]
    fn hub_tools_are_offered_only_to_an_enrolled_desktop() {
        assert!(account_allows_hub_tools("registered"));
        for state in ["signed_out", "pending", "", "unknown"] {
            assert!(!account_allows_hub_tools(state), "{state}");
        }
    }
}
