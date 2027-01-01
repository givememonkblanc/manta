use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use rustcode_core::{
    Agent, AgentConfig, AutoApproveHandler, ChatResponse, HookEvent, HookRule, LlmProvider,
    McpServerSpec, McpTransportSpec, Message, ProviderKind, ShellHookRunner, TokenUsage, ToolCall,
    ToolContext, ToolDefinition, ToolRegistry,
};
use rustcode_mcp::connect_and_register_mcp_servers;
use rustcode_storage::{
    AppPaths, discover_skills, format_skills_prompt_section, load_custom_commands,
};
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
        "mock-m4"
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
async fn m4_stdio_mcp_server_discovery_and_tool_execution() {
    // Tiny self-contained JSON-RPC 2.0 MCP stdio server in Python.
    let py_server = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if mid is None:
        continue
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"tools": [{
            "name": "add",
            "description": "Add two numbers",
            "inputSchema": {"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}}, "required": ["a", "b"]}
        }]}}
    elif method == "tools/call":
        args = msg["params"]["arguments"]
        total = args["a"] + args["b"]
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": f"sum={total}"}]}}
    else:
        resp = {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "unknown"}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    let specs = vec![McpServerSpec {
        name: "calc".into(),
        transport: McpTransportSpec::Stdio {
            command: "python3".into(),
            args: vec!["-u".into(), "-c".into(), py_server.into()],
            env: HashMap::new(),
        },
    }];

    let mut registry = ToolRegistry::new();
    let notices = connect_and_register_mcp_servers(&specs, &mut registry).await;
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("1 tool(s) loaded"), "{}", notices[0]);
    assert!(registry.get("mcp__calc__add").is_some());

    let provider = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Calling MCP add...".into(),
            tool_calls: vec![ToolCall {
                id: "m1".into(),
                name: "mcp__calc__add".into(),
                arguments: json!({ "a": 19, "b": 23 }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "The sum is 42.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        },
    ]));

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig {
            auto_approve: true,
            ..AgentConfig::default()
        },
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.run_turn("Add 19 and 23", tx).await.unwrap();
    assert!(agent.history()[2].content.contains("sum=42"));
}

#[tokio::test]
async fn m4_post_edit_hook_custom_commands_and_skills() {
    let base = std::env::temp_dir().join(format!(
        "rustcode_m4_ext_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ws = base.join("repo");
    std::fs::create_dir_all(ws.join(".rustcode/commands")).unwrap();
    std::fs::create_dir_all(ws.join(".rustcode/skills/deploy")).unwrap();

    std::fs::write(ws.join("demo.txt"), "hello world\n").unwrap();
    std::fs::write(
        ws.join(".rustcode/commands/review.md"),
        "Review the following target carefully: $ARGUMENTS",
    )
    .unwrap();
    std::fs::write(
        ws.join(".rustcode/skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploy services safely\n---\n# Deploy Guide\n",
    )
    .unwrap();

    let paths = AppPaths {
        config_dir: base.join("xdg_cfg"),
        data_dir: base.join("xdg_data"),
    };

    // 1. Custom commands
    let cmds = load_custom_commands(&paths, &ws);
    let review = cmds.get("review").expect("review command loaded");
    assert_eq!(
        review.expand("src/main.rs"),
        "Review the following target carefully: src/main.rs"
    );

    // 2. Skills discovery
    let skills = discover_skills(&paths, &ws);
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "deploy");
    let section = format_skills_prompt_section(&skills);
    assert!(section.contains("Deploy services safely"));

    // 3. Post-edit hook fires automatically after edit_file
    let hooks = ShellHookRunner::new(vec![HookRule {
        event: HookEvent::PostEdit,
        pattern: Some("*.txt".into()),
        command: "echo HOOK_RAN:{path}".into(),
    }]);

    let provider = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Editing demo.txt".into(),
            tool_calls: vec![ToolCall {
                id: "e1".into(),
                name: "edit_file".into(),
                arguments: json!({
                    "path": "demo.txt",
                    "old_text": "hello world",
                    "new_text": "hello m4"
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Edited with hook output!".into(),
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
        ToolContext::new(ws.clone()),
        AgentConfig {
            auto_approve: true,
            ..AgentConfig::default()
        },
    )
    .with_post_edit_listener(Arc::new(hooks));

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.run_turn("edit demo.txt", tx).await.unwrap();
    let output = &agent.history()[2].content;
    let expected = if cfg!(windows) {
        // cmd's echo preserves quotes, unlike the POSIX shell.
        r#"HOOK_RAN:"demo.txt""#
    } else {
        "HOOK_RAN:demo.txt"
    };
    assert!(output.lines().any(|line| line == expected), "{output}");

    let _ = std::fs::remove_dir_all(&base);
}
