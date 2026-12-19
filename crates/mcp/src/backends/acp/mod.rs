pub mod protocol;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use rustcode_core::{
    AgentEvent, AgentMode, ApprovalHandler, CancellationToken, ImageAttachment, McpServerSpec,
    TokenUsage,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

use super::ExternalModelOption;
use super::rpc::{IncomingRpc, StdioJsonRpc};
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
        let context_window = Arc::new(AtomicUsize::new(1_048_576));
        let estimated_ctx_tokens = Arc::new(AtomicUsize::new(0));

        let r_rpc = Arc::clone(&rpc);
        let r_approval = Arc::clone(&cfg.approval);
        let mut update_ctx = AcpUpdateCtx {
            sink: Arc::clone(&active_sink),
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
