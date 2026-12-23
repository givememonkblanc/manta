use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use rustcode_core::{
    Agent, AgentConfig, AgentEvent, AutoApproveHandler, CancellationToken, LlmProvider,
    McpServerSpec, ToolContext, ToolRegistry,
};
use rustcode_mcp::{ExternalAgentClient, ExternalBackendConfig, ExternalBackendKind};
use rustcode_protocol::HubUiEvent;
use rustcode_tools::register_remote_device_tools_with_token;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

use super::approvals::{Approvals, Operator};
use crate::pool::DevicePool;

const MAX_CHAT_LOG_ENTRIES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessageEntry {
    pub sender: String,
    pub device: String,
    pub text: String,
    pub tool_events: Vec<String>,
}

/// Backend powering per-device AI chat agents in `rustcode-hub`.
#[derive(Clone)]
pub enum HubChatBackend {
    Native(Arc<dyn LlmProvider>),
    External {
        kind: ExternalBackendKind,
        model: Option<String>,
    },
    None,
}

/// Manages one dedicated AI agent per personal device ("본인 컴 가진 AI 직원").
pub struct HubChatManager {
    pub(crate) approvals: Approvals,
    backend: HubChatBackend,
    hub_self_url: String,
    auth_token: Option<String>,
    pool: DevicePool,
    agents: Mutex<HashMap<String, Arc<Mutex<Agent>>>>,
    external_clients: Mutex<HashMap<String, Arc<Mutex<ExternalAgentClient>>>>,
    log: Mutex<VecDeque<ChatMessageEntry>>,
}

impl HubChatManager {
    pub fn new(
        provider: Option<Arc<dyn LlmProvider>>,
        hub_self_url: String,
        pool: DevicePool,
    ) -> Self {
        Self::with_token(provider, hub_self_url, None, pool)
    }

    pub fn with_token(
        provider: Option<Arc<dyn LlmProvider>>,
        hub_self_url: String,
        auth_token: Option<String>,
        pool: DevicePool,
    ) -> Self {
        let backend = match provider {
            Some(p) => HubChatBackend::Native(p),
            None => HubChatBackend::None,
        };
        Self::with_backend(backend, hub_self_url, auth_token, pool)
    }

    pub fn with_backend(
        backend: HubChatBackend,
        hub_self_url: String,
        auth_token: Option<String>,
        pool: DevicePool,
    ) -> Self {
        Self {
            backend,
            hub_self_url,
            auth_token,
            pool,
            agents: Mutex::new(HashMap::new()),
            external_clients: Mutex::new(HashMap::new()),
            log: Mutex::new(VecDeque::new()),
            approvals: Approvals::default(),
        }
    }

    pub async fn history(&self) -> Vec<ChatMessageEntry> {
        self.log.lock().await.iter().cloned().collect()
    }

    /// Drops any per-device agent and external backend subprocess when a node disconnects.
    pub async fn evict_device(&self, node_id: &str) {
        self.approvals.disconnect(node_id);
        self.agents.lock().await.remove(node_id);
        self.external_clients.lock().await.remove(node_id);
    }

    async fn record_and_emit(&self, entry: ChatMessageEntry) {
        {
            let mut log = self.log.lock().await;
            if log.len() >= MAX_CHAT_LOG_ENTRIES {
                log.pop_front();
            }
            log.push_back(entry.clone());
        }
        self.pool.emit_event(HubUiEvent::ChatMessage {
            sender: entry.sender,
            device: entry.device,
            text: entry.text,
            tool_events: entry.tool_events,
        });
    }

