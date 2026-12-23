pub mod protocol;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use rustcode_core::{
    AgentEvent, AgentMode, ApprovalHandler, CancellationToken, ImageAttachment, McpServerSpec,
    Message, TokenUsage,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

use super::rpc::{IncomingRpc, StdioJsonRpc};
use super::{ExternalModelOption, ExternalSessionSummary, resolve_external_session_id};
use protocol::{
    AcpUpdateCtx, handle_permission_request, mcp_specs_to_acp_json, parse_prompt_usage,
};

/// Configuration for launching an external ACP-compliant agent backend (e.g. `agy acp`).
#[derive(Clone)]
pub struct AcpClientConfig {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServerSpec>,
    pub approval: Arc<dyn ApprovalHandler>,
    pub auto_approve: bool,
    pub model: Option<String>,
    pub mode: Option<AgentMode>,
    pub system_prompt_append: Option<String>,
}

impl AcpClientConfig {
    /// Preset for launching Google Antigravity CLI (`agy acp`) using the user's logged-in AGY account.
    pub fn agy(cwd: PathBuf, approval: Arc<dyn ApprovalHandler>, auto_approve: bool) -> Self {
        let mut args = vec!["acp".to_string()];
        if auto_approve {
            args.push("--dangerously-skip-permissions".to_string());
        }
        Self {
            command: "agy".to_string(),
            args,
            cwd,
            mcp_servers: Vec::new(),
            approval,
            auto_approve,
            model: None,
            mode: None,
            system_prompt_append: None,
        }
    }
}

/// Reusable ACP JSON-RPC 2.0 stdio client that bridges an external ACP agent (such as `agy acp`)
/// directly into `rustcode`'s `AgentEvent` stream and `ApprovalHandler` modals.
pub struct AcpStdioClient {
    rpc: Arc<StdioJsonRpc>,
    active_sink: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>>,
    history_collector: Arc<Mutex<Option<Vec<Message>>>>,
    session_id: Mutex<String>,
    current_model: Mutex<String>,
    preferred_model: Mutex<Option<String>>,
    available_models: Mutex<Vec<ExternalModelOption>>,
    current_mode: Mutex<AgentMode>,
    context_window: Arc<AtomicUsize>,
    estimated_ctx_tokens: Arc<AtomicUsize>,
    total_usage: Mutex<TokenUsage>,
    cwd: PathBuf,
    auto_approve: bool,
    mcp_servers_json: Vec<Value>,
    system_prompt_append: Option<String>,
}

impl AcpStdioClient {
    pub async fn connect(cfg: AcpClientConfig) -> Result<Self> {
        let (rpc, mut incoming) = StdioJsonRpc::spawn(&cfg.command, &cfg.args, &cfg.cwd, &[])?;

        let active_sink: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>> =
            Arc::new(Mutex::new(None));
        let history_collector: Arc<Mutex<Option<Vec<Message>>>> = Arc::new(Mutex::new(None));
        let context_window = Arc::new(AtomicUsize::new(1_048_576));
        let estimated_ctx_tokens = Arc::new(AtomicUsize::new(0));

        let r_rpc = Arc::clone(&rpc);
        let r_approval = Arc::clone(&cfg.approval);
        let mut update_ctx = AcpUpdateCtx {
            sink: Arc::clone(&active_sink),
            history_collector: Arc::clone(&history_collector),
            ctx_window: Arc::clone(&context_window),
            ctx_used: Arc::clone(&estimated_ctx_tokens),
            tool_names: HashMap::new(),
        };

        tokio::spawn(async move {
            while let Some(msg) = incoming.recv().await {
                match msg {
                    IncomingRpc::Notification { method, params } => {
                        if method == "session/update"
                            && let Some(update) = params.get("update")
                        {
                            update_ctx.handle_update(update).await;
                        }
                    }
                    IncomingRpc::ServerRequest { id, method, params } => {
                        let approval = Arc::clone(&r_approval);
                        let w_rpc = Arc::clone(&r_rpc);
                        tokio::spawn(async move {
                            let resp = if method == "session/request_permission" {
                                handle_permission_request(id, &params, approval).await
                            } else {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {
                                        "code": -32601,
                                        "message": format!("ACP client method '{method}' not supported")
                                    }
                                })
                            };
                            let _ = w_rpc.respond(&resp).await;
                        });
                    }
                    IncomingRpc::Disconnected => break,
                }
            }
        });

        let client = Self {
            rpc,
            active_sink,
            history_collector,
            session_id: Mutex::new(String::new()),
            current_model: Mutex::new(String::new()),
            preferred_model: Mutex::new(
                cfg.model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
            ),
            available_models: Mutex::new(Vec::new()),
            current_mode: Mutex::new(cfg.mode.unwrap_or(AgentMode::Build)),
            context_window,
            estimated_ctx_tokens,
            total_usage: Mutex::new(TokenUsage::default()),
            cwd: cfg.cwd,
            auto_approve: cfg.auto_approve,
            mcp_servers_json: mcp_specs_to_acp_json(&cfg.mcp_servers),
            system_prompt_append: cfg.system_prompt_append,
        };

        client.initialize().await?;
        client.start_new_session().await?;

        Ok(client)
    }

    pub fn backend_label(&self) -> &str {
        self.rpc.label()
    }

    pub async fn session_id(&self) -> String {
        self.session_id.lock().await.clone()
    }

    pub async fn current_model(&self) -> String {
        self.current_model.lock().await.clone()
    }

    pub async fn available_models(&self) -> Vec<ExternalModelOption> {
        self.available_models.lock().await.clone()
    }

    pub async fn mode(&self) -> AgentMode {
        *self.current_mode.lock().await
    }

    pub fn context_window(&self) -> usize {
        self.context_window.load(Ordering::SeqCst)
    }

    pub fn estimated_ctx_tokens(&self) -> usize {
        self.estimated_ctx_tokens.load(Ordering::SeqCst)
    }

    pub async fn total_usage(&self) -> TokenUsage {
        self.total_usage.lock().await.clone()
    }

    async fn initialize(&self) -> Result<()> {
        let _ = self
            .rpc
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {},
                    "clientInfo": {
                        "name": "rustcode",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
                Duration::from_secs(30),
            )
            .await
            .context("ACP initialize handshake failed")?;
        Ok(())
    }

    /// Creates a fresh ACP session (also used by `/clear`).
    pub async fn start_new_session(&self) -> Result<String> {
        let mut params = json!({
            "cwd": self.cwd.display().to_string(),
            "mcpServers": self.mcp_servers_json,
        });
        if let Some(append) = &self.system_prompt_append
            && !append.trim().is_empty()
        {
            params["_meta"] = json!({
                "antigravity": {
                    "systemPrompt": { "append": append }
                }
            });
        }

        let res = self
            .rpc
            .request("session/new", params, Duration::from_secs(45))
            .await
            .context("ACP session/new failed")?;

        let sid = res
            .get("sessionId")
            .and_then(|v| v.as_str())
            .context("ACP session/new response missing sessionId")?
            .to_string();

        *self.session_id.lock().await = sid.clone();

        if let Some(cur) = res
            .pointer("/models/currentModelId")
            .and_then(|v| v.as_str())
        {
            *self.current_model.lock().await = cur.to_string();
        }
        if let Some(arr) = res
            .pointer("/models/availableModels")
            .and_then(|v| v.as_array())
        {
            let models: Vec<ExternalModelOption> = arr
                .iter()
                .filter_map(|m| {
                    let id = m.get("modelId")?.as_str()?.to_string();
                    let name = m
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    Some(ExternalModelOption { id, name })
                })
                .collect();
            *self.available_models.lock().await = models;
        }
        self.estimated_ctx_tokens.store(0, Ordering::SeqCst);

        // Re-apply user's explicit model and active mode (Plan / auto) on the new session.
        if let Some(pref_model) = self.preferred_model.lock().await.clone() {
            self.apply_model(&pref_model)
                .await
                .with_context(|| format!("Failed to select ACP model '{pref_model}'"))?;
        }
        let mode = *self.current_mode.lock().await;
        if mode == AgentMode::Plan || self.auto_approve {
            self.set_mode(mode).await?;
        }
        Ok(sid)
    }

    pub async fn list_sessions(&self) -> Result<Vec<ExternalSessionSummary>> {
        self.list_sessions_scoped(false).await
    }

    pub async fn list_sessions_scoped(
        &self,
        all_workspaces: bool,
    ) -> Result<Vec<ExternalSessionSummary>> {
        let params = if all_workspaces {
            json!({})
        } else {
            json!({ "cwd": self.cwd.display().to_string() })
        };
        let res = self
            .rpc
            .request("session/list", params, Duration::from_secs(15))
            .await
            .context("ACP session/list failed")?;
        Ok(parse_acp_session_list(&res))
    }

    pub async fn resume_session(&self, id_or_prefix: &str) -> Result<(String, Vec<Message>)> {
        let sessions = self.list_sessions().await.unwrap_or_default();
        let target_id = resolve_external_session_id(&sessions, id_or_prefix)?;

        let params = json!({
            "sessionId": target_id,
            "cwd": self.cwd.display().to_string(),
            "mcpServers": self.mcp_servers_json,
        });

        *self.history_collector.lock().await = Some(Vec::new());
        let load_res = self
            .rpc
            .request("session/load", params.clone(), Duration::from_secs(45))
            .await;
        let res = match load_res {
            Ok(v) => v,
            Err(_) => self
                .rpc
                .request("session/resume", params, Duration::from_secs(45))
                .await
                .with_context(|| format!("ACP session/load and session/resume failed for '{target_id}'"))?,
        };
        let history = self.history_collector.lock().await.take().unwrap_or_default();

        let sid = res
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or(&target_id)
            .to_string();
        *self.session_id.lock().await = sid.clone();

        if let Some(cur) = res
            .pointer("/models/currentModelId")
            .and_then(|v| v.as_str())
        {
            *self.current_model.lock().await = cur.to_string();
        }
        if let Some(arr) = res
            .pointer("/models/availableModels")
            .and_then(|v| v.as_array())
        {
            let models: Vec<ExternalModelOption> = arr
                .iter()
                .filter_map(|m| {
                    let id = m.get("modelId")?.as_str()?.to_string();
                    let name = m
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    Some(ExternalModelOption { id, name })
                })
                .collect();
            if !models.is_empty() {
                *self.available_models.lock().await = models;
            }
        }
        Ok((sid, history))
    }

    pub async fn set_mode(&self, mode: AgentMode) -> Result<()> {
        let mode_id = match mode {
            AgentMode::Plan => "plan",
            AgentMode::Build if self.auto_approve => "auto",
            AgentMode::Build => "default",
        };
        self.set_raw_mode(mode_id).await?;
        *self.current_mode.lock().await = mode;
        Ok(())
    }

    async fn set_raw_mode(&self, mode_id: &str) -> Result<()> {
        let sid = self.session_id().await;
        let _ = self
            .rpc
            .request(
                "session/set_mode",
                json!({
                    "sessionId": sid,
                    "modeId": mode_id,
                }),
                Duration::from_secs(15),
            )
            .await?;
        Ok(())
    }

    pub async fn set_model(&self, model_id: &str) -> Result<()> {
        let model_id = model_id.trim();
        self.apply_model(model_id).await?;
        *self.preferred_model.lock().await = Some(model_id.to_string());
        Ok(())
    }

    async fn apply_model(&self, model_id: &str) -> Result<()> {
        let sid = self.session_id().await;
        let _ = self
            .rpc
            .request(
                "session/set_model",
                json!({
                    "sessionId": sid,
                    "modelId": model_id,
                }),
                Duration::from_secs(15),
            )
            .await?;
        *self.current_model.lock().await = model_id.to_string();
        Ok(())
    }

    /// Sends a user turn (with optional multimodal images) to the ACP backend, streaming all
    /// live updates into `event_tx` and supporting cooperative cancellation via `session/cancel`.
    pub async fn prompt(
        &self,
        text: &str,
        images: &[ImageAttachment],
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<TokenUsage> {
        let sid = self.session_id().await;
        let mut blocks = vec![json!({ "type": "text", "text": text })];
        for img in images {
            blocks.push(json!({
                "type": "image",
                "mimeType": img.mime_type,
                "data": img.base64_data,
            }));
        }

        *self.active_sink.lock().await = Some(event_tx.clone());

        let req_fut = self.rpc.request(
            "session/prompt",
            json!({
                "sessionId": sid,
                "prompt": blocks,
            }),
            Duration::from_secs(600),
        );

        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = self.rpc.notify("session/cancel", json!({ "sessionId": sid })).await;
                let _ = event_tx.send(AgentEvent::Cancelled);
                *self.active_sink.lock().await = None;
                return Ok(TokenUsage::default());
            }
            res = req_fut => res,
        };

        *self.active_sink.lock().await = None;
        let res = result?;

        let usage = parse_prompt_usage(&res);
        self.total_usage.lock().await.add(&usage);

        let stop_reason = res
            .get("stopReason")
            .and_then(|v| v.as_str())
            .unwrap_or("end_turn");
        let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
            has_tool_calls: false,
            usage: usage.clone(),
        });
        if stop_reason == "cancelled" {
            let _ = event_tx.send(AgentEvent::Cancelled);
        } else {
            let _ = event_tx.send(AgentEvent::TurnCompleted {
                total_usage: usage.clone(),
                steps: 1,
            });
        }
        Ok(usage)
    }
}

