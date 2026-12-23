pub mod protocol;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rustcode_core::{
    AgentEvent, AgentMode, ApprovalHandler, CancellationToken, ImageAttachment, McpServerSpec,
    Message, TokenUsage, ToolCall,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};

use super::rpc::{IncomingRpc, StdioJsonRpc};
use super::{ExternalModelOption, ExternalSessionSummary, resolve_external_session_id};
use protocol::{
    build_codex_mcp_args, extract_completed_tool_item, extract_started_tool_item,
    handle_server_request, parse_codex_token_usage,
};

/// Configuration for launching the official OpenAI Codex CLI app server (`codex app-server --stdio`).
#[derive(Clone)]
pub struct CodexClientConfig {
    pub command: String,
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServerSpec>,
    pub approval: Arc<dyn ApprovalHandler>,
    pub auto_approve: bool,
    pub model: Option<String>,
    pub mode: Option<AgentMode>,
    pub developer_instructions: Option<String>,
    pub ephemeral: bool,
}

impl CodexClientConfig {
    /// Preset for launching `codex app-server --stdio` using the user's logged-in Codex / ChatGPT account.
    pub fn codex(cwd: PathBuf, approval: Arc<dyn ApprovalHandler>, auto_approve: bool) -> Self {
        Self {
            command: "codex".to_string(),
            cwd,
            mcp_servers: Vec::new(),
            approval,
            auto_approve,
            model: None,
            mode: None,
            developer_instructions: None,
            ephemeral: false,
        }
    }
}

/// Official `codex app-server --stdio` JSON-RPC 2.0 client bridging Codex CLI directly into
/// `rustcode`'s `AgentEvent` stream, `ApprovalHandler` modals, and MCP server forwarding.
pub struct CodexAppServerClient {
    rpc: Arc<StdioJsonRpc>,
    active_sink: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>>,
    turn_done: Arc<Mutex<Option<oneshot::Sender<Result<String>>>>>,
    active_turn_id: Arc<Mutex<Option<String>>>,
    thread_id: Mutex<String>,
    current_model: Mutex<String>,
    available_models: Mutex<Vec<ExternalModelOption>>,
    current_mode: Mutex<AgentMode>,
    context_window: Arc<AtomicUsize>,
    estimated_ctx_tokens: Arc<AtomicUsize>,
    total_usage: Arc<Mutex<TokenUsage>>,
    cwd: PathBuf,
    auto_approve: bool,
    has_mcp_servers: bool,
    developer_instructions: Option<String>,
    ephemeral: bool,
}