    /// Dispatches a user chat message (supports `@device_name ...`) to that device's dedicated AI agent.
    pub async fn handle_chat(
        &self,
        device_hint: Option<String>,
        message: String,
    ) -> Result<ChatMessageEntry> {
        let (raw_target, clean_prompt) = parse_target_device(device_hint, &message);

        self.record_and_emit(ChatMessageEntry {
            sender: "you".to_string(),
            device: raw_target.clone(),
            text: message.clone(),
            tool_events: Vec::new(),
        })
        .await;

        if matches!(self.backend, HubChatBackend::None) {
            let reply = ChatMessageEntry {
                sender: format!("agent@{raw_target}"),
                device: raw_target,
                text: "No LLM backend configured on rustcode-hub. Start hub with `--backend agy` or `--backend codex` (uses logged-in CLI accounts) or pass ANTHROPIC_API_KEY / GEMINI_API_KEY / OPENAI_API_KEY (or --provider ollama), or control devices directly on the right screen wall.".to_string(),
                tool_events: Vec::new(),
            };
            self.record_and_emit(reply.clone()).await;
            return Ok(reply);
        }

        // Resolve device against live pool so arbitrary @typos never allocate leaked sessions.
        let resolved_id = if raw_target == "default" {
            let online = self.pool.list_devices().await;
            (online.len() == 1).then(|| online[0].capabilities.node_id.clone())
        } else {
            self.pool.find_node_id(&raw_target).await
        };

        let Some(node_id) = resolved_id else {
            let reply = ChatMessageEntry {
                sender: "system".to_string(),
                device: raw_target.clone(),
                text: format!(
                    "No online device matching '{raw_target}'. Connect a node first or select a connected device."
                ),
                tool_events: Vec::new(),
            };
            self.record_and_emit(reply.clone()).await;
            return Ok(reply);
        };

        let owner = format!("agent@{node_id}");
        let lease = if matches!(self.backend, HubChatBackend::Native(_)) {
            format!("native-turn-{}", uuid::Uuid::new_v4())
        } else {
            owner.clone()
        };
        self.pool.claim_chat_turn(&node_id, &lease).await?;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let turn_res = match &self.backend {
            HubChatBackend::Native(provider) => {
                self.run_native_turn(provider, &node_id, &raw_target, &lease, clean_prompt, tx)
                    .await
            }
            HubChatBackend::External { kind, model } => {
                self.run_external_turn(
                    *kind,
                    model.clone(),
                    &node_id,
                    &raw_target,
                    &clean_prompt,
                    tx,
                )
                .await
            }
            HubChatBackend::None => unreachable!(),
        };

        let _ = self.pool.release_device(&node_id, Some(&lease)).await;

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        let (reply_text, tool_events) = collect_turn_events(&events);

        let entry = match turn_res {
            Ok(()) => ChatMessageEntry {
                sender: owner,
                device: raw_target,
                text: if reply_text.is_empty() {
                    "(completed)".to_string()
                } else {
                    reply_text
                },
                tool_events,
            },
            Err(err) => ChatMessageEntry {
                sender: owner,
                device: raw_target,
                text: format!("Error during turn: {err:#}"),
                tool_events,
            },
        };
        self.record_and_emit(entry.clone()).await;
        Ok(entry)
    }

