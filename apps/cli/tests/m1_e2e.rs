use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{
    Agent, AgentConfig, AgentEvent, AgentMode, AutoApproveHandler, CancellationToken, ChatResponse,
    LlmProvider, Message, ProviderKind, SessionStore, TokenUsage, ToolCall, ToolContext,
    ToolDefinition, ToolRegistry,
};
use rustcode_storage::{FileCheckpointStore, FileSessionStore};
use rustcode_tools::register_coding_tools;
use serde_json::json;
use tokio::sync::mpsc;

struct ScriptedProvider {
    responses: Mutex<Vec<ChatResponse>>,
    advertised: Mutex<Vec<ToolDefinition>>,
    pause_after_tools: Option<Arc<tokio::sync::Notify>>,
}

impl ScriptedProvider {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            responses: Mutex::new(responses),
            advertised: Mutex::new(Vec::new()),
            pause_after_tools: None,
        }
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }

    fn model(&self) -> &str {
        "scripted-test"
    }

    async fn stream_chat(
        &self,
        _system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse> {
        if let Some(notify) = &self.pause_after_tools
            && messages.last().is_some_and(|m| m.tool_result.is_some())
        {
            notify.notify_one();
            return std::future::pending().await;
        }
        *self.advertised.lock().unwrap() = tools.to_vec();
        let resp = self.responses.lock().unwrap().remove(0);
        if !resp.content.is_empty() {
            let _ = delta_tx.send(resp.content.clone());
        }
        Ok(resp)
    }
}

