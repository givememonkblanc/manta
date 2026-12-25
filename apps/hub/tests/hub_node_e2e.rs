use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use manta_hub::{DevicePool, HubChatManager, HubState, SharedFileStore, build_router};
use manta_node::{
    DeviceCapabilities, DeviceKind, NodeExecutor, VirtualScreenExecutor, connect_once,
};
use rustcode_core::{
    Agent, AgentConfig, AutoApproveHandler, ChatResponse, LlmProvider, Message, ProviderKind,
    TokenUsage, ToolCall, ToolContext, ToolDefinition, ToolRegistry,
};
use rustcode_tools::register_remote_device_tools_with_token;
use serde_json::json;
use tokio::sync::mpsc;

struct ScriptedProvider {
    responses: Mutex<Vec<ChatResponse>>,
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }
    fn model(&self) -> &str {
        "mock-hub"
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
async fn hub_and_nodes_full_remote_control_and_dfs_lifecycle() {
    let base =
        std::env::temp_dir().join(format!("manta_hub_e2e_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&base).unwrap();

    // 1. Start real Hub server on an ephemeral port
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hub_http = format!("http://{addr}");
    let hub_ws = format!("ws://{addr}/ws/node");

    let auth_token = "secret-eval-token".to_string();
    let pool = DevicePool::new();
    let files = SharedFileStore::new(base.join("shared"));
    let chat = Arc::new(HubChatManager::with_token(
        None,
        hub_http.clone(),
        Some(auth_token.clone()),
        pool.clone(),
    ));
    let router = build_router(HubState {
        pool: pool.clone(),
        files,
        chat,
        auth_token: Some(auth_token.clone()),
    });

    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // 2. Connect 2 real reverse-WebSocket device nodes
    let pc_caps = DeviceCapabilities {
        node_id: "home-pc-01".into(),
        name: "home-pc".into(),
        kind: DeviceKind::Virtual,
        os: "linux".into(),
        arch: "x86_64".into(),
        tags: vec!["pc".into(), "browser".into()],
        screen_width: 960,
        screen_height: 540,
        has_screen: true,
        has_shell: true,
    };
    let phone_caps = DeviceCapabilities {
        node_id: "android-01".into(),
        name: "android-phone".into(),
        kind: DeviceKind::Android,
        os: "android".into(),
        arch: "aarch64".into(),
        tags: vec!["android".into()],
        screen_width: 1080,
        screen_height: 2400,
        has_screen: true,
        has_shell: true,
    };

    let pc_exec: Arc<dyn NodeExecutor> =
        Arc::new(VirtualScreenExecutor::new("home-pc", base.clone()));
    let phone_exec: Arc<dyn NodeExecutor> =
        Arc::new(VirtualScreenExecutor::new("android-phone", base.clone()));

    let ws1 = manta_node::append_ws_token(&hub_ws, Some(&auth_token));
    let node1 = tokio::spawn(async move {
        let _ = connect_once(&ws1, &pc_caps, &pc_exec).await;
    });
    let ws2 = manta_node::append_ws_token(&hub_ws, Some(&auth_token));
    let node2 = tokio::spawn(async move {
        let _ = connect_once(&ws2, &phone_caps, &phone_exec).await;
    });

    // Wait until both nodes finish WebSocket registration
    for _ in 0..40 {
        if pool.list_devices().await.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(pool.list_devices().await.len(), 2);

    // 3. Run a rustcode Agent equipped with remote device tools
    let provider = Arc::new(ScriptedProvider {
        responses: Mutex::new(vec![
            ChatResponse {
                content: "Inspecting devices and leasing home-pc...".into(),
                tool_calls: vec![
                    ToolCall {
                        id: "t1".into(),
                        name: "list_devices".into(),
                        arguments: json!({}),
                    },
                    ToolCall {
                        id: "t2".into(),
                        name: "claim_device".into(),
                        arguments: json!({ "device": "home-pc" }),
                    },
                    ToolCall {
                        id: "t3".into(),
                        name: "device_click".into(),
                        arguments: json!({ "device": "home-pc", "x": 320, "y": 180 }),
                    },
                    ToolCall {
                        id: "t4".into(),
                        name: "device_type".into(),
                        arguments: json!({ "device": "home-pc", "text": "hello control room" }),
                    },
                    ToolCall {
                        id: "t5".into(),
                        name: "device_shell".into(),
                        arguments: json!({ "device": "home-pc", "command": "echo remote_shell_ok" }),
                    },
                    ToolCall {
                        id: "t6".into(),
                        name: "device_screenshot".into(),
                        arguments: json!({ "device": "home-pc" }),
                    },
                    ToolCall {
                        id: "t7".into(),
                        name: "request_human_help".into(),
                        arguments: json!({ "device": "home-pc", "reason": "2FA code needed" }),
                    },
                    ToolCall {
                        id: "t8".into(),
                        name: "dfs_write".into(),
                        arguments: json!({ "name": "agent_report.txt", "content": "from agent dfs" }),
                    },
                    ToolCall {
                        id: "t9".into(),
                        name: "dfs_read".into(),
                        arguments: json!({ "name": "agent_report.txt" }),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Completed remote operations on home-pc!".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]),
    });

    let mut reg = ToolRegistry::new();
    register_remote_device_tools_with_token(&mut reg, &hub_http, "agent-1", Some(&auth_token));

    let mut agent = Agent::new(
        provider,
        Arc::new(reg),
        Arc::new(AutoApproveHandler),
        ToolContext::new(base.clone()),
        AgentConfig {
            auto_approve: true,
            ..AgentConfig::default()
        },
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.run_turn("Work on home-pc", tx).await.unwrap();

    // Verify tool outputs in agent history
    let joined_tool_outputs: String = agent
        .history()
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined_tool_outputs.contains("android-phone"));
    assert!(joined_tool_outputs.contains("Clicked (320, 180)"));
    assert!(joined_tool_outputs.contains("remote_shell_ok"));
    assert!(joined_tool_outputs.contains("from agent dfs"));

    // Verify exclusive lease blocks a second agent while agent-1 holds home-pc
    let steal = pool.claim_device("home-pc", "agent-2").await;
    assert!(steal.is_err());

    // Verify lightweight metadata omits base64 blob, bumps screen_version, and records needs_help
    let views = pool.list_devices().await;
    let pc_view = views
        .iter()
        .find(|v| v.capabilities.name == "home-pc")
        .unwrap();
    assert!(pc_view.last_screenshot_base64.is_none());
    assert!(pc_view.screen_version >= 1);
    assert_eq!(pc_view.needs_help.as_deref(), Some("2FA code needed"));

    // Verify auth enforcement: unauthenticated /api/devices MUST return 401
    let http = reqwest::Client::new();
    let unauth = http
        .get(format!("{hub_http}/api/devices"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Verify binary /api/devices/{id}/screen endpoint serves SVG/PNG bytes with Bearer auth
    let screen_resp = http
        .get(format!("{hub_http}/api/devices/home-pc/screen"))
        .bearer_auth(&auth_token)
        .send()
        .await
        .unwrap();
    assert!(screen_resp.status().is_success());
    let screen_bytes = screen_resp.bytes().await.unwrap();
    assert!(!screen_bytes.is_empty());

    // Verify Control Room HTML root stays accessible so user can enter token
    let html = http
        .get(&hub_http)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("rustcode Hub"));
    assert!(html.contains("/ws/ui"));

    // Verify Shared DFS upload/download with Bearer auth
    let put = http
        .put(format!("{hub_http}/api/files/summary.txt"))
        .bearer_auth(&auth_token)
        .body("shared dfs content")
        .send()
        .await
        .unwrap();
    assert!(put.status().is_success());

    let got = http
        .get(format!("{hub_http}/api/files/summary.txt"))
        .bearer_auth(&auth_token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(got, "shared dfs content");

    node1.abort();
    node2.abort();
    server_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn non_loopback_bind_requires_a_token_before_listening() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_manta-hub"))
        .args(["--bind", "192.0.2.1:0", "--backend", "native"])
        .env_remove("MANTA_HUB_TOKEN")
        .env_remove("RUSTCODE_HUB_TOKEN")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires --token"));
}