    async fn run_native_turn(
        &self,
        provider: &Arc<dyn LlmProvider>,
        node_id: &str,
        raw_target: &str,
        owner: &str,
        prompt: String,
        tx: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<()> {
        let agent_arc = {
            let mut map = self.agents.lock().await;
            map.entry(node_id.to_string())
                .or_insert_with(|| {
                    let cfg = AgentConfig {
                        system_prompt: device_system_prompt(raw_target, node_id, false),
                        auto_approve: false,
                        max_steps: 20,
                        ..AgentConfig::default()
                    };
                    Arc::new(Mutex::new(Agent::new(
                        Arc::clone(provider),
                        Arc::new(ToolRegistry::new()),
                        Arc::new(Operator {
                            node: node_id.into(),
                            approvals: self.approvals.clone(),
                        }),
                        ToolContext::new(PathBuf::from(".")),
                        cfg,
                    )))
                })
                .clone()
        };
        let mut ag = agent_arc.lock().await;
        let mut registry = ToolRegistry::new();
        register_remote_device_tools_with_token(
            &mut registry,
            &self.hub_self_url,
            owner,
            self.auth_token.as_deref(),
        );
        // Lease management belongs to the Hub, never to the model holding this turn.
        ag.set_tools(Arc::new(registry.filtered(|t| {
            !matches!(t.name(), "claim_device" | "release_device")
        })));
        rustcode_storage::reef::observe_turn("native", ag.provider().model().to_owned(), tx, |tx| {
            ag.run_turn(prompt, tx)
        })
        .await
    }

    async fn run_external_turn(
        &self,
        kind: ExternalBackendKind,
        model: Option<String>,
        node_id: &str,
        raw_target: &str,
        prompt: &str,
        tx: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<()> {
        let existing = self.external_clients.lock().await.get(node_id).cloned();
        let client_arc = match existing {
            Some(c) => c,
            None => {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let cfg = ExternalBackendConfig {
                    kind,
                    cwd,
                    mcp_servers: vec![self.hub_mcp_spec(node_id)?],
                    approval: Arc::new(AutoApproveHandler),
                    auto_approve: true,
                    model,
                    mode: None,
                    instructions: Some(device_system_prompt(raw_target, node_id, true)),
                    ephemeral: true,
                };
                let connected = Arc::new(Mutex::new(ExternalAgentClient::connect(cfg).await?));
                let mut map = self.external_clients.lock().await;
                map.entry(node_id.to_string())
                    .or_insert_with(|| Arc::clone(&connected))
                    .clone()
            }
        };

        let res = {
            let client = client_arc.lock().await;
            rustcode_storage::reef::observe_turn(
                client.provider_badge(),
                client.current_model().await,
                tx,
                |tx| client.prompt(prompt, &[], tx, CancellationToken::new()),
            )
            .await
            .map(|_| ())
        };

        if res.is_err() {
            // Drop broken backend process so the next chat message spawns a fresh session.
            self.external_clients.lock().await.remove(node_id);
        }
        res
    }

    fn hub_mcp_spec(&self, node_id: &str) -> Result<McpServerSpec> {
        let mut url = url::Url::parse(&format!("{}/mcp", self.hub_self_url.trim_end_matches('/')))?;
        url.query_pairs_mut()
            .append_pair("owner", &format!("agent@{node_id}"));
        Ok(McpServerSpec::http_bearer(
            "rustcode_hub",
            url.to_string(),
            self.auth_token.as_deref(),
        ))
    }
}

fn device_system_prompt(raw_target: &str, node_id: &str, is_external_mcp: bool) -> String {
    let mcp_note = if is_external_mcp {
        " Always use the `rustcode_hub` MCP tools (`device_screenshot`, `device_click`, `device_type`, `device_key`, `device_shell`, \
         `dfs_list`, `dfs_read`, `dfs_write`, `list_devices`) targeting device='{node_id}' — \
         do NOT run local commands on the hub host instead of targeting '{node_id}'."
            .replace("{node_id}", node_id)
    } else {
        format!(
            " Use `device_screenshot`, `device_click`, `device_type`, `device_key`, `device_shell`, \
             `dfs_list`, `dfs_read`, and `dfs_write` targeting device='{node_id}' to complete the user's request."
        )
    };
    format!(
        "You are the dedicated AI agent assigned to personal device '{raw_target}' (node_id='{node_id}') inside rustcode-hub.{mcp_note} \
         If a login, 2FA, CAPTCHA, or human verification appears, NEVER bypass it — call `request_human_help` \
         with device='{node_id}' and ask the user to take over on the Control Room screen."
    )
}

/// Collects streamed `AgentEvent`s into a cleanly paragraph-separated reply string and tool log.
pub fn collect_turn_events(events: &[AgentEvent]) -> (String, Vec<String>) {
    let mut reply_text = String::new();
    let mut tool_events = Vec::new();
    let mut needs_separator = false;

    for ev in events {
        match ev {
            AgentEvent::TextDelta(chunk) => {
                if !chunk.is_empty() {
                    if needs_separator && !reply_text.is_empty() && !reply_text.ends_with("\n\n") {
                        if reply_text.ends_with('\n') {
                            reply_text.push('\n');
                        } else {
                            reply_text.push_str("\n\n");
                        }
                    }
                    needs_separator = false;
                    reply_text.push_str(chunk);
                }
            }
            AgentEvent::ToolCallStarted { call, .. } => {
                if !reply_text.is_empty() {
                    needs_separator = true;
                }
                tool_events.push(format!("⚙ {} {}", call.name, call.arguments));
            }
            AgentEvent::ToolCallFinished { result } => {
                let icon = if result.is_error { "✗" } else { "✓" };
                let preview = result
                    .output
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty() && *l != "{")
                    .unwrap_or("ok");
                tool_events.push(format!("{icon} {}: {preview}", result.tool_name));
            }
            _ => {}
        }
    }

    (reply_text.trim().to_string(), tool_events)
}

fn parse_target_device(hint: Option<String>, message: &str) -> (String, String) {
    let trimmed = message.trim();
    if let Some(rest) = trimmed.strip_prefix('@') {
        if let Some(idx) = rest.find(char::is_whitespace) {
            let dev = rest[..idx].trim();
            let prompt = rest[idx..].trim();
            if !dev.is_empty() {
                return (
                    dev.to_string(),
                    if prompt.is_empty() {
                        "Check status and take a screenshot.".to_string()
                    } else {
                        prompt.to_string()
                    },
                );
            }
        } else if !rest.is_empty() {
            return (
                rest.to_string(),
                "Check status and take a screenshot.".to_string(),
            );
        }
    }
    (
        hint.filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| "default".to_string()),
        trimmed.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use rustcode_core::{ToolCall, ToolResult};
    use serde_json::json;

    use super::*;

    #[test]
    fn collect_turn_events_separates_text_across_tool_calls() {
        let events = vec![
            AgentEvent::TextDelta("Step 1: clicking.".into()),
            AgentEvent::ToolCallStarted {
                call: ToolCall {
                    id: "c1".into(),
                    name: "device_click".into(),
                    arguments: json!({"x": 10, "y": 20}),
                },
                preview: None,
            },
            AgentEvent::ToolCallFinished {
                result: ToolResult {
                    tool_call_id: "c1".into(),
                    tool_name: "device_click".into(),
                    output: "Clicked (10, 20)".into(),
                    is_error: false,
                    exit_code: None,
                    images: Vec::new(),
                },
            },
            AgentEvent::TextDelta("All ".into()),
            AgentEvent::TextDelta("done.".into()),
        ];

        let (text, tools) = collect_turn_events(&events);
        assert_eq!(text, "Step 1: clicking.\n\nAll done.");
        assert_eq!(tools.len(), 2);
        assert!(tools[1].contains("Clicked (10, 20)"));
    }
}