#[tokio::test]
async fn m1_autosave_checkpoint_undo_and_live_shell_stream() {
    let base = std::env::temp_dir().join(format!(
        "rustcode_m1_e2e_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ws = base.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let sample_file = ws.join("app.txt");
    std::fs::write(&sample_file, "version 1\n").unwrap();

    let session_store = Arc::new(FileSessionStore::new(base.join("sessions")));
    let checkpoint_store = Arc::new(FileCheckpointStore::new(base.join("checkpoints")));

    let provider = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Editing app.txt and running a shell echo...".into(),
            tool_calls: vec![
                ToolCall {
                    id: "c1".into(),
                    name: "edit_file".into(),
                    arguments: json!({
                        "path": "app.txt",
                        "old_text": "version 1",
                        "new_text": "version 2"
                    }),
                },
                ToolCall {
                    id: "c2".into(),
                    name: "run_command".into(),
                    arguments: json!({ "command": "echo line_one && echo line_two" }),
                },
            ],
            usage: TokenUsage {
                input_tokens: 15,
                output_tokens: 10,
                ..TokenUsage::default()
            },
        },
        ChatResponse {
            content: "All updated and verified!".into(),
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 25,
                output_tokens: 5,
                ..TokenUsage::default()
            },
        },
    ]));

    let mut registry = ToolRegistry::new();
    register_coding_tools(&mut registry);

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(ws.clone()),
        AgentConfig {
            auto_approve: true,
            ..AgentConfig::default()
        },
    )
    .with_session_store(session_store.clone())
    .with_checkpoint_store(checkpoint_store);

    let (tx, mut rx) = mpsc::unbounded_channel();
    agent
        .run_turn_cancellable("update app.txt", tx, CancellationToken::new())
        .await
        .unwrap();

    // Verify live shell output chunks were streamed!
    let mut streamed_chunks = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let AgentEvent::ToolOutputDelta { chunk, .. } = ev {
            streamed_chunks.push_str(&chunk);
        }
    }
    assert!(streamed_chunks.contains("line_one"));
    assert!(streamed_chunks.contains("line_two"));

    // Verify edit applied
    assert_eq!(
        std::fs::read_to_string(&sample_file).unwrap(),
        "version 2\n"
    );

    // Verify session was auto-saved
    let saved = session_store
        .load_session(agent.session_id())
        .await
        .unwrap()
        .expect("session should be persisted");
    assert_eq!(saved.len(), 5);

    // Verify `/undo` restores app.txt to version 1 and rolls back the turn
    assert_eq!(agent.checkpoint_count(), 1);
    let outcome = agent
        .undo_last_turn()
        .await
        .unwrap()
        .expect("should undo turn");
    assert_eq!(outcome.restored_files.len(), 1);
    assert_eq!(outcome.reverted_prompt, "update app.txt");
    assert_eq!(agent.history_len(), 0);
    assert_eq!(
        std::fs::read_to_string(&sample_file).unwrap(),
        "version 1\n"
    );

    // Verify `/redo` restores the undone conversation messages
    let redone = agent.redo_last_turn().await.expect("should redo turn");
    assert_eq!(redone, 5);
    assert_eq!(agent.history_len(), 5);

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn m1_plan_mode_blocks_writes() {
    struct Deny(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl rustcode_core::ApprovalHandler for Deny {
        async fn request_approval(
            &self,
            _: &ToolCall,
            _: rustcode_core::RiskLevel,
            _: Option<&str>,
        ) -> rustcode_core::ApprovalDecision {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            rustcode_core::ApprovalDecision::Deny("declined".into())
        }
    }
    let base = std::env::temp_dir().join(format!(
        "rustcode_m1_plan_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();

    for mode in [AgentMode::Plan, AgentMode::Build] {
        let provider = Arc::new(ScriptedProvider::new(vec![
            ChatResponse {
                content: "Attempting write in plan mode".into(),
                tool_calls: vec![
                    ToolCall {
                        id: "w1".into(),
                        name: "write_file".into(),
                        arguments: json!({ "path": "blocked.txt", "content": "nope" }),
                    },
                    ToolCall {
                        id: "s1".into(),
                        name: "run_command".into(),
                        arguments: json!({ "command": "echo changed > shell-marker.txt" }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Understood, blocked in plan mode.".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]));

        let mut registry = ToolRegistry::new();
        register_coding_tools(&mut registry);

        let build_schema_bytes = serde_json::to_vec(&registry.definitions()).unwrap().len();
        let deny = Arc::new(Deny(Default::default()));
        let mut agent = Agent::new(
            provider.clone(),
            Arc::new(registry),
            deny.clone(),
            ToolContext::new(base.clone()),
            AgentConfig {
                auto_approve: mode == AgentMode::Plan,
                mode,
                ..AgentConfig::default()
            },
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        agent.run_turn("write file", tx).await.unwrap();

        let mut rejected = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::ToolCallRejected { call, .. } = ev {
                rejected.push(call.name);
            }
        }
        assert_eq!(rejected, ["write_file", "run_command"]);
        let expected_requests = if mode == AgentMode::Build { 2 } else { 0 };
        assert_eq!(
            deny.0.load(std::sync::atomic::Ordering::SeqCst),
            expected_requests
        );
        if mode == AgentMode::Plan {
            let advertised = provider.advertised.lock().unwrap();
            assert!(advertised.iter().any(|t| t.name == "read_file"));
            assert!(
                !advertised
                    .iter()
                    .any(|t| matches!(t.name.as_str(), "write_file" | "run_command"))
            );
            let plan_schema_bytes = serde_json::to_vec(&*advertised).unwrap().len();
            assert!(plan_schema_bytes < build_schema_bytes);
            println!("tool schema bytes: BUILD={build_schema_bytes} PLAN={plan_schema_bytes}");
        }
        assert!(!base.join("blocked.txt").exists());
        assert!(!base.join("shell-marker.txt").exists());
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn interrupted_turn_keeps_the_completed_edit_and_tool_result_for_resume() {
    let base = std::env::temp_dir().join(format!(
        "manta_resume_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let workspace = base.join("repo");
    std::fs::create_dir_all(&workspace).unwrap();
    let sessions = base.join("sessions");
    let ready = Arc::new(tokio::sync::Notify::new());
    let mut provider = ScriptedProvider::new(vec![ChatResponse {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "write-1".into(),
            name: "write_file".into(),
            arguments: json!({ "path": "status.txt", "content": "done" }),
        }],
        usage: TokenUsage::default(),
    }]);
    provider.pause_after_tools = Some(ready.clone());
    let mut tools = ToolRegistry::new();
    register_coding_tools(&mut tools);
    let mut agent = Agent::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(AutoApproveHandler),
        ToolContext::new(workspace.clone()),
        AgentConfig::default(),
    )
    .with_session_store(Arc::new(FileSessionStore::new(sessions.clone())));
    let id = agent.session_id().to_owned();
    let task = tokio::spawn(async move {
        let (tx, _rx) = mpsc::unbounded_channel();
        agent.run_turn("write the status", tx).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), ready.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let saved = FileSessionStore::new(sessions)
        .load_session(&id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.len(), 3);
    assert_eq!(saved[1].tool_calls[0].id, "write-1");
    let result = saved[2].tool_result.as_ref().unwrap();
    assert_eq!(result.tool_call_id, "write-1");
    assert!(!result.is_error);
    assert_eq!(
        std::fs::read_to_string(workspace.join("status.txt")).unwrap(),
        "done"
    );
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn replay_requires_the_same_request_in_the_same_turn_and_a_writable_journal() {
    let base = std::env::temp_dir().join(format!(
        "manta_replay_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ws = base.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let journal = base.join("sessions");
    let write = |text: &str| ToolCall {
        id: "provider-id".into(),
        name: "write_file".into(),
        arguments: json!({"path":"status.txt", "content":text}),
    };
    let response = |calls: Vec<ToolCall>| ChatResponse {
        content: if calls.is_empty() {
            "Done".into()
        } else {
            String::new()
        },
        tool_calls: calls,
        usage: TokenUsage::default(),
    };
    let provider = ScriptedProvider::new(vec![
        response(vec![write("one"), write("one"), write("two")]),
        response(vec![]),
        response(vec![write("two")]),
        response(vec![]),
        response(vec![write("three")]),
        response(vec![]),
    ]);
    let mut tools = ToolRegistry::new();
    register_coding_tools(&mut tools);
    let mut agent = Agent::new(
        Arc::new(provider),
        Arc::new(tools),
        Arc::new(AutoApproveHandler),
        ToolContext::new(ws.clone()),
        AgentConfig::default(),
    )
    .with_session_store(Arc::new(FileSessionStore::new(journal.clone())));
    for (prompt, expected_starts) in [
        ("write twice", 2),
        ("repeat", 1),
        ("journal unavailable", 0),
    ] {
        if expected_starts == 0 {
            std::fs::rename(&journal, base.join("previous-sessions")).unwrap();
            std::fs::write(&journal, "regular file").unwrap();
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = agent.run_turn(prompt, tx).await;
        if expected_starts == 0 {
            assert!(result.is_err(), "a failed session claim must be visible");
        } else {
            result.unwrap();
        }
        let mut starts = 0;
        while let Ok(event) = rx.try_recv() {
            if matches!(event, AgentEvent::ToolCallStarted { .. }) {
                starts += 1;
            }
        }
        assert_eq!(starts, expected_starts, "{prompt}");
        assert_eq!(
            std::fs::read_to_string(ws.join("status.txt")).unwrap(),
            "two"
        );
    }
    assert!(
        !agent
            .history()
            .iter()
            .any(|m| m.content == "journal unavailable")
    );
    std::fs::remove_dir_all(base).unwrap();
}

/// Stop between the file effect and its success checkpoint, leaving the real session on disk.
struct StopBeforeResult {
    disk: FileSessionStore,
    ready: tokio::sync::Notify,
}

#[async_trait]
impl SessionStore for StopBeforeResult {
    async fn save_session(
        &self,
        id: &str,
        workspace: &str,
        title: &str,
        messages: &[Message],
    ) -> Result<()> {
        if messages
            .last()
            .and_then(|m| m.tool_result.as_ref())
            .is_some_and(|r| !r.is_error)
        {
            self.ready.notify_one();
            return std::future::pending().await;
        }
        self.disk.save_session(id, workspace, title, messages).await
    }
    async fn load_session(&self, id: &str) -> Result<Option<Vec<Message>>> {
        self.disk.load_session(id).await
    }
    async fn list_sessions(
        &self,
        workspace: Option<&str>,
    ) -> Result<Vec<rustcode_core::SessionSummary>> {
        self.disk.list_sessions(workspace).await
    }
}

#[tokio::test]
async fn resume_checks_the_whole_file_before_continuing_without_a_second_write() {
    let base = std::env::temp_dir().join(format!(
        "manta_verify_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let reply = |calls| ChatResponse {
        content: "step".into(),
        tool_calls: calls,
        usage: TokenUsage::default(),
    };
    let mut scenarios = vec!["write", "edit", "drift", "missing", "deny-read"];
    if cfg!(unix) {
        scenarios.extend(["receipt", "wrong-token", "no-receipt"]);
    }
    for scenario in scenarios {
        let ws = base.join(scenario);
        std::fs::create_dir_all(&ws).unwrap();
        let path = ws.join("status.txt");
        let (tool, args) = if scenario == "write" {
            ("write_file", json!({"path":"status.txt","content":"AA AA"}))
        } else if matches!(scenario, "receipt" | "wrong-token" | "no-receipt") {
            (
                "run_command",
                json!({"command": r#"printf 'AA AA' >> status.txt && printf %s "$MANTA_COMMIT_TOKEN" > committed"#, "commit_receipt":"committed"}),
            )
        } else {
            std::fs::write(&path, "A A").unwrap();
            (
                "edit_file",
                json!({"path":"status.txt","old_text":"A","new_text":"AA","replace_all":true}),
            )
        };
        let call = ToolCall {
            id: "change".into(),
            name: tool.into(),
            arguments: args,
        };
        let store = Arc::new(StopBeforeResult {
            disk: FileSessionStore::new(ws.join("sessions")),
            ready: Default::default(),
        });
        let mut tools = ToolRegistry::new();
        register_coding_tools(&mut tools);
        let tools = Arc::new(tools);
        let make_agent = |responses, config| {
            Agent::new(
                Arc::new(ScriptedProvider::new(responses)),
                tools.clone(),
                Arc::new(AutoApproveHandler),
                ToolContext::new(ws.clone()),
                config,
            )
        };
        let mut agent = make_agent(vec![reply(vec![call.clone()])], AgentConfig::default())
            .with_session_store(store.clone());
        let session = agent.session_id().to_owned();
        let run = tokio::spawn(async move {
            let (tx, _rx) = mpsc::unbounded_channel();
            agent.run_turn("apply", tx).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), store.ready.notified())
            .await
            .unwrap();
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "AA AA");
        let history = store.load_session(&session).await.unwrap().unwrap();
        assert!(history.last().unwrap().expected_file.is_some());
        let mut config = AgentConfig::default();
        match scenario {
            "wrong-token" => {
                std::fs::write(ws.join("committed"), "00000000-0000-0000-0000-000000000000")
                    .unwrap()
            }
            "no-receipt" => std::fs::remove_file(ws.join("committed")).unwrap(),
            "drift" => std::fs::write(&path, "AA AB").unwrap(),
            "missing" => std::fs::remove_file(&path).unwrap(),
            "deny-read" => config
                .permission_policy
                .rules
                .push(rustcode_core::PermissionRule {
                    tool: "read_file".into(),
                    pattern: None,
                    action: rustcode_core::PermissionAction::Deny,
                }),
            _ => (),
        }
        let verified = matches!(scenario, "write" | "edit" | "receipt");
        let mut redelivery = call;
        redelivery.id = "regenerated".into();
        let mut calls = vec![redelivery.clone()];
        if verified {
            redelivery.id = "regenerated-again".into();
            calls.push(redelivery);
            calls.push(ToolCall {
                id: "next".into(),
                name: "write_file".into(),
                arguments: json!({"path":"next.txt","content":"done"}),
            });
        }
        let mut resumed = make_agent(vec![reply(calls), reply(vec![])], config)
            .with_session_store(Arc::new(FileSessionStore::new(ws.join("sessions"))));
        resumed.set_session_id(&session);
        resumed.set_history(history);
        let (tx, mut rx) = mpsc::unbounded_channel();
        resumed.run_turn("continue", tx).await.unwrap();
        let mut starts = Vec::new();
        while let Ok(e) = rx.try_recv() {
            if let AgentEvent::ToolCallStarted { call, .. } = e {
                starts.push(call.id);
            }
        }
        assert_eq!(
            starts,
            if verified { vec!["next"] } else { vec![] },
            "{scenario}"
        );
        let saved = store.load_session(&session).await.unwrap().unwrap();
        let results: Vec<_> = saved
            .iter()
            .filter_map(|m| m.tool_result.as_ref())
            .filter(|r| r.tool_call_id == "change" || r.tool_call_id.starts_with("regenerated"))
            .collect();
        assert_eq!(results.len(), if verified { 3 } else { 2 });
        assert!(results.iter().all(|r| r.is_error != verified), "{scenario}");
        assert_eq!(ws.join("next.txt").exists(), verified);
        assert_eq!(
            std::fs::read_to_string(&path).ok().as_deref(),
            match scenario {
                "missing" => None,
                "drift" => Some("AA AB"),
                _ => Some("AA AA"),
            }
        );
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[cfg(unix)]
#[test]
fn native_cli_acceptance_loop_scenarios() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/measure-verification-loop.py");
    let output = std::process::Command::new("python3")
        .args(["-B"])
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_manta"))
        .arg("--check-reef")
        .output()
        .expect("run the POSIX CLI acceptance scenarios");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn malformed_project_configuration_stops_cli_startup() {
    let root = std::env::temp_dir().join(format!("manta-config-{}", uuid::Uuid::new_v4()));
    let ws = root.join("ws");
    let config = root.join("config");
    std::fs::create_dir_all(config.join("rustcode")).unwrap();
    std::fs::create_dir_all(ws.join(".rustcode")).unwrap();
    std::fs::write(
        config.join("rustcode/config.toml"),
        "[[permissions]]\ntool = 'run_command'\npattern = '*'\naction = 'deny'\n",
    )
    .unwrap();
    std::fs::write(ws.join(".rustcode/config.toml"), "max_steps = [").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_manta"))
        .args(["--backend", "native", "--cwd"])
        .arg(&ws)
        .args(["-p", "fixture"])
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", root.join("data"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Failed to parse TOML"));
}

fn scripted_call(id: &str, tool: &str, arguments: serde_json::Value) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: tool.into(),
            arguments,
        }],
        usage: TokenUsage::default(),
    }
}

#[tokio::test]
async fn graph_isolates_failed_branches_journals_results_and_prevents_full_replay() {
    let root = std::env::temp_dir().join(format!("manta-graph-{}", uuid::Uuid::new_v4()));
    let ws = root.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("ok.txt"), "seed").unwrap();
    let nodes = json!({"nodes":[
        {"id":"join", "tool":"write_file", "arguments":{"path":"blocked","content":"no"}, "depends_on":["edit","missing"]},
        {"id":"child", "tool":"write_file", "arguments":{"path":"child","content":"no"}, "depends_on":["join"]},
        {"id":"read", "tool":"read_file", "arguments":{"path":"ok.txt"}, "depends_on":["edit"]},
        {"id":"edit", "tool":"edit_file", "arguments":{"path":"ok.txt","old_text":"seed","new_text":"seed!"}, "depends_on":["start"]},
        {"id":"start", "tool":"read_file", "arguments":{"path":"ok.txt"}},
        {"id":"missing", "tool":"read_file", "arguments":{"path":"absent.txt"}}
    ]});
    let provider = Arc::new(ScriptedProvider::new(vec![
        scripted_call("first", "run_graph", nodes.clone()),
        scripted_call("retry", "run_graph", nodes),
        scripted_call(
            "repair",
            "write_file",
            json!({"path":"absent.txt","content":"fixed"}),
        ),
        ChatResponse {
            content: "Partial work reported.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        },
    ]));
    let mut tools = ToolRegistry::new();
    register_coding_tools(&mut tools);
    let store = Arc::new(FileSessionStore::new(root.join("sessions")));
    let mut agent = Agent::new(
        provider.clone(),
        Arc::new(tools),
        Arc::new(AutoApproveHandler),
        ToolContext::new(ws.clone()),
        AgentConfig::default(),
    )
    .with_session_store(store.clone());
    let (tx, mut events) = mpsc::unbounded_channel();
    agent.run_turn("exercise a graph", tx).await.unwrap();
    assert!(
        provider
            .advertised
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.name == "run_graph")
    );
    assert_eq!(std::fs::read_to_string(ws.join("ok.txt")).unwrap(), "seed!");
    assert!(!ws.join("blocked").exists() && !ws.join("child").exists());
    assert!(ws.join("absent.txt").exists());
    let saved = store
        .load_session(agent.session_id())
        .await
        .unwrap()
        .unwrap();
    let calls = &saved[1].tool_calls;
    assert_eq!(saved[1].graph_request.as_ref().unwrap().id, "first");
    assert_eq!(calls.len(), 6);
    for (i, call) in calls.iter().enumerate() {
        let result = saved[i + 2].tool_result.as_ref().unwrap();
        assert_eq!(result.tool_call_id, call.id);
        assert_eq!(result.is_error, matches!(i, 1 | 3 | 5));
        if i == 4 {
            assert!(result.output.contains("seed!"));
        }
    }
    let mut starts = Vec::new();
    let mut skipped = 0;
    let mut parallel = false;
    while let Ok(event) = events.try_recv() {
        match event {
            AgentEvent::ToolCallStarted { call, .. } => starts.push(call.name),
            AgentEvent::ToolCallRejected { reason, .. } if reason.contains("prerequisite") => {
                skipped += 1
            }
            AgentEvent::Status(s) if s.contains("2 read-only tools in parallel") => parallel = true,
            _ => {}
        }
    }
    assert!(parallel);
    assert_eq!(skipped, 2);
    assert_eq!(
        starts,
        [
            "read_file",
            "read_file",
            "edit_file",
            "read_file",
            "write_file"
        ]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn repeated_failure_stops_before_synthesis_even_when_call_ids_change() {
    let replies = (0..3)
        .map(|i| scripted_call(&format!("id{i}"), "unknown", json!({"path":"x"})))
        .collect();
    let mut agent = Agent::new(
        Arc::new(ScriptedProvider::new(replies)),
        Arc::new(ToolRegistry::new()),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig {
            max_steps: 3,
            ..Default::default()
        },
    );
    let (tx, mut events) = mpsc::unbounded_channel();
    let error = agent.run_turn("test stall", tx).await.unwrap_err();
    assert!(error.to_string().contains("3 consecutive failures"));
    let mut feedback = 0;
    while let Ok(event) = events.try_recv() {
        match event {
            AgentEvent::TurnCompleted { .. } => panic!("stalled turn marked complete"),
            AgentEvent::Status(s) if s.contains("repair the cause") => feedback += 1,
            _ => {}
        }
    }
    assert_eq!(feedback, 2);
}

fn scripted_agent(
    root: &std::path::Path,
    tools: ToolRegistry,
    replies: Vec<ChatResponse>,
) -> Agent {
    Agent::new(
        Arc::new(ScriptedProvider::new(replies)),
        Arc::new(tools),
        Arc::new(AutoApproveHandler),
        ToolContext::new(root.to_owned()),
        AgentConfig::default(),
    )
}

fn finish() -> ChatResponse {
    ChatResponse {
        content: "Reported.".into(),
        tool_calls: vec![],
        usage: TokenUsage::default(),
    }
}

#[tokio::test]
async fn graph_resume_refreshes_only_required_reads_and_never_replays_a_committed_branch() {
    let root = std::env::temp_dir().join(format!("manta-resume-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("seed"), "a").unwrap();
    let edit = json!({"id":"edit","tool":"edit_file","arguments":{"path":"seed","old_text":"a","new_text":"aa"}});
    let graph = json!({"nodes":[
        edit, {"id":"missing","tool":"read_file","arguments":{"path":"missing"}},
        {"id":"guard","tool":"read_file","arguments":{"path":"seed"}},
        {"id":"finish","tool":"write_file","arguments":{"path":"out","content":"ready"},"depends_on":["guard","missing","edit"]},
        {"id":"leaf","tool":"read_file","arguments":{"path":"out"},"depends_on":["finish"]}
    ]});
    let mut tools = ToolRegistry::new();
    register_coding_tools(&mut tools);
    let mut agent = scripted_agent(
        &root,
        tools,
        vec![
            scripted_call("first", "run_graph", graph),
            scripted_call("subset", "run_graph", json!({"nodes":[edit]})),
            scripted_call(
                "repair",
                "write_file",
                json!({"path":"missing","content":"ok"}),
            ),
            scripted_call("resume", "run_graph", json!({"resume_from":"first"})),
            scripted_call("stale", "run_graph", json!({"resume_from":"first"})),
            finish(),
        ],
    );
    let (tx, mut events) = mpsc::unbounded_channel();
    agent.run_turn("repair then resume", tx).await.unwrap();
    let mut started = Vec::new();
    let mut rejected = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            AgentEvent::ToolCallStarted { call, .. } => {
                started.push(call.arguments["path"].as_str().unwrap().to_owned())
            }
            AgentEvent::ToolCallRejected { reason, .. } => rejected.push(reason),
            _ => {}
        }
    }
    assert_eq!(
        started,
        [
            "seed", "missing", "seed", "missing", "missing", "seed", "out", "out"
        ]
    );
    assert!(rejected.iter().any(|s| s.contains("already ran")));
    assert!(rejected.iter().any(|s| s.contains("already resumed")));
    assert_eq!(std::fs::read_to_string(root.join("seed")).unwrap(), "aa");
    assert_eq!(std::fs::read_to_string(root.join("out")).unwrap(), "ready");
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn dependent_read_unblocks_a_slow_sibling_and_journal_order_is_stable() {
    struct Gate(tokio::sync::Notify);
    #[async_trait]
    impl rustcode_core::Tool for Gate {
        fn name(&self) -> &str {
            "gate"
        }
        fn description(&self) -> &str {
            "coordination fixture"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({"type":"object"})
        }
        async fn execute(
            &self,
            input: serde_json::Value,
            _: &ToolContext,
        ) -> Result<rustcode_core::ToolOutput> {
            match input["id"].as_str().unwrap() {
                "slow" => self.0.notified().await,
                "child" => self.0.notify_one(),
                _ => {}
            }
            Ok(rustcode_core::ToolOutput::ok(input["id"].as_str().unwrap()))
        }
    }
    let mut tools = ToolRegistry::new();
    tools.register(Gate(tokio::sync::Notify::new()));
    let mut agent = scripted_agent(
        &std::env::temp_dir(),
        tools,
        vec![
            scripted_call(
                "chain",
                "run_graph",
                json!({"nodes":[
                    {"id":"slow","tool":"gate","arguments":{"id":"slow"}},
                    {"id":"fast","tool":"gate","arguments":{"id":"fast"}},
                    {"id":"child","tool":"gate","arguments":{"id":"child"},"depends_on":["fast"]}
                ]}),
            ),
            finish(),
        ],
    );
    let (tx, _) = mpsc::unbounded_channel();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        agent.run_turn("check", tx),
    )
    .await
    .unwrap()
    .unwrap();
    let outputs: Vec<_> = agent
        .history()
        .iter()
        .filter_map(|m| m.tool_result.as_ref().map(|r| r.output.as_str()))
        .collect();
    assert_eq!(outputs, ["slow", "fast", "child"]);
}

#[tokio::test]
async fn loop_detects_alternating_reads_and_failure_hidden_behind_changing_errors() {
    let root = std::env::temp_dir().join(format!("manta-loop-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    for name in ["a", "b"] {
        std::fs::write(root.join(name), name).unwrap();
    }
    for failing in [false, true] {
        let replies = (0..6)
            .map(|i| {
                let mut resp = scripted_call(
                    &format!("r{i}"),
                    "read_file",
                    json!({"path": if i%2==0 {"a"} else {"b"}}),
                );
                if failing && i % 2 == 0 {
                    resp.tool_calls.push(ToolCall {
                        id: format!("x{i}"),
                        name: "missing".into(),
                        arguments: json!({"key":i}),
                    });
                    resp.tool_calls.push(ToolCall {
                        id: format!("y{i}"),
                        name: "repeat".into(),
                        arguments: json!({}),
                    });
                }
                resp
            })
            .collect();
        let mut tools = ToolRegistry::new();
        register_coding_tools(&mut tools);
        let mut agent = scripted_agent(&root, tools, replies);
        let (tx, _) = mpsc::unbounded_channel();
        let err = agent.run_turn("stall", tx).await.unwrap_err().to_string();
        let expected = if failing {
            "failures of repeat"
        } else {
            "cycle of 2"
        };
        assert!(err.contains(expected), "{err}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn graph_recovers_after_process_death_only_when_the_commit_is_proven() {
    let out = std::env::temp_dir().join(format!("manta-dag-{}.json", uuid::Uuid::new_v4()));
    let status = std::process::Command::new("python3")
        .arg("-B")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts/measure-commit-recovery.py"),
        )
        .arg(env!("CARGO_BIN_EXE_manta"))
        .args(["--graph", "--out"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "{}",
        std::fs::read_to_string(&out).unwrap_or_default()
    );
    std::fs::remove_file(out).unwrap();
}

#[cfg(unix)]
#[test]
fn native_guards_and_compaction_survive_process_boundaries() {
    for script in [
        "probe-agent-guardrails.py",
        "probe-graph-compaction.py",
        "probe-context.py",
    ] {
        let result = std::process::Command::new("python3")
            .arg("-B")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../eval")
                    .join(script),
            )
            .arg(env!("CARGO_BIN_EXE_manta"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{script}\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[tokio::test]
async fn changing_one_declared_input_rechecks_only_its_descendants() {
    let root = std::env::temp_dir().join(format!("manta-inputs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let mut nodes = Vec::new();
    for name in ["source", "sdk", "board", "build", "flash_check"] {
        std::fs::write(root.join(name), name).unwrap();
        let parents = match name {
            "build" => vec!["source", "sdk"],
            "flash_check" => vec!["build", "board"],
            _ => vec![],
        };
        nodes.push(
            json!({"id":name,"tool":"read_file","arguments":{"path":name},"depends_on":parents}),
        );
    }
    for (input, expected) in [
        ("source", vec!["source", "build", "flash_check"]),
        ("sdk", vec!["sdk", "build", "flash_check"]),
        ("board", vec!["board", "flash_check"]),
    ] {
        let mut tools = ToolRegistry::new();
        register_coding_tools(&mut tools);
        let mut agent = scripted_agent(
            &root,
            tools,
            vec![
                scripted_call("base", "run_graph", json!({"nodes":nodes})),
                finish(),
                scripted_call(
                    "next",
                    "run_graph",
                    json!({"resume_from":"base","changed_inputs":[input]}),
                ),
                finish(),
            ],
        );
        let (tx, _) = mpsc::unbounded_channel();
        agent.run_turn("snapshot", tx).await.unwrap();
        std::fs::write(root.join(input), "modified").unwrap();
        let (tx, _) = mpsc::unbounded_channel();
        agent.run_turn("recheck", tx).await.unwrap();
        let plans = &agent.execution_ledger().graphs;
        assert_eq!(plans.len(), 2);
        assert_eq!(
            plans[1]
                .nodes
                .iter()
                .map(|n| n.node_id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_ne!(
            plans[0]
                .nodes
                .iter()
                .find(|n| n.node_id == input)
                .unwrap()
                .output_sha256,
            plans[1].nodes[0].output_sha256
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Writes one file per turn and records what it is asked to summarize.
#[derive(Default)]
struct CompactingProvider {
    summaries: Mutex<Vec<String>>,
}

#[async_trait]
impl LlmProvider for CompactingProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }

    fn model(&self) -> &str {
        "compacting-test"
    }

    async fn stream_chat(
        &self,
        _system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        _delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse> {
        let last = messages.last().unwrap();
        let mut reply = ChatResponse {
            content: "done".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        };
        if tools.is_empty() {
            let mut summaries = self.summaries.lock().unwrap();
            summaries.push(last.content.clone());
            reply.content = format!("CHECKPOINT-{}", summaries.len());
        } else if last.tool_result.is_none() {
            let name = last.content.split_whitespace().next().unwrap();
            reply.content = format!("work on {name}");
            reply.tool_calls = vec![ToolCall {
                id: "write".into(),
                name: "write_file".into(),
                arguments: json!({"path": format!("{name}.txt"), "content": name}),
            }];
        }
        Ok(reply)
    }
}

#[tokio::test]
async fn repeated_compaction_keeps_requests_files_and_the_original_messages() {
    let root = std::env::temp_dir().join(format!("manta-carried-{}", uuid::Uuid::new_v4()));
    let ws = root.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let provider = Arc::new(CompactingProvider::default());
    let open = || {
        let mut registry = ToolRegistry::new();
        register_coding_tools(&mut registry);
        Agent::new(
            provider.clone(),
            Arc::new(registry),
            Arc::new(AutoApproveHandler),
            ToolContext::new(ws.clone()),
            AgentConfig::default(),
        )
        .with_session_store(Arc::new(FileSessionStore::new(root.join("sessions"))))
    };
    let mut agent = open();
    let id = agent.session_id().to_owned();
    let requests: Vec<String> = (0..9)
        .map(|i| format!("step{i} 한글 조건 {i}은 그대로 지킨다"))
        .collect();
    for (i, request) in requests.iter().enumerate() {
        let (tx, _rx) = mpsc::unbounded_channel();
        agent.run_turn(request, tx.clone()).await.unwrap();
        if i % 3 == 2 {
            agent.compact(tx.clone()).await.unwrap();
            // Nothing new to summarize: no second call, and nothing is lost.
            let calls = provider.summaries.lock().unwrap().len();
            agent.compact(tx).await.unwrap();
            assert_eq!(provider.summaries.lock().unwrap().len(), calls);
            // The record must survive closing the program, not just this process.
            let saved = FileSessionStore::new(root.join("sessions"));
            let history = saved.load_session(&id).await.unwrap().unwrap();
            agent = open();
            agent.set_session_id(&id);
            agent.set_history(history);
        }
    }

    // The last two turns stay verbatim, so turns 0 to 6 have been compacted, in three rounds.
    let view = &agent.history()[1].content;
    for (i, request) in requests.iter().enumerate().take(7) {
        assert!(view.contains(request), "{view}");
        assert!(view.contains(&format!("- step{i}.txt")), "{view}");
    }
    for i in 1..=3 {
        assert!(view.contains(&format!("CHECKPOINT-{i}")), "{view}");
    }
    assert_eq!(view.matches("step0 ").count(), 1);
    assert_eq!(agent.history()[2].content, requests[7]);

    let summaries = provider.summaries.lock().unwrap().clone();
    assert_eq!(summaries.len(), 3);
    assert!(summaries[2].contains("work on step6") && summaries[2].contains("CHECKPOINT-2"));
    assert!(!summaries[2].contains("step0") && !summaries[2].contains("CHECKPOINT-1"));

    let archive = root
        .join("sessions")
        .join("archive")
        .join(format!("{id}.jsonl"));
    assert!(view.contains(archive.to_str().unwrap()));
    let archived: Vec<Message> = std::fs::read_to_string(archive)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(archived.len(), 7 * 4);
    let listed = FileSessionStore::new(root.join("sessions"))
        .list_sessions(None)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}
