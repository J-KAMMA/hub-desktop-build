use super::*;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

fn workspace() -> PathBuf {
    let path = std::env::temp_dir().join(format!("hub-claude-run-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path).unwrap();
    path.canonicalize().unwrap()
}

fn leases() -> Arc<tokio::sync::Mutex<DevRuns>> {
    Arc::new(tokio::sync::Mutex::new(DevRuns::default()))
}

fn lease_is_free(leases: &Arc<tokio::sync::Mutex<DevRuns>>, root: &Path) -> bool {
    let mut leases = leases.try_lock().unwrap();
    let probe = uuid::Uuid::new_v4().to_string();
    let free = leases.reserve_work(root, &probe).is_ok();
    leases.release_work(root, &probe);
    free
}

async fn pending(service: &PiWorkService, id: &str) -> PiPendingAction {
    for _ in 0..600 {
        if let Some(action) = service.status(id).and_then(|state| state.pending_actions.into_iter().next()) {
            return action;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no pending action appeared");
}

async fn finished(service: &PiWorkService, id: &str) -> PiRunState {
    for _ in 0..1000 {
        if let Some(state) = service.status(id).filter(|state| state.status != "running") {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("run did not finish");
}

// ---- pure parts ----------------------------------------------------------

#[test]
fn the_version_is_the_first_token_and_must_be_three_numbers() {
    assert_eq!(parse_version("2.1.322 (Claude Code)\n").as_deref(), Some("2.1.322"));
    assert_eq!(parse_version("2.1").as_deref(), None);
    assert_eq!(parse_version("<b>x</b>").as_deref(), None);
    assert_eq!(parse_version("").as_deref(), None);
}

#[test]
fn the_model_is_always_one_of_three_aliases_and_sonnet_by_default() {
    assert_eq!(model_alias(Some("opus")), "opus");
    assert_eq!(model_alias(Some(" Haiku ")), "haiku");
    assert_eq!(model_alias(Some("sonnet")), "sonnet");
    assert_eq!(model_alias(Some("cli:claude/opus")), "opus");
    for other in [None, Some(""), Some("ollama/llama3"), Some("byok:x/gpt-5"), Some("--dangerously-skip-permissions"), Some("claude-opus-9-9")] {
        assert_eq!(model_alias(other), "sonnet", "{other:?}");
    }
}

#[test]
fn session_ids_cannot_be_read_as_flags() {
    assert!(valid_session_id("11111111-2222-3333-4444-555555555555"));
    for bad in ["", "-x", "--resume", "a b", "a;b", "../x", &"a".repeat(81)] {
        assert!(!valid_session_id(bad), "{bad}");
    }
}

#[test]
fn the_command_line_is_fixed_and_carries_no_permission_bypass() {
    let args = run_args("opus", None, "{\"mcpServers\":{}}", "mcp__hubperm__approve");
    let pair = |flag: &str| args.iter().position(|arg| arg == flag).map(|index| args[index + 1].clone());
    assert_eq!(args[0], "-p");
    assert_eq!(pair("--input-format").as_deref(), Some("stream-json"));
    assert_eq!(pair("--output-format").as_deref(), Some("stream-json"));
    assert!(args.contains(&"--verbose".to_owned()));
    assert_eq!(pair("--model").as_deref(), Some("opus"));
    assert_eq!(pair("--disallowedTools").as_deref(), Some("Task,Agent,WebFetch,WebSearch"));
    assert_eq!(pair("--permission-mode").as_deref(), Some("default"));
    assert_eq!(pair("--permission-prompt-tool").as_deref(), Some("mcp__hubperm__approve"));
    assert_eq!(pair("--mcp-config").as_deref(), Some("{\"mcpServers\":{}}"));
    assert!(args.contains(&"--strict-mcp-config".to_owned()));
    assert_eq!(pair("--setting-sources").as_deref(), Some(""), "no user, project or local settings can answer for Hub");
    for forbidden in ["--dangerously-skip-permissions", "--allow-dangerously-skip-permissions", "--allowedTools", "--allowed-tools", "--add-dir", "--resume"] {
        assert!(!args.contains(&forbidden.to_owned()), "{forbidden}");
    }
    let resumed = run_args("sonnet", Some("11111111-2222-3333-4444-555555555555"), "{}", "t");
    assert_eq!(resumed[resumed.len() - 2..], ["--resume".to_owned(), "11111111-2222-3333-4444-555555555555".to_owned()]);
}

#[test]
fn the_child_never_inherits_a_key_and_gets_only_its_own_permission_token() {
    let located = Located { program: "claude".into(), prefix: Vec::new(), version: "2.1.322".into() };
    let command = build_command(&located, &std::env::temp_dir(), &["-p".to_owned()], "tok");
    let envs: HashMap<String, Option<String>> = command
        .as_std()
        .get_envs()
        .map(|(key, value)| (key.to_string_lossy().into_owned(), value.map(|value| value.to_string_lossy().into_owned())))
        .collect();
    for name in SCRUBBED_ENV {
        assert_eq!(envs.get(name), Some(&None), "{name} must be removed from the child");
    }
    for name in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"] {
        assert!(SCRUBBED_ENV.contains(&name));
    }
    assert_eq!(envs.get(permission::TOKEN_ENV), Some(&Some("tok".to_owned())));
}

#[test]
fn stream_json_lines_become_the_events_the_transcript_already_shows() {
    let init = parse_line(r#"{"type":"system","subtype":"init","session_id":"11111111-2222-3333-4444-555555555555","model":"sonnet"}"#).unwrap();
    assert_eq!(init, vec![Message::Event(Event::Session("11111111-2222-3333-4444-555555555555".into()))]);
    let assistant = parse_line(
        &json!({"type": "assistant", "message": {"content": [
            {"type": "thinking", "thinking": "private"},
            {"type": "text", "text": "読みます"},
            {"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "cargo test"}},
            {"type": "tool_use", "id": "tu2", "name": "Edit", "input": {"file_path": "src/a.rs", "old_string": "a", "new_string": "b"}},
        ]}})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        assistant,
        vec![
            Message::Event(Event::Text("読みます".into())),
            Message::Event(Event::ToolStarted { id: "tu1".into(), tool: "Bash".into(), detail: "cargo test".into() }),
            Message::Event(Event::ToolStarted { id: "tu2".into(), tool: "Edit".into(), detail: "src/a.rs".into() }),
        ]
    );
    let results = parse_line(
        &json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "tu1", "content": "ok"},
            {"type": "tool_result", "tool_use_id": "tu2", "is_error": true, "content": [{"type": "text", "text": "denied"}]},
        ]}})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        results,
        vec![
            Message::Event(Event::ToolDone { id: "tu1".into(), ok: true, preview: Some("ok".into()) }),
            Message::Event(Event::ToolDone { id: "tu2".into(), ok: false, preview: Some("denied".into()) }),
        ]
    );
    let done = parse_line(
        &json!({"type": "result", "subtype": "success", "is_error": false, "result": "終わりました", "session_id": "abc-1", "num_turns": 3,
            "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 7, "cache_creation_input_tokens": 2}})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        done,
        vec![
            Message::Event(Event::Session("abc-1".into())),
            Message::Event(Event::Usage { requests: 3, input: 10, output: 5, cached: 7, written: 2 }),
            Message::Done(Outcome { ok: true, text: "終わりました".into(), error: None }),
        ]
    );
    let failed = parse_line(r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"boom"}"#).unwrap();
    assert_eq!(failed, vec![Message::Done(Outcome { ok: false, text: "boom".into(), error: Some("boom".into()) })]);
    assert_eq!(parse_line(r#"{"type":"rate_limit_event"}"#).unwrap(), Vec::new());
    assert!(parse_line("{broken").is_none());
    assert!(parse_line("[1,2]").is_none());
    // A session id that could be read as a flag is never kept.
    assert_eq!(parse_line(r#"{"type":"system","subtype":"init","session_id":"--evil"}"#).unwrap(), Vec::new());
}

#[test]
fn a_login_failure_is_reported_as_one() {
    assert_eq!(failure_code("Invalid API key · Please run /login"), "claude_not_logged_in");
    assert_eq!(failure_code("Not logged in"), "claude_not_logged_in");
    assert_eq!(failure_code("boom"), "claude_turn_failed");
}

#[test]
fn the_engine_row_says_why_claude_cannot_be_chosen() {
    let missing = engine_row(Err(unavailable("claude_not_installed", "x")));
    assert_eq!((missing["id"].clone(), missing["available"].clone(), missing["reason"].clone()), (json!("claude"), json!(false), json!("claude_not_installed")));
    let ready = engine_row(Ok(Located { program: "claude".into(), prefix: Vec::new(), version: "2.1.322".into() }));
    assert_eq!((ready["available"].clone(), ready["version"].clone(), ready["note"].clone()), (json!(true), json!("2.1.322"), json!(NOTE)));
}

// ---- the driver ----------------------------------------------------------

fn collector() -> (Observer, Arc<Mutex<Vec<Event>>>) {
    let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
    let log = seen.clone();
    (Arc::new(move |event| log.lock().unwrap().push(event)), seen)
}

#[tokio::test]
async fn the_driver_sends_the_prompt_and_stops_at_the_result() {
    let (hub_stdout, mut fake_out) = tokio::io::duplex(1 << 16);
    let (fake_in, hub_stdin) = tokio::io::duplex(1 << 16);
    let (observe, seen) = collector();
    let (_stop, cancel) = watch::channel(false);
    let driver = tokio::spawn(async move { drive(hub_stdout, hub_stdin, "直して", &observe, cancel).await });
    let mut prompt = String::new();
    BufReader::new(fake_in).read_line(&mut prompt).await.unwrap();
    let sent: Value = serde_json::from_str(&prompt).unwrap();
    assert_eq!((sent["type"].clone(), sent["message"]["role"].clone(), sent["message"]["content"][0]["text"].clone()), (json!("user"), json!("user"), json!("直して")));
    fake_out.write_all(b"\n{not json}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n").await.unwrap();
    fake_out.write_all(br#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"s-1"}"#).await.unwrap();
    fake_out.write_all(b"\n").await.unwrap();
    assert_eq!(driver.await.unwrap(), Ok(Finish::Completed));
    let seen = seen.lock().unwrap();
    assert!(seen.contains(&Event::Error("claude_unreadable_line".into())));
    assert!(seen.contains(&Event::Text("hi".into())) && seen.contains(&Event::Text("done".into())));
}

#[tokio::test]
async fn the_driver_ends_on_exit_cancel_overlong_lines_and_failed_results() {
    for (lines, expected) in [
        (Vec::<u8>::new(), Err("claude_process_exited")),
        (br#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"too many turns"}"#.to_vec(), Ok(Finish::Failed("too many turns".into()))),
    ] {
        let (hub_stdout, mut fake_out) = tokio::io::duplex(1 << 16);
        let (_fake_in, hub_stdin) = tokio::io::duplex(1 << 16);
        let (observe, _seen) = collector();
        let (_stop, cancel) = watch::channel(false);
        let driver = tokio::spawn(async move { drive(hub_stdout, hub_stdin, "x", &observe, cancel).await });
        fake_out.write_all(&lines).await.unwrap();
        fake_out.write_all(b"\n").await.unwrap();
        drop(fake_out);
        assert_eq!(driver.await.unwrap(), expected);
    }
    let (hub_stdout, _fake_out) = tokio::io::duplex(1 << 16);
    let (_fake_in, hub_stdin) = tokio::io::duplex(1 << 16);
    let (observe, _seen) = collector();
    let (stop, cancel) = watch::channel(false);
    let driver = tokio::spawn(async move { drive(hub_stdout, hub_stdin, "x", &observe, cancel).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    stop.send(true).unwrap();
    assert_eq!(driver.await.unwrap(), Ok(Finish::Cancelled));
    let (hub_stdout, mut fake_out) = tokio::io::duplex(1 << 16);
    let (_fake_in, hub_stdin) = tokio::io::duplex(1 << 16);
    let (observe, _seen) = collector();
    let (_stop, cancel) = watch::channel(false);
    let driver = tokio::spawn(async move { drive(hub_stdout, hub_stdin, "x", &observe, cancel).await });
    let filler = vec![b'a'; 1 << 16];
    tokio::spawn(async move {
        for _ in 0..(MAX_LINE_BYTES / filler.len() + 2) {
            if fake_out.write_all(&filler).await.is_err() {
                break;
            }
        }
    });
    assert_eq!(driver.await.unwrap(), Err("claude_message_too_long"));
}

// ---- a run with a scripted Claude and the real permission server ----------

struct Fake {
    lines: DuplexStream,
    url: String,
    token: String,
}

impl Fake {
    async fn say(&mut self, value: Value) {
        self.lines.write_all(format!("{value}\n").as_bytes()).await.unwrap();
    }

    /// What Claude Code does for a call that would prompt: ask the permission tool, wait for the verdict.
    fn approve(&self, tool: &str, input: Value) -> tokio::task::JoinHandle<Value> {
        let (url, token, tool) = (self.url.clone(), self.token.clone(), tool.to_owned());
        tokio::spawn(async move {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let reply: Value = client
                .post(&url)
                .bearer_auth(token)
                .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "approve", "arguments": {"tool_name": tool, "input": input, "tool_use_id": "t"}}}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        })
    }
}

async fn start(service: &PiWorkService, leases: &Arc<tokio::sync::Mutex<DevRuns>>) -> (PiRunState, Fake, PathBuf) {
    let (hub_stdout, fake_out) = tokio::io::duplex(1 << 20);
    let (_fake_in, hub_stdin) = tokio::io::duplex(1 << 20);
    let root = workspace();
    let endpoint: Arc<Mutex<Option<(String, String)>>> = Arc::default();
    let share = endpoint.clone();
    let started = service
        .begin_claude(root.clone(), "do it".into(), None, "sonnet", leases, move |policy| async move {
            let server = permission::PermissionServer::start(policy).await?;
            *share.lock().unwrap() = Some((server.url().to_owned(), server.token().to_owned()));
            Ok(Process { stdout: Box::new(hub_stdout), stdin: Box::new(hub_stdin), child: None, stderr: Arc::default(), permission: Some(server) })
        })
        .await
        .unwrap();
    let (url, token) = endpoint.lock().unwrap().clone().unwrap();
    // Keep the stdin peer alive for the run's length.
    std::mem::forget(_fake_in);
    (started, Fake { lines: fake_out, url, token }, root)
}

fn result_line(text: &str) -> Value {
    json!({"type": "result", "subtype": "success", "is_error": false, "result": text, "session_id": "11111111-2222-3333-4444-555555555555", "num_turns": 2,
        "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 1}})
}

#[tokio::test]
async fn commands_and_file_changes_each_wait_for_one_decision_and_the_run_completes() {
    let (service, leases) = (PiWorkService::default(), leases());
    let (started, mut fake, root) = start(&service, &leases).await;
    assert_eq!(started.engine, WorkEngine::Claude);
    assert_eq!(started.model, "claude/sonnet");
    assert!(!started.allow_write && !started.allow_exec && !started.allow_http);
    fake.say(json!({"type": "system", "subtype": "init", "session_id": "11111111-2222-3333-4444-555555555555"})).await;
    fake.say(json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "cargo build"}}]}})).await;
    let command = fake.approve("Bash", json!({"command": "cargo build"}));
    let action = pending(&service, &started.id).await;
    assert_eq!(action.tool, "claude_command");
    assert!(action.summary.contains("cargo build"), "{}", action.summary);
    // Nothing runs until the window decides.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!command.is_finished());
    service.decide_from_window(&started.id, &action.id, true, None).unwrap();
    assert_eq!(command.await.unwrap()["behavior"], "allow");
    fake.say(json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "tu1", "content": "Finished"}]}})).await;
    // A second call is a second ask: the first yes does not carry over.
    fake.say(json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "tu2", "name": "Write", "input": {"file_path": "notes.txt", "content": "x"}}]}})).await;
    let write = fake.approve("Write", json!({"file_path": "notes.txt", "content": "x"}));
    let action = pending(&service, &started.id).await;
    assert_eq!(action.tool, "claude_file_change");
    assert!(action.detail["text"].as_str().unwrap().contains("+ x"));
    service.decide_from_window(&started.id, &action.id, false, None).unwrap();
    let verdict = write.await.unwrap();
    assert_eq!(verdict["behavior"], "deny");
    fake.say(json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "tu2", "is_error": true, "content": "denied"}]}})).await;
    fake.say(result_line("all done")).await;
    let done = finished(&service, &started.id).await;
    assert_eq!(done.status, "done");
    assert_eq!(done.final_output, "all done");
    assert_eq!(done.outcome.as_ref().map(|outcome| outcome.ok), Some(true));
    assert!(done.pending_actions.is_empty() && done.partial_output.is_empty());
    let calls: Vec<(String, Option<bool>)> = done.tool_calls.iter().map(|call| (call.name.clone(), call.ok)).collect();
    assert_eq!(calls, vec![("claude_command".to_owned(), Some(true)), ("claude_file_change".to_owned(), Some(false))]);
    assert_eq!((done.usage.requests, done.usage.input, done.usage.output, done.usage.cache_read, done.usage.cache_write), (2, 10, 5, 3, 1));
    assert!(done.continuation.available, "the session id is held, so the run can be resumed");
    assert!(lease_is_free(&leases, &root));
    // The held session resumes only in the same folder and only by a valid id.
    assert_eq!(service.claude_session_for(&started.id, &root).as_deref(), Some("11111111-2222-3333-4444-555555555555"));
    assert!(service.claude_session_for(&started.id, &std::env::temp_dir()).is_none());
    assert!(service.claude_session_for("unknown", &root).is_none());
    assert!(!std::fs::exists(root.join("notes.txt")).unwrap(), "a denied write never happened");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_change_outside_the_workspace_is_denied_without_asking_and_reads_need_no_ask() {
    let (service, leases) = (PiWorkService::default(), leases());
    let (started, mut fake, root) = start(&service, &leases).await;
    let outside = std::env::temp_dir().join("hub-claude-elsewhere.txt");
    for tool in ["Write", "Edit"] {
        let verdict = fake.approve(tool, json!({"file_path": outside.to_string_lossy(), "content": "x", "old_string": "a", "new_string": "b"})).await.unwrap();
        assert_eq!(verdict["behavior"], "deny", "{tool}");
    }
    assert_eq!(fake.approve("Read", json!({"file_path": "a.txt"})).await.unwrap()["behavior"], "allow");
    assert_eq!(fake.approve("WebFetch", json!({"url": "https://example.com"})).await.unwrap()["behavior"], "deny");
    assert!(service.status(&started.id).unwrap().pending_actions.is_empty(), "none of these bothered the user");
    fake.say(result_line("ok")).await;
    assert_eq!(finished(&service, &started.id).await.status, "done");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn cancel_denies_the_open_ask_and_marks_the_run_cancelled() {
    let (service, leases) = (PiWorkService::default(), leases());
    let (started, fake, root) = start(&service, &leases).await;
    let command = fake.approve("Bash", json!({"command": "rm -rf build"}));
    pending(&service, &started.id).await;
    let cancelling = {
        let (service, leases, id) = (service.clone(), leases.clone(), started.id.clone());
        tokio::spawn(async move { service.cancel(&id, &leases).await })
    };
    assert_eq!(command.await.unwrap()["behavior"], "deny");
    let state = cancelling.await.unwrap().unwrap();
    assert_eq!(state.status, "cancelled");
    assert!(state.pending_actions.is_empty());
    assert!(lease_is_free(&leases, &root));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn the_process_ending_fails_the_run_and_a_late_decision_is_refused() {
    let (service, leases) = (PiWorkService::default(), leases());
    let (started, fake, root) = start(&service, &leases).await;
    let command = fake.approve("Bash", json!({"command": "ls"}));
    let action = pending(&service, &started.id).await;
    drop(fake.lines);
    let state = finished(&service, &started.id).await;
    assert_eq!(state.status, "failed");
    assert_eq!(state.outcome.and_then(|outcome| outcome.error).as_deref(), Some("claude_process_exited"));
    assert!(state.pending_actions.is_empty());
    assert_eq!(service.decide(&started.id, &action.id, true, None).unwrap_err(), "pi_action_not_found");
    // The server is gone with the run, so the ask can no longer be answered yes.
    let verdict = tokio::time::timeout(Duration::from_secs(5), command).await;
    assert!(verdict.map(|joined| joined.map(|value| value["behavior"] != "allow").unwrap_or(true)).unwrap_or(true));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_result_that_says_the_login_is_gone_is_reported_as_that() {
    let (service, leases) = (PiWorkService::default(), leases());
    let (started, mut fake, root) = start(&service, &leases).await;
    fake.say(json!({"type": "result", "subtype": "success", "is_error": true, "result": "Invalid API key · Please run /login"})).await;
    let state = finished(&service, &started.id).await;
    assert_eq!(state.status, "failed");
    assert_eq!(state.outcome.and_then(|outcome| outcome.error).as_deref(), Some("claude_not_logged_in"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn claude_never_starts_from_the_paired_panel_and_resume_needs_a_held_session() {
    let (service, leases) = (PiWorkService::default(), leases());
    let error = launch(&service, &leases, workspace(), "x", None, None, false, false, false, None, WorkEngine::Claude, None, Vec::new(), None).await.unwrap_err();
    assert_eq!(error, "claude_native_only");
    assert!(validate_engine(WorkEngine::Claude, Some("saved")).is_ok());
    let located = Located { program: "hub-nonexistent-claude".into(), prefix: Vec::new(), version: "2.1.322".into() };
    let root = workspace();
    let error = service.start_claude_located(located, root.clone(), "x", None, Some("never-held"), &leases).await.unwrap_err();
    assert_eq!(error, "claude_resume_unavailable");
    assert!(lease_is_free(&leases, &root));
    let _ = std::fs::remove_dir_all(root);
}

// ---- a scripted `claude` executable --------------------------------------

const FAKE_CLAUDE: &str = r#"
const fs = require('fs'), path = require('path');
const args = process.argv.slice(2);
if (args[0] === '--version') {
  console.log(fs.existsSync(path.join(__dirname, 'garbage.txt')) ? 'garbage' : '2.1.322 (Claude Code)');
  process.exit(fs.existsSync(path.join(__dirname, 'crash.txt')) ? 1 : 0);
}
if (args[0] === 'auth') {
  const mode = fs.readFileSync(path.join(__dirname, 'auth.txt'), 'utf8').trim();
  if (mode === 'in') console.log(JSON.stringify({ loggedIn: true, authMethod: 'claude.ai' }));
  else if (mode === 'out') { console.log(JSON.stringify({ loggedIn: false })); process.exit(1); }
  else console.log('not json');
  process.exit(0);
}
const flag = (name) => { const i = args.indexOf(name); return i < 0 ? null : args[i + 1]; };
const watched = ['ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'CLAUDE_CODE_USE_BEDROCK', 'CLAUDE_CODE_USE_VERTEX', 'CLAUDE_CODE_USE_FOUNDRY'];
const seen = {};
for (const name of watched) seen[name] = name in process.env;
fs.writeFileSync('claude-run.json', JSON.stringify({ args, seen, tokenLength: (process.env.HUB_PERMISSION_TOKEN || '').length, cwd: process.cwd() }));
const server = JSON.parse(flag('--mcp-config')).mcpServers.hubperm;
const authorization = server.headers.Authorization.replace('${HUB_PERMISSION_TOKEN}', process.env.HUB_PERMISSION_TOKEN || '');
let id = 1;
async function approve(tool, input) {
  const reply = await fetch(server.url, { method: 'POST', headers: { 'content-type': 'application/json', authorization },
    body: JSON.stringify({ jsonrpc: '2.0', id: id++, method: 'tools/call', params: { name: 'approve', arguments: { tool_name: tool, input, tool_use_id: 'x' } } }) });
  return JSON.parse((await reply.json()).result.content[0].text);
}
const out = (value) => process.stdout.write(JSON.stringify(value) + '\n');
let buffer = '', started = false;
process.stdin.on('data', async (chunk) => {
  buffer += chunk;
  if (started || !buffer.includes('\n')) return;
  started = true;
  const prompt = JSON.parse(buffer.split('\n')[0]).message.content[0].text;
  const session = '11111111-2222-3333-4444-555555555555';
  out({ type: 'system', subtype: 'init', session_id: session });
  out({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 'tu1', name: 'Bash', input: { command: 'echo hi' } }] } });
  const first = await approve('Bash', { command: 'echo hi' });
  out({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'tu1', content: first.behavior === 'allow' ? 'hi' : 'denied', is_error: first.behavior !== 'allow' }] } });
  out({ type: 'assistant', message: { content: [{ type: 'tool_use', id: 'tu2', name: 'Write', input: { file_path: '../outside.txt', content: 'x' } }] } });
  const second = await approve('Write', { file_path: '../outside.txt', content: 'x' });
  out({ type: 'user', message: { content: [{ type: 'tool_result', tool_use_id: 'tu2', content: second.message || 'ok', is_error: second.behavior !== 'allow' }] } });
  out({ type: 'result', subtype: 'success', is_error: false, result: 'first=' + first.behavior + ' second=' + second.behavior + ' prompt=' + prompt, session_id: session, num_turns: 2,
    usage: { input_tokens: 10, output_tokens: 5, cache_read_input_tokens: 3, cache_creation_input_tokens: 2 } });
});
process.stdin.on('end', () => process.exit(0));
"#;

struct Double {
    dir: PathBuf,
}

impl Double {
    fn new(auth: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hub-claude-double-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("claude.js"), FAKE_CLAUDE).unwrap();
        std::fs::write(dir.join("auth.txt"), auth).unwrap();
        Self { dir }
    }

    fn script(&self) -> Vec<String> {
        vec![self.dir.join("claude.js").to_string_lossy().into_owned()]
    }
}