fn parse_acp_session_list(res: &Value) -> Vec<ExternalSessionSummary> {
    res.get("sessions")
        .or_else(|| res.get("data"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let id = s
                        .get("sessionId")
                        .or_else(|| s.get("id"))
                        .and_then(|v| v.as_str())?
                        .trim();
                    if id.is_empty() {
                        return None;
                    }
                    let title = s
                        .get("title")
                        .or_else(|| s.get("name"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .unwrap_or("(untitled)")
                        .lines()
                        .next()
                        .unwrap_or("(untitled)")
                        .chars()
                        .take(80)
                        .collect();
                    let message_count = s
                        .get("messageCount")
                        .or_else(|| s.get("message_count"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let updated_at_epoch_secs = s
                        .get("updatedAt")
                        .or_else(|| s.get("updated_at_epoch_secs"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let workspace = s
                        .get("cwd")
                        .or_else(|| s.get("workspace"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    Some(ExternalSessionSummary {
                        id: id.to_string(),
                        title,
                        message_count,
                        updated_at_epoch_secs,
                        workspace,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_acp_session_list() {
        let list = parse_acp_session_list(&json!({
            "sessions": [
                {"sessionId": "abc-123", "title": "Build feature", "messageCount": 6},
                {"sessionId": "def-456"}
            ]
        }));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "abc-123");
        assert_eq!(list[0].title, "Build feature");
        assert_eq!(list[0].message_count, 6);
        assert_eq!(list[1].title, "(untitled)");
    }

    #[tokio::test]
    async fn acp_update_ctx_collects_replayed_history() {
        let collector = Arc::new(Mutex::new(Some(Vec::new())));
        let mut ctx = AcpUpdateCtx {
            sink: Arc::new(Mutex::new(None)),
            history_collector: Arc::clone(&collector),
            ctx_window: Arc::new(AtomicUsize::new(0)),
            ctx_used: Arc::new(AtomicUsize::new(0)),
            tool_names: HashMap::new(),
        };
        ctx.handle_update(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": "hel"}
        }))
        .await;
        ctx.handle_update(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": "lo"}
        }))
        .await;
        ctx.handle_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "world"}
        }))
        .await;
        let hist = collector.lock().await.take().unwrap();
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0].content, "hello");
        assert_eq!(hist[1].content, "world");
    }
}
