use super::*;
use crate::pi_sidecar::PiDecision;
use std::sync::Mutex;

fn workspace() -> PathBuf {
    let path = std::env::temp_dir().join(format!("hub-claude-perm-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(path.join("src")).unwrap();
    path.canonicalize().map(plain_path).unwrap()
}

type Asked = Arc<Mutex<Vec<PiApprovalRequest>>>;

fn policy(root: &Path, answer: bool) -> (Policy, Asked, watch::Sender<bool>) {
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let approver: PiApprover = Arc::new(move |request| {
        log.lock().unwrap().push(request);
        Box::pin(async move { PiDecision { approved: answer, outcome: None } })
    });
    let (stop_tx, stop) = watch::channel(false);
    (Policy { workspace: root.to_path_buf(), approver, stop, timeout: Duration::from_secs(5) }, asked, stop_tx)
}

fn call(tool: &str, input: Value) -> Value {
    json!({"tool_name": tool, "input": input, "tool_use_id": "toolu_1"})
}

#[tokio::test]
async fn read_only_tools_inside_the_workspace_run_without_asking() {
    let root = workspace();
    let (policy, asked, _stop) = policy(&root, false);
    let file = root.join("src").join("a.rs");
    for (tool, input) in [
        ("Read", json!({"file_path": file.to_string_lossy()})),
        ("Read", json!({"file_path": "src/a.rs"})),
        ("Glob", json!({"pattern": "**/*.rs"})),
        ("Grep", json!({"pattern": "fn main", "path": "src"})),
        ("LS", json!({"path": root.to_string_lossy()})),
    ] {
        let verdict = decide(&policy, &call(tool, input.clone())).await;
        assert_eq!(verdict["behavior"], "allow", "{tool} {input}");
        assert_eq!(verdict["updatedInput"], input);
    }
    assert!(asked.lock().unwrap().is_empty());
    let outside = std::env::temp_dir().join("elsewhere.txt");
    for (tool, input) in [
        ("Read", json!({"file_path": outside.to_string_lossy()})),
        ("Read", json!({"file_path": "../elsewhere.txt"})),
        ("Grep", json!({"pattern": "x", "path": std::env::temp_dir().to_string_lossy()})),
        ("Glob", json!({"pattern": "../**/*"})),
        ("Glob", json!({"pattern": "C:/Users/**/*"})),
        ("Read", json!({"file_path": 5})),
    ] {
        assert_eq!(decide(&policy, &call(tool, input.clone())).await["behavior"], "deny", "{tool} {input}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_command_parks_for_one_decision_and_allow_covers_only_that_call() {
    let root = workspace();
    let (allowing, asked, _stop) = policy(&root, true);
    let input = json!({"command": "cargo build --release", "description": "ビルド"});
    let verdict = decide(&allowing, &call("Bash", input.clone())).await;
    assert_eq!(verdict, json!({"behavior": "allow", "updatedInput": input}));
    assert!(verdict.get("updatedPermissions").is_none(), "no allow-for-session answer exists");
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].tool, COMMAND_TOOL);
        assert!(asked[0].summary.contains("cargo build --release"));
        assert!(asked[0].detail["text"].as_str().unwrap().contains("ビルド"));
    }
    let (refusing, asked, _stop) = policy(&root, false);
    let verdict = decide(&refusing, &call("Bash", input)).await;
    assert_eq!(verdict["behavior"], "deny");
    assert_eq!(asked.lock().unwrap().len(), 1, "a refusal is still one ask");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn every_file_change_asks_and_one_outside_the_workspace_is_denied_unasked() {
    let root = workspace();
    let (allowing, asked, _stop) = policy(&root, true);
    for (tool, input) in [
        ("Edit", json!({"file_path": "src/a.rs", "old_string": "a", "new_string": "b"})),
        ("Write", json!({"file_path": root.join("new.txt").to_string_lossy(), "content": "hello\nworld"})),
        ("MultiEdit", json!({"file_path": "src/a.rs", "edits": [{"old_string": "x", "new_string": "y"}]})),
        ("NotebookEdit", json!({"notebook_path": "n.ipynb", "new_source": "print(1)"})),
    ] {
        assert_eq!(decide(&allowing, &call(tool, input)).await["behavior"], "allow", "{tool}");
    }
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 4);
        assert!(asked.iter().all(|request| request.tool == FILE_CHANGE_TOOL));
        assert!(asked[0].detail["text"].as_str().unwrap().contains("- a\n+ b"), "{}", asked[0].detail["text"]);
        assert!(asked[1].detail["text"].as_str().unwrap().contains("+ hello\n+ world"));
    }
    let before = asked.lock().unwrap().len();
    let outside = std::env::temp_dir().join("hub-claude-outside.txt");
    for input in [
        json!({"file_path": outside.to_string_lossy(), "content": "x"}),
        json!({"file_path": "../hub-claude-outside.txt", "content": "x"}),
        json!({"file_path": "src/../../hub-claude-outside.txt", "content": "x"}),
        json!({"content": "no path"}),
    ] {
        assert_eq!(decide(&allowing, &call("Write", input.clone())).await["behavior"], "deny", "{input}");
    }
    assert_eq!(asked.lock().unwrap().len(), before, "denied without bothering the user");
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[tokio::test]
async fn a_junction_that_leaves_the_workspace_does_not_count_as_inside() {
    let root = workspace();
    let elsewhere = std::env::temp_dir().join(format!("hub-claude-target-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&elsewhere).unwrap();
    let link = root.join("link");
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&elsewhere).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stdout));
    assert!(!inside_workspace(&root, "link/new.txt"));
    assert!(inside_workspace(&root, "src/new.txt"));
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir"]).arg(&link).output();
    let _ = std::fs::remove_dir_all(&elsewhere);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn unknown_tools_and_unreadable_requests_are_denied() {
    let root = workspace();
    let (policy, asked, _stop) = policy(&root, true);
    for arguments in [
        call("WebFetch", json!({"url": "https://example.com"})),
        call("Task", json!({"prompt": "x"})),
        call("mcp__other__thing", json!({})),
        json!({"input": {"command": "ls"}}),
        json!({"tool_name": "Bash", "input": "ls"}),
        call("Bash", json!({"command": ""})),
        Value::Null,
    ] {
        assert_eq!(decide(&policy, &arguments).await["behavior"], "deny", "{arguments}");
    }
    assert!(asked.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn no_answer_in_time_and_a_cancel_both_deny() {
    let root = workspace();
    let approver: PiApprover = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            PiDecision { approved: true, outcome: None }
        })
    });
    let (stop_tx, stop) = watch::channel(false);
    let mut waiting = Policy { workspace: root.clone(), approver, stop, timeout: Duration::from_millis(80) };
    assert_eq!(decide(&waiting, &call("Bash", json!({"command": "ls"}))).await["behavior"], "deny");
    waiting.timeout = Duration::from_secs(30);
    let cancelled = {
        let policy = waiting.clone();
        tokio::spawn(async move { decide(&policy, &call("Bash", json!({"command": "ls"}))).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    stop_tx.send(true).unwrap();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), cancelled).await.unwrap().unwrap()["behavior"], "deny");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_config_names_the_environment_variable_and_never_carries_the_token() {
    let config: Value = serde_json::from_str(&mcp_config("http://127.0.0.1:1234/mcp")).unwrap();
    let server = &config["mcpServers"][SERVER_NAME];
    assert_eq!(server["type"], "http");
    assert_eq!(server["url"], "http://127.0.0.1:1234/mcp");
    assert_eq!(server["headers"]["Authorization"], "Bearer ${HUB_PERMISSION_TOKEN}");
    assert_eq!(prompt_tool_name(), "mcp__hubperm__approve");
}