impl CodexAppServerClient {
    pub async fn connect(cfg: CodexClientConfig) -> Result<Self> {
        let (mcp_args, extra_envs) = build_codex_mcp_args(&cfg.mcp_servers);
        let mut args = vec!["app-server".to_string(), "--stdio".to_string()];
        args.extend(mcp_args);

        let (rpc, mut incoming) = StdioJsonRpc::spawn(&cfg.command, &args, &cfg.cwd, &extra_envs)?;

        let active_sink: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>> =
            Arc::new(Mutex::new(None));
        let turn_done: Arc<Mutex<Option<oneshot::Sender<Result<String>>>>> =
            Arc::new(Mutex::new(None));
        let active_turn_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let context_window = Arc::new(AtomicUsize::new(258_400));
        let estimated_ctx_tokens = Arc::new(AtomicUsize::new(0));
        let total_usage = Arc::new(Mutex::new(TokenUsage::default()));

        let r_rpc = Arc::clone(&rpc);
        let r_approval = Arc::clone(&cfg.approval);
        let mut notif_ctx = CodexNotificationCtx {
            sink: Arc::clone(&active_sink),
            turn_done: Arc::clone(&turn_done),
            active_turn_id: Arc::clone(&active_turn_id),
            ctx_window: Arc::clone(&context_window),
            ctx_used: Arc::clone(&estimated_ctx_tokens),
            total_usage: Arc::clone(&total_usage),
            item_names: HashMap::new(),
        };

        tokio::spawn(async move {
            while let Some(msg) = incoming.recv().await {
                match msg {
                    IncomingRpc::Notification { method, params } => {
                        notif_ctx.handle(&method, &params).await;
                    }
                    IncomingRpc::ServerRequest { id, method, params } => {
                        let approval = Arc::clone(&r_approval);
                        let w_rpc = Arc::clone(&r_rpc);
                        tokio::spawn(async move {
                            let resp = handle_server_request(id, &method, &params, approval).await;
                            let _ = w_rpc.respond(&resp).await;
                        });
                    }
                    IncomingRpc::Disconnected => {
                        notif_ctx.fail_pending_turn().await;
                        break;
                    }
                }
            }
        });

        let client = Self {
            rpc,
            active_sink,
            turn_done,
            active_turn_id,
            thread_id: Mutex::new(String::new()),
            current_model: Mutex::new(cfg.model.clone().unwrap_or_default()),
            available_models: Mutex::new(Vec::new()),
            current_mode: Mutex::new(cfg.mode.unwrap_or(AgentMode::Build)),
            context_window,
            estimated_ctx_tokens,
            total_usage,
            cwd: cfg.cwd,
            auto_approve: cfg.auto_approve,
            has_mcp_servers: !cfg.mcp_servers.is_empty(),
            developer_instructions: cfg.developer_instructions,
            ephemeral: cfg.ephemeral,
        };

        client.initialize().await?;
        let _ = client.refresh_models().await;
        client.start_new_session().await?;

        Ok(client)
    }

    pub fn backend_label(&self) -> &str {
        self.rpc.label()
    }

    pub async fn session_id(&self) -> String {
        self.thread_id.lock().await.clone()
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
                    "clientInfo": {
                        "name": "rustcode",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
                Duration::from_secs(30),
            )
            .await
            .context("Codex app-server initialize handshake failed")?;
        self.rpc.notify("initialized", json!({})).await?;
        Ok(())
    }

    async fn refresh_models(&self) -> Result<()> {
        let res = self
            .rpc
            .request(
                "model/list",
                json!({ "limit": 50 }),
                Duration::from_secs(15),
            )
            .await?;
        if let Some(arr) = res.get("data").and_then(|v| v.as_array()) {
            let models: Vec<ExternalModelOption> = arr
                .iter()
                .filter_map(|m| {
                    let id = m.get("id")?.as_str()?.to_string();
                    let name = m
                        .get("displayName")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    Some(ExternalModelOption { id, name })
                })
                .collect();
            *self.available_models.lock().await = models;
        }
        Ok(())
    }