impl Drop for Double {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn detection_offers_claude_only_when_installed_runnable_and_signed_in() {
    let double = Double::new("in");
    let located = availability_with("node".into(), double.script()).await.unwrap();
    assert_eq!(located.version, "2.1.322");

    std::fs::write(double.dir.join("auth.txt"), "out").unwrap();
    assert_eq!(availability_with("node".into(), double.script()).await.unwrap_err().code, "claude_not_logged_in");
    std::fs::write(double.dir.join("auth.txt"), "garbage").unwrap();
    assert_eq!(availability_with("node".into(), double.script()).await.unwrap_err().code, "claude_login_unknown");

    std::fs::write(double.dir.join("auth.txt"), "in").unwrap();
    std::fs::write(double.dir.join("garbage.txt"), "").unwrap();
    assert_eq!(availability_with("node".into(), double.script()).await.unwrap_err().code, "claude_version_unreadable");
    std::fs::remove_file(double.dir.join("garbage.txt")).unwrap();
    std::fs::write(double.dir.join("crash.txt"), "").unwrap();
    assert_eq!(availability_with("node".into(), double.script()).await.unwrap_err().code, "claude_not_runnable");

    assert_eq!(availability_with("hub-nonexistent-claude-binary".into(), Vec::new()).await.unwrap_err().code, "claude_not_installed");
}

#[tokio::test]
async fn a_real_child_gets_the_fixed_arguments_no_key_and_asks_hub_for_each_action() {
    let _env = crate::local_cli::ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let keys = [("ANTHROPIC_API_KEY", "sk-test-key"), ("ANTHROPIC_AUTH_TOKEN", "test-token"), ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"), ("CLAUDE_CODE_USE_BEDROCK", "1")];
    for (name, value) in keys {
        std::env::set_var(name, value);
    }
    let double = Double::new("in");
    let (service, leases) = (PiWorkService::default(), leases());
    let root = workspace();
    let located = Located { program: "node".into(), prefix: double.script(), version: "2.1.322".into() };
    let started = service.start_claude_located(located, root.clone(), "直して", Some("opus"), None, &leases).await;
    for (name, _) in keys {
        std::env::remove_var(name);
    }
    let started = started.unwrap();
    assert_eq!(started.model, "claude/opus");
    let action = pending(&service, &started.id).await;
    assert_eq!(action.tool, "claude_command");
    assert!(action.summary.contains("echo hi"));
    service.decide_from_window(&started.id, &action.id, true, None).unwrap();
    // The Write outside the workspace is denied by Hub, with no ask.
    let done = finished(&service, &started.id).await;
    assert_eq!(done.status, "done", "{:?}", done.outcome);
    assert_eq!(done.final_output, "first=allow second=deny prompt=直して");
    assert!(done.continuation.available);
    assert_eq!(done.tool_calls.iter().map(|call| call.ok).collect::<Vec<_>>(), vec![Some(true), Some(false)]);
    let seen: Value = serde_json::from_str(&std::fs::read_to_string(root.join("claude-run.json")).unwrap()).unwrap();
    for name in SCRUBBED_ENV {
        assert_eq!(seen["seen"][name], false, "{name} reached the child");
    }
    assert_eq!(seen["tokenLength"], 64);
    assert_eq!(seen["cwd"].as_str().unwrap().to_lowercase(), non_verbatim(root.clone()).to_string_lossy().to_lowercase());
    let args: Vec<String> = seen["args"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap().to_owned()).collect();
    let pair = |flag: &str| args.iter().position(|arg| arg == flag).map(|index| args[index + 1].clone());
    assert_eq!(pair("--model").as_deref(), Some("opus"));
    assert_eq!(pair("--disallowedTools").as_deref(), Some("Task,Agent,WebFetch,WebSearch"));
    assert_eq!(pair("--permission-prompt-tool").as_deref(), Some("mcp__hubperm__approve"));
    assert!(!args.iter().any(|arg| arg.contains("sk-test-key") || arg.contains("--dangerously")));
    assert!(lease_is_free(&leases, &root));

    // The session id is held, so the same folder resumes it with --resume.
    let resumed = service
        .start_claude_located(Located { program: "node".into(), prefix: double.script(), version: "2.1.322".into() }, root.clone(), "続き", None, Some(&started.id), &leases)
        .await
        .unwrap();
    assert_eq!(resumed.continuation.resumed_from.as_deref(), Some(started.id.as_str()));
    let action = pending(&service, &resumed.id).await;
    service.decide_from_window(&resumed.id, &action.id, false, None).unwrap();
    assert_eq!(finished(&service, &resumed.id).await.final_output, "first=deny second=deny prompt=続き");
    let seen: Value = serde_json::from_str(&std::fs::read_to_string(root.join("claude-run.json")).unwrap()).unwrap();
    let args: Vec<String> = seen["args"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap().to_owned()).collect();
    let at = args.iter().position(|arg| arg == "--resume").expect("--resume");
    assert_eq!(args[at + 1], "11111111-2222-3333-4444-555555555555");
    assert_eq!(args.iter().position(|arg| arg == "--model").map(|index| args[index + 1].clone()).as_deref(), Some("sonnet"));
    let _ = std::fs::remove_dir_all(root);
}