#[tokio::test]
async fn the_server_speaks_mcp_over_loopback_and_wants_its_token() {
    let root = workspace();
    let (policy, asked, _stop) = policy(&root, true);
    let server = PermissionServer::start(policy).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |token: Option<String>, body: Value| {
        let mut request = client.post(server.url()).json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        async move { request.send().await.unwrap() }
    };
    assert_eq!(post(None, json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await.status(), 401);
    assert_eq!(post(Some("wrong".into()), json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).await.status(), 401);
    let token = Some(server.token().to_owned());
    let listed: Value = post(token.clone(), json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await.json().await.unwrap();
    assert_eq!(listed["result"]["tools"][0]["name"], TOOL_NAME);
    let reply: Value = post(
        token.clone(),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": TOOL_NAME, "arguments": call("Bash", json!({"command": "ls"}))}}),
    )
    .await
    .json()
    .await
    .unwrap();
    let verdict: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(verdict["behavior"], "allow");
    assert_eq!(asked.lock().unwrap().len(), 1);
    let other: Value = post(token, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "other", "arguments": {}}})).await.json().await.unwrap();
    assert!(other.get("error").is_some());
    let with_origin = client.post(server.url()).bearer_auth(server.token()).header("Origin", "http://evil.example").json(&json!({"jsonrpc": "2.0", "id": 5, "method": "ping"})).send().await.unwrap();
    assert_eq!(with_origin.status(), 403);
    let _ = std::fs::remove_dir_all(root);
}