    fn effective_approval_policy(&self) -> &'static str {
        // Codex refuses MCP tool calls under `approvalPolicy = "never"` instead of sending an
        // elicitation request. When MCP servers are attached, use `"on-request"` so our
        // `ApprovalHandler` (including `AutoApproveHandler` under `--auto`) approves them cleanly.
        if self.auto_approve && !self.has_mcp_servers {
            "never"
        } else {
            "on-request"
        }
    }

    /// Starts a fresh Codex thread (also used by `/clear`).
    pub async fn start_new_session(&self) -> Result<String> {
        let mode = *self.current_mode.lock().await;
        let sandbox = match mode {
            AgentMode::Plan => "read-only",
            AgentMode::Build => "workspace-write",
        };
        let selected_model = self.current_model.lock().await.clone();

        let mut params = json!({
            "cwd": self.cwd.display().to_string(),
            "approvalPolicy": self.effective_approval_policy(),
            "sandbox": sandbox,
            "ephemeral": self.ephemeral,
        });
        if !selected_model.trim().is_empty() {
            params["model"] = json!(selected_model);
        }
        if let Some(instr) = &self.developer_instructions
            && !instr.trim().is_empty()
        {
            params["developerInstructions"] = json!(instr);
        }

        let res = self
            .rpc
            .request("thread/start", params, Duration::from_secs(45))
            .await
            .context("Codex thread/start failed")?;

        let tid = res
            .pointer("/thread/id")
            .and_then(|v| v.as_str())
            .context("Codex thread/start response missing thread.id")?
            .to_string();

        *self.thread_id.lock().await = tid.clone();
        if let Some(m) = res.get("model").and_then(|v| v.as_str())
            && !m.is_empty()
        {
            *self.current_model.lock().await = m.to_string();
        }
        self.estimated_ctx_tokens.store(0, Ordering::SeqCst);
        Ok(tid)
    }

    pub async fn list_sessions(&self) -> Result<Vec<ExternalSessionSummary>> {
        self.list_sessions_scoped(false).await
    }

    pub async fn list_sessions_scoped(
        &self,
        all_workspaces: bool,
    ) -> Result<Vec<ExternalSessionSummary>> {
        let mut params = json!({
            "limit": 25,
            "sortKey": "updated_at",
            "sortDirection": "desc",
        });
        if !all_workspaces {
            params["cwd"] = json!(self.cwd.display().to_string());
        }
        let res = self
            .rpc
            .request("thread/list", params, Duration::from_secs(15))
            .await
            .context("Codex thread/list failed")?;
        Ok(parse_codex_thread_list(&res))
    }

    pub async fn resume_session(&self, id_or_prefix: &str) -> Result<(String, Vec<Message>)> {
        let sessions = self.list_sessions().await.unwrap_or_default();
        let target_id = resolve_external_session_id(&sessions, id_or_prefix)?;

        let mode = *self.current_mode.lock().await;
        let sandbox = match mode {
            AgentMode::Plan => "read-only",
            AgentMode::Build => "workspace-write",
        };
        let selected_model = self.current_model.lock().await.clone();

        let mut params = json!({
            "threadId": target_id,
            "cwd": self.cwd.display().to_string(),
            "approvalPolicy": self.effective_approval_policy(),
            "sandbox": sandbox,
        });
        if !selected_model.trim().is_empty() {
            params["model"] = json!(selected_model);
        }
        if let Some(instr) = &self.developer_instructions
            && !instr.trim().is_empty()
        {
            params["developerInstructions"] = json!(instr);
        }

        let res = self
            .rpc
            .request("thread/resume", params, Duration::from_secs(45))
            .await
            .with_context(|| format!("Codex thread/resume failed for '{target_id}'"))?;

        let tid = res
            .pointer("/thread/id")
            .and_then(|v| v.as_str())
            .unwrap_or(&target_id)
            .to_string();

        *self.thread_id.lock().await = tid.clone();
        if let Some(m) = res.get("model").and_then(|v| v.as_str())
            && !m.is_empty()
        {
            *self.current_model.lock().await = m.to_string();
        }
        self.estimated_ctx_tokens.store(0, Ordering::SeqCst);

        let history = parse_codex_thread_history(res.get("thread").unwrap_or(&Value::Null));
        Ok((tid, history))
    }

    pub async fn set_mode(&self, mode: AgentMode) -> Result<()> {
        *self.current_mode.lock().await = mode;
        Ok(())
    }

    pub async fn set_model(&self, model_id: &str) -> Result<()> {
        *self.current_model.lock().await = model_id.to_string();
        Ok(())
    }

    /// Steers an in-progress Codex turn with an additional user instruction.
    pub async fn steer(&self, text: &str) -> Result<()> {
        let tid = self.session_id().await;
        let Some(turn_id) = self.active_turn_id.lock().await.clone() else {
            bail!("No active Codex turn to steer");
        };
        let _ = self
            .rpc
            .request(
                "turn/steer",
                json!({
                    "threadId": tid,
                    "expectedTurnId": turn_id,
                    "input": [{ "type": "text", "text": text }],
                }),
                Duration::from_secs(15),
            )
            .await?;
        Ok(())
    }

    /// Triggers native server-side compaction on the active Codex thread.
    pub async fn compact(&self) -> Result<()> {
        let tid = self.session_id().await;
        let _ = self
            .rpc
            .request(
                "thread/compact/start",
                json!({ "threadId": tid }),
                Duration::from_secs(60),
            )
            .await?;
        Ok(())
    }

    /// Runs a user turn on the current Codex thread, streaming all deltas, tool calls,
    /// approval prompts, and token usage into `event_tx`.
    pub async fn prompt(
        &self,
        text: &str,
        images: &[ImageAttachment],
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<TokenUsage> {
        let tid = self.session_id().await;
        let mode = *self.current_mode.lock().await;
        let model = self.current_model.lock().await.clone();

        let mut input = vec![json!({ "type": "text", "text": text })];
        for img in images {
            input.push(json!({
                "type": "image",
                "url": format!("data:{};base64,{}", img.mime_type, img.base64_data),
            }));
        }

        let sandbox_policy = match mode {
            AgentMode::Plan => json!({ "type": "readOnly", "networkAccess": false }),
            AgentMode::Build => json!({ "type": "workspaceWrite" }),
        };

        let mut params = json!({
            "threadId": tid,
            "input": input,
            "approvalPolicy": self.effective_approval_policy(),
            "sandboxPolicy": sandbox_policy,
        });
        if !model.trim().is_empty() {
            params["model"] = json!(model);
        }

        let usage_before = self.total_usage.lock().await.clone();
        let (done_tx, done_rx) = oneshot::channel::<Result<String>>();
        *self.turn_done.lock().await = Some(done_tx);
        *self.active_sink.lock().await = Some(event_tx.clone());
        *self.active_turn_id.lock().await = None;

        let started = match self
            .rpc
            .request("turn/start", params, Duration::from_secs(30))
            .await
        {
            Ok(v) => v,
            Err(e) => {
                *self.active_sink.lock().await = None;
                *self.turn_done.lock().await = None;
                return Err(e);
            }
        };

        if let Some(turn_id) = started.pointer("/turn/id").and_then(|v| v.as_str()) {
            *self.active_turn_id.lock().await = Some(turn_id.to_string());
        }

        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                if let Some(turn_id) = self.active_turn_id.lock().await.clone() {
                    let _ = self.rpc.request(
                        "turn/interrupt",
                        json!({ "threadId": tid, "turnId": turn_id }),
                        Duration::from_secs(10),
                    ).await;
                }
                *self.active_sink.lock().await = None;
                *self.turn_done.lock().await = None;
                *self.active_turn_id.lock().await = None;
                let _ = event_tx.send(AgentEvent::Cancelled);
                return Ok(TokenUsage::default());
            }
            res = done_rx => match res {
                Ok(inner) => inner,
                Err(_) => Err(anyhow::anyhow!("Codex turn channel closed")),
            },
        };

        *self.active_sink.lock().await = None;
        *self.active_turn_id.lock().await = None;

        let status = outcome?;
        let usage_after = self.total_usage.lock().await.clone();
        let turn_usage = TokenUsage {
            input_tokens: usage_after
                .input_tokens
                .saturating_sub(usage_before.input_tokens),
            output_tokens: usage_after
                .output_tokens
                .saturating_sub(usage_before.output_tokens),
            cache_read_tokens: usage_after
                .cache_read_tokens
                .saturating_sub(usage_before.cache_read_tokens),
            cache_creation_tokens: usage_after
                .cache_creation_tokens
                .saturating_sub(usage_before.cache_creation_tokens),
        };

        let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
            has_tool_calls: false,
            usage: turn_usage.clone(),
        });
        if status == "interrupted" {
            let _ = event_tx.send(AgentEvent::Cancelled);
        } else {
            let _ = event_tx.send(AgentEvent::TurnCompleted {
                total_usage: turn_usage.clone(),
                steps: 1,
            });
        }
        Ok(turn_usage)
    }
}

