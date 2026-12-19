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
}

impl ScriptedProvider {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            responses: Mutex::new(responses),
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
        _messages: &[Message],
        _tools: &[ToolDefinition],
        delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse> {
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
    let base = std::env::temp_dir().join(format!(
        "rustcode_m1_plan_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();

    let provider = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Attempting write in plan mode".into(),
            tool_calls: vec![ToolCall {
                id: "w1".into(),
                name: "write_file".into(),
                arguments: json!({ "path": "blocked.txt", "content": "nope" }),
            }],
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

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(base.clone()),
        AgentConfig {
            auto_approve: true,
            mode: AgentMode::Plan,
            ..AgentConfig::default()
        },
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    agent.run_turn("write file", tx).await.unwrap();

    let mut saw_rejected = false;
    while let Ok(ev) = rx.try_recv() {
        if let AgentEvent::ToolCallRejected { call, .. } = ev
            && call.name == "write_file"
        {
            saw_rejected = true;
        }
    }
    assert!(saw_rejected);
    assert!(!base.join("blocked.txt").exists());

    let _ = std::fs::remove_dir_all(&base);
}
