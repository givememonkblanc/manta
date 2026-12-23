use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{
    Agent, AgentConfig, AgentEvent, AutoApproveHandler, ChatResponse, LlmProvider, Message,
    PermissionPolicy, ProviderKind, SharedProvider, SubagentTool, TokenUsage, ToolCall,
    ToolContext, ToolDefinition, ToolRegistry,
};
use rustcode_storage::{AppPaths, load_runtime_config};
use rustcode_tools::register_coding_tools;
use serde_json::json;
use tokio::sync::mpsc;

struct QueueProvider {
    responses: Mutex<Vec<ChatResponse>>,
    seen_images: Mutex<usize>,
}

impl QueueProvider {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            responses: Mutex::new(responses),
            seen_images: Mutex::new(0),
        }
    }
}

#[async_trait]
impl LlmProvider for QueueProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
    }

    fn model(&self) -> &str {
        "mock-claude"
    }

    async fn stream_chat(
        &self,
        _system_prompt: &str,
        messages: &[Message],
        _tools: &[ToolDefinition],
        delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse> {
        let img_count: usize = messages.iter().map(|m| m.images.len()).sum();
        *self.seen_images.lock().unwrap() = img_count;

        let resp = self.responses.lock().unwrap().remove(0);
        if !resp.content.is_empty() {
            let _ = delta_tx.send(resp.content.clone());
        }
        Ok(resp)
    }
}

#[tokio::test]
async fn m2_config_toml_permission_deny_and_multimodal_image() {
    let base = std::env::temp_dir().join(format!(
        "rustcode_m2_cfg_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ws = base.join("repo");
    let cfg_dir = base.join("xdg_config");
    std::fs::create_dir_all(ws.join(".rustcode")).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();

    // Global config
    std::fs::write(
        cfg_dir.join("config.toml"),
        r#"
default_provider = "anthropic"
max_steps = 20

[[permissions]]
tool = "run_command"
pattern = "echo *"
action = "allow"
"#,
    )
    .unwrap();

    // Project override config adding a DENY rule
    std::fs::write(
        ws.join(".rustcode/config.toml"),
        r#"
[[permissions]]
tool = "run_command"
pattern = "*danger*"
action = "deny"
"#,
    )
    .unwrap();

    // Dummy 1x1 PNG file
    std::fs::write(ws.join("shot.png"), b"\x89PNG\r\n\x1a\nfake").unwrap();

    let paths = AppPaths {
        config_dir: cfg_dir,
        data_dir: base.join("xdg_data"),
    };
    let loaded = load_runtime_config(&paths, &ws).unwrap();
    assert_eq!(loaded.default_provider.as_deref(), Some("anthropic"));
    assert_eq!(loaded.resolved_max_steps(), 20);
    assert_eq!(loaded.permissions.len(), 2);

    let provider = Arc::new(QueueProvider::new(vec![
        ChatResponse {
            content: "Running blocked command".into(),
            tool_calls: vec![ToolCall {
                id: "cmd1".into(),
                name: "run_command".into(),
                arguments: json!({ "command": "echo danger" }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Command was denied by policy.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        },
    ]));

    let mut registry = ToolRegistry::new();
    register_coding_tools(&mut registry);

    let mut agent = Agent::new(
        provider.clone(),
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(ws.clone()),
        AgentConfig {
            auto_approve: true,
            permission_policy: PermissionPolicy::new(loaded.permissions),
            ..AgentConfig::default()
        },
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    agent
        .run_turn("Please inspect @shot.png and run test", tx)
        .await
        .unwrap();

    // Image attachment was parsed and passed to provider
    assert_eq!(*provider.seen_images.lock().unwrap(), 1);

    // Deny rule blocked `echo danger` even though auto_approve=true and `echo *` was allowed
    let mut saw_denied = false;
    while let Ok(ev) = rx.try_recv() {
        if let AgentEvent::ToolCallRejected { call, reason, .. } = ev
            && call.name == "run_command"
            && reason.contains("permission policy")
        {
            saw_denied = true;
        }
    }
    assert!(saw_denied);

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn m2_explore_subagent_reads_file_in_isolated_context() {
    let base = std::env::temp_dir().join(format!(
        "rustcode_m2_sub_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("secret_note.txt"), "magic_token=42").unwrap();

    // Call sequence:
    // 1. Main agent invokes explore_subagent
    // 2. Subagent invokes read_file("secret_note.txt")
    // 3. Subagent summarizes result
    // 4. Main agent replies with final answer
    let provider = Arc::new(QueueProvider::new(vec![
        ChatResponse {
            content: "Delegating search to explorer...".into(),
            tool_calls: vec![ToolCall {
                id: "s1".into(),
                name: "explore_subagent".into(),
                arguments: json!({ "task": "Find magic_token in secret_note.txt" }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "r1".into(),
                name: "read_file".into(),
                arguments: json!({ "path": "secret_note.txt" }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Found magic_token=42 in secret_note.txt:1".into(),
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 12,
                output_tokens: 6,
                ..TokenUsage::default()
            },
        },
        ChatResponse {
            content: "The magic token is 42.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        },
    ]));

    let shared: SharedProvider = Arc::new(RwLock::new(provider.clone()));

    let mut base_reg = ToolRegistry::new();
    register_coding_tools(&mut base_reg);
    let base_arc = Arc::new(base_reg);

    let mut main_reg = ToolRegistry::new();
    register_coding_tools(&mut main_reg);
    main_reg.register(SubagentTool::explorer(shared, base_arc));

    let mut agent = Agent::new(
        provider,
        Arc::new(main_reg),
        Arc::new(AutoApproveHandler),
        ToolContext::new(base.clone()),
        AgentConfig::default(),
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    agent
        .run_turn("What is the magic token?", tx)
        .await
        .unwrap();

    // Main history stays clean (user -> assistant(subagent) -> tool(report) -> assistant(final))
    assert_eq!(agent.history_len(), 4);
    assert!(agent.history()[2].content.contains("magic_token=42"));
    assert!(agent.history()[3].content.contains("42"));

    let _ = std::fs::remove_dir_all(&base);
}