struct CodexNotificationCtx {
    sink: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>>,
    turn_done: Arc<Mutex<Option<oneshot::Sender<Result<String>>>>>,
    active_turn_id: Arc<Mutex<Option<String>>>,
    ctx_window: Arc<AtomicUsize>,
    ctx_used: Arc<AtomicUsize>,
    total_usage: Arc<Mutex<TokenUsage>>,
    item_names: HashMap<String, String>,
}

impl CodexNotificationCtx {
    async fn fail_pending_turn(&self) {
        if let Some(tx) = self.turn_done.lock().await.take() {
            let _ = tx.send(Err(anyhow::anyhow!(
                "Codex app-server closed connection unexpectedly"
            )));
        }
    }

    async fn handle(&mut self, method: &str, params: &Value) {
        match method {
            "turn/started" => {
                if let Some(tid) = params.pointer("/turn/id").and_then(|v| v.as_str()) {
                    *self.active_turn_id.lock().await = Some(tid.to_string());
                }
            }
            "item/agentMessage/delta" => {
                if let Some(delta) = params.get("delta").and_then(|v| v.as_str())
                    && !delta.is_empty()
                    && let Some(tx) = self.sink.lock().await.as_ref()
                {
                    let _ = tx.send(AgentEvent::TextDelta(delta.to_string()));
                }
            }
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                if let Some(delta) = params.get("delta").and_then(|v| v.as_str())
                    && !delta.is_empty()
                {
                    let item_id = params.get("itemId").and_then(|v| v.as_str()).unwrap_or("");
                    let name = self
                        .item_names
                        .get(item_id)
                        .cloned()
                        .unwrap_or_else(|| "shell".to_string());
                    if let Some(tx) = self.sink.lock().await.as_ref() {
                        let _ = tx.send(AgentEvent::ToolOutputDelta {
                            tool_name: name,
                            chunk: delta.to_string(),
                        });
                    }
                }
            }
            "item/started" => {
                if let Some(item) = params.get("item")
                    && let Some((id, name, args)) = extract_started_tool_item(item)
                {
                    self.item_names.insert(id.clone(), name.clone());
                    if let Some(tx) = self.sink.lock().await.as_ref() {
                        let _ = tx.send(AgentEvent::ToolCallStarted {
                            call: ToolCall {
                                id,
                                name,
                                arguments: args,
                            },
                            preview: None,
                        });
                    }
                }
            }
            "item/completed" => {
                if let Some(item) = params.get("item")
                    && let Some(result) = extract_completed_tool_item(item, &mut self.item_names)
                    && let Some(tx) = self.sink.lock().await.as_ref()
                {
                    let _ = tx.send(AgentEvent::ToolCallFinished { result });
                }
            }
            "thread/tokenUsage/updated" => {
                if let Some(tu) = params.get("tokenUsage") {
                    if let Some(win) = tu.get("modelContextWindow").and_then(|v| v.as_u64())
                        && win > 0
                    {
                        self.ctx_window.store(win as usize, Ordering::SeqCst);
                    }
                    if let Some(last_total) =
                        tu.pointer("/last/totalTokens").and_then(|v| v.as_u64())
                    {
                        self.ctx_used.store(last_total as usize, Ordering::SeqCst);
                    }
                    if let Some(tot) = tu.get("total") {
                        *self.total_usage.lock().await = parse_codex_token_usage(tot);
                    }
                }
            }
            "turn/completed" => {
                let completed_id = params.pointer("/turn/id").and_then(|v| v.as_str());
                let active_id = self.active_turn_id.lock().await.clone();
                if let (Some(expected), Some(actual)) = (active_id.as_deref(), completed_id)
                    && expected != actual
                {
                    // Ignore delayed `turn/completed` notifications from a previously interrupted turn.
                    return;
                }
                let status = params
                    .pointer("/turn/status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("completed")
                    .to_string();
                let err_msg = params
                    .pointer("/turn/error/message")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                if let Some(tx) = self.turn_done.lock().await.take() {
                    if status == "failed" {
                        let msg = err_msg.unwrap_or_else(|| "Codex turn failed".to_string());
                        let _ = tx.send(Err(anyhow::anyhow!(msg)));
                    } else {
                        let _ = tx.send(Ok(status));
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_codex_thread_list(res: &Value) -> Vec<ExternalSessionSummary> {
    res.get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let id = t.get("id")?.as_str()?.trim();
                    if id.is_empty() {
                        return None;
                    }
                    let title = t
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            t.get("preview")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("(untitled)")
                        .lines()
                        .next()
                        .unwrap_or("(untitled)")
                        .chars()
                        .take(80)
                        .collect();
                    let message_count = t
                        .get("turns")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let updated_at_epoch_secs = t
                        .get("updatedAt")
                        .or_else(|| t.get("recencyAt"))
                        .or_else(|| t.get("createdAt"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let workspace = t
                        .get("cwd")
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

fn parse_codex_thread_history(thread: &Value) -> Vec<Message> {
    let mut out = Vec::new();
    let Some(turns) = thread.get("turns").and_then(|v| v.as_array()) else {
        return out;
    };
    for turn in turns {
        let Some(items) = turn.get("items").and_then(|v| v.as_array()) else {
            continue;
        };
        for item in items {
            match item.get("type").and_then(|v| v.as_str()) {
                Some("userMessage") => {
                    let text: String = item
                        .get("content")
                        .and_then(|v| v.as_array())
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    if !text.trim().is_empty() {
                        out.push(Message::user(text));
                    }
                }
                Some("agentMessage") => {
                    if let Some(text) = item.get("text").and_then(|v| v.as_str())
                        && !text.trim().is_empty()
                    {
                        out.push(Message::assistant(text, Vec::new()));
                    }
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_thread_list_and_history() {
        let list = parse_codex_thread_list(&json!({
            "data": [
                {"id": "thr_1", "name": "Fix resume", "preview": "ignored", "turns": [{}, {}]},
                {"id": "thr_2", "preview": "First line\nSecond line"}
            ]
        }));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "thr_1");
        assert_eq!(list[0].title, "Fix resume");
        assert_eq!(list[0].message_count, 2);
        assert_eq!(list[1].title, "First line");

        let history = parse_codex_thread_history(&json!({
            "turns": [{
                "items": [
                    {"type": "userMessage", "content": [{"type": "text", "text": "hello"}]},
                    {"type": "agentMessage", "text": "world"}
                ]
            }]
        }));
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].content, "hello");
        assert_eq!(history[1].content, "world");
    }

    #[tokio::test]
    async fn codex_notification_ignores_stale_turn_completed_id() {
        let (done_tx, mut done_rx) = oneshot::channel();
        let mut ctx = CodexNotificationCtx {
            sink: Arc::new(Mutex::new(None)),
            turn_done: Arc::new(Mutex::new(Some(done_tx))),
            active_turn_id: Arc::new(Mutex::new(Some("turn-2".to_string()))),
            ctx_window: Arc::new(AtomicUsize::new(0)),
            ctx_used: Arc::new(AtomicUsize::new(0)),
            total_usage: Arc::new(Mutex::new(TokenUsage::default())),
            item_names: HashMap::new(),
        };

        // Late notification from previously interrupted turn-1 must be ignored.
        ctx.handle(
            "turn/completed",
            &json!({ "turn": { "id": "turn-1", "status": "interrupted" } }),
        )
        .await;
        assert!(done_rx.try_recv().is_err());

        // Matching turn-2 resolves cleanly.
        ctx.handle(
            "turn/completed",
            &json!({ "turn": { "id": "turn-2", "status": "completed" } }),
        )
        .await;
        assert_eq!(done_rx.await.unwrap().unwrap(), "completed");
    }
}
