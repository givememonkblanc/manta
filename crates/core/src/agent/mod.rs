mod compact;
mod executor;
mod session;
pub mod subagent;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use anyhow::Result;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use session::TurnSnapshot;
pub use session::UndoOutcome;

use crate::config::{PermissionAction, PermissionPolicy};
use crate::context::{
    estimate_messages_tokens, extract_image_attachments, prune_stale_tool_outputs,
};
use crate::event::AgentEvent;
use crate::hooks::PostEditListener;
use crate::mode::AgentMode;
use crate::provider::{ChatResponse, LlmProvider};
use crate::storage::{CheckpointStore, SessionStore};
use crate::tool::{ApprovalHandler, RiskLevel, ToolContext, ToolRegistry};
use crate::types::{ImageAttachment, Message, TokenUsage, ToolDefinition};

/// Thread-safe handle for injecting mid-turn steering messages while an agent turn is running.
#[derive(Clone, Default)]
pub struct SteeringHandle {
    queue: Arc<std::sync::Mutex<Vec<String>>>,
}

impl SteeringHandle {
    pub fn push(&self, message: impl Into<String>) {
        let msg = message.into();
        if !msg.trim().is_empty() {
            self.queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(msg);
        }
    }

    pub(crate) fn drain(&self) -> Vec<String> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q)
    }
}

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub system_prompt: String,
    pub max_steps: usize,
    pub auto_approve: bool,
    pub mode: AgentMode,
    pub auto_compact: bool,
    pub auto_compact_threshold_tokens: usize,
    pub permission_policy: PermissionPolicy,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            system_prompt: default_coding_system_prompt(),
            max_steps: 40,
            auto_approve: false,
            mode: AgentMode::Build,
            auto_compact: true,
            auto_compact_threshold_tokens: 120_000,
            permission_policy: PermissionPolicy::default(),
        }
    }
}

pub fn default_coding_system_prompt() -> String {
    r#"You are rustcode, a sharp, pragmatic coding agent built in Rust.
You work directly inside the user's workspace using the provided tools.

Guidelines:
- Always inspect relevant files before editing them.
- For exploring unfamiliar or large repositories, prefer targeted `glob_files`, `grep_search`, `git_status`, `git_log`, or `explore_subagent` over repeated sequential `list_dir` calls.
- When the user's request is genuinely ambiguous and multiple distinct targets exist, call `ask_user_question` early instead of reading dozens of unrelated files.
- Use `web_search` for live web queries and `web_fetch` only when you already have a specific URL to read.
- Prefer surgical `edit_file` or multi-file `apply_patch` over rewriting entire files with `write_file`.
- After making code changes, run fast checks first (e.g. `cargo check`) then targeted tests with `run_command` to verify your work.
- If a tool call is rejected by the user or blocked by PLAN mode, respect it and respond accordingly.
- Be concise, accurate, and reply in the same language the user uses."#
        .to_string()
}

pub struct Agent {
    pub(super) provider: Arc<dyn LlmProvider>,
    pub(super) tools: Arc<ToolRegistry>,
    pub(super) approval: Arc<dyn ApprovalHandler>,
    pub(super) context: ToolContext,
    pub(super) config: AgentConfig,
    pub(super) history: Vec<Message>,
    pub(super) session_usage: TokenUsage,
    pub(super) session_id: String,
    pub(super) session_store: Option<Arc<dyn SessionStore>>,
    pub(super) checkpoint_store: Option<Arc<dyn CheckpointStore>>,
    undo_stack: Vec<TurnSnapshot>,
    redo_stack: Vec<(TurnSnapshot, Vec<Message>)>,
    pub(super) post_edit_listeners: Vec<Arc<dyn PostEditListener>>,
    steering: SteeringHandle,
    last_auto_compact_len: usize,
}

impl Agent {
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        tools: Arc<ToolRegistry>,
        approval: Arc<dyn ApprovalHandler>,
        context: ToolContext,
        config: AgentConfig,
    ) -> Self {
        let short_id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        Self {
            provider,
            tools,
            approval,
            context,
            config,
            history: Vec::new(),
            session_usage: TokenUsage::default(),
            session_id: short_id,
            session_store: None,
            checkpoint_store: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            post_edit_listeners: Vec::new(),
            steering: SteeringHandle::default(),
            last_auto_compact_len: 0,
        }
    }

    /// Returns a shareable handle for injecting mid-turn steering messages while a turn is running.
    pub fn steering_handle(&self) -> SteeringHandle {
        self.steering.clone()
    }

    /// Queues a user steering message to be folded into the active turn at the next step boundary.
    pub fn push_steering(&self, message: impl Into<String>) {
        self.steering.push(message);
    }

    fn drain_steering(&mut self, event_tx: &mpsc::UnboundedSender<AgentEvent>) -> bool {
        let pending = self.steering.drain();
        if pending.is_empty() {
            return false;
        }
        let combined = pending.join("\n");
        let _ = event_tx.send(AgentEvent::Status(format!(
            "Mid-turn steering applied: {}",
            combined.lines().next().unwrap_or("")
        )));
        self.history.push(Message::user(combined));
        true
    }

    pub fn with_post_edit_listener(mut self, listener: Arc<dyn PostEditListener>) -> Self {
        self.post_edit_listeners.push(listener);
        self
    }

    pub fn with_session_store(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.session_store = Some(store);
        self
    }

    pub fn with_checkpoint_store(mut self, store: Arc<dyn CheckpointStore>) -> Self {
        self.checkpoint_store = Some(store);
        self
    }

    pub fn set_provider(&mut self, provider: Arc<dyn LlmProvider>) {
        self.provider = provider;
    }

    pub fn provider(&self) -> &Arc<dyn LlmProvider> {
        &self.provider
    }

    pub fn auto_approve(&self) -> bool {
        self.config.auto_approve
    }

    pub fn set_auto_approve(&mut self, enabled: bool) {
        self.config.auto_approve = enabled;
    }

    pub fn mode(&self) -> AgentMode {
        self.config.mode
    }

    pub fn set_mode(&mut self, mode: AgentMode) {
        self.config.mode = mode;
    }

    pub fn session_usage(&self) -> &TokenUsage {
        &self.session_usage
    }

    pub fn workspace_root(&self) -> &std::path::Path {
        &self.context.workspace_root
    }

    /// Runs a full conversational turn (potentially multiple LLM -> tool -> LLM steps).
    pub async fn run_turn(
        &mut self,
        user_input: impl Into<String>,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<()> {
        self.run_turn_cancellable(user_input, event_tx, CancellationToken::new())
            .await
    }

    /// Runs a full conversational turn with cooperative cancellation (`Ctrl+C`).
    pub async fn run_turn_cancellable(
        &mut self,
        user_input: impl Into<String>,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.run_turn_cancellable_with_images(user_input, Vec::new(), event_tx, cancel)
            .await
    }

    /// Runs a full conversational turn with explicit image attachments (e.g. from ACP clients)
    /// in addition to `@image.png` mentions extracted from the prompt text.
    pub async fn run_turn_cancellable_with_images(
        &mut self,
        user_input: impl Into<String>,
        extra_images: Vec<ImageAttachment>,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let est_tokens = estimate_messages_tokens(&self.history);
        if est_tokens >= self.config.auto_compact_threshold_tokens
            && self.history.len() >= 4
            && self.history.len() > self.last_auto_compact_len
        {
            if self.config.auto_compact {
                let _ = event_tx.send(AgentEvent::Status(format!(
                    "Auto-compacting context (~{} est. tokens >= threshold {})...",
                    est_tokens, self.config.auto_compact_threshold_tokens
                )));
                match self.compact(event_tx.clone()).await {
                    Ok(_) => {
                        self.last_auto_compact_len = self.history.len();
                    }
                    Err(err) => {
                        let _ = event_tx
                            .send(AgentEvent::Status(format!("Auto-compact skipped: {err:#}")));
                    }
                }
            } else {
                let _ = event_tx.send(AgentEvent::Status(format!(
                    "Context is large (~{} est. tokens). Run /compact to summarize history.",
                    est_tokens
                )));
            }
        }

        let input_str = user_input.into();
        let history_len_before = self.history.len();
        self.redo_stack.clear();

        let mut images = extract_image_attachments(&self.context.workspace_root, &input_str);
        images.extend(extra_images);
        if !images.is_empty() {
            let labels: Vec<&str> = images.iter().map(|i| i.label.as_str()).collect();
            let _ = event_tx.send(AgentEvent::Status(format!(
                "Attached {} image(s): {}",
                images.len(),
                labels.join(", ")
            )));
        }
        self.history
            .push(Message::user_with_images(input_str.clone(), images));

        let tool_defs = self.tools.definitions();
        let max_steps = self.config.max_steps.max(1);
        let mut turn_usage = TokenUsage::default();
        let turn_id = format!("turn_{}", uuid::Uuid::new_v4().simple());
        let mut turn_captured_any = false;

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<(String, String)>();
        let out_fwd_tx = event_tx.clone();
        let output_forwarder = tokio::spawn(async move {
            while let Some((tool_name, chunk)) = out_rx.recv().await {
                let _ = out_fwd_tx.send(AgentEvent::ToolOutputDelta { tool_name, chunk });
            }
        });
        let exec_ctx = self
            .context
            .with_output_sender(out_tx)
            .with_cancellation(cancel.child_token());

        let mut final_steps: Option<usize> = None;
        let mut turn_err: Option<anyhow::Error> = None;

        for step in 1..=max_steps {
            if cancel.is_cancelled() {
                let _ = event_tx.send(AgentEvent::Cancelled);
                break;
            }

            let projected_history = prune_stale_tool_outputs(&self.history, 2, 2000);
            let response = match self
                .stream_with_cancel(
                    &self.config.system_prompt,
                    &projected_history,
                    &tool_defs,
                    &event_tx,
                    &cancel,
                )
                .await
            {
                Ok(Some(resp)) => resp,
                Ok(None) => {
                    let _ = event_tx.send(AgentEvent::Cancelled);
                    break;
                }
                Err(err) => {
                    turn_err = Some(err);
                    break;
                }
            };

            turn_usage.add(&response.usage);
            self.session_usage.add(&response.usage);

            let has_tool_calls = !response.tool_calls.is_empty();

            // Guard against reasoning/vision models occasionally returning an empty delta right after tool results.
            if !has_tool_calls && response.content.trim().is_empty() && step > 1 {
                let _ = event_tx.send(AgentEvent::Status(
                    "Model returned empty reply after tool output — requesting final response..."
                        .to_string(),
                ));
                let mut nudge_history = prune_stale_tool_outputs(&self.history, 2, 2000);
                nudge_history.push(Message::user(
                    "Please provide your clear, direct final response to the user based on the tool results above.",
                ));
                match self
                    .stream_with_cancel(
                        &self.config.system_prompt,
                        &nudge_history,
                        &[],
                        &event_tx,
                        &cancel,
                    )
                    .await
                {
                    Ok(Some(retry_resp)) => {
                        turn_usage.add(&retry_resp.usage);
                        self.session_usage.add(&retry_resp.usage);
                        let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
                            has_tool_calls: false,
                            usage: retry_resp.usage,
                        });
                        self.history
                            .push(Message::assistant(retry_resp.content, Vec::new()));
                        final_steps = Some(step);
                    }
                    Ok(None) => {
                        let _ = event_tx.send(AgentEvent::Cancelled);
                    }
                    Err(_) => {
                        final_steps = Some(step);
                    }
                }
                break;
            }

            let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
                has_tool_calls,
                usage: response.usage.clone(),
            });

            self.history.push(Message::assistant(
                response.content,
                response.tool_calls.clone(),
            ));

            if !has_tool_calls {
                // If the user sent a mid-turn steering message while this response streamed,
                // fold it in and continue the turn instead of stopping early.
                if self.drain_steering(&event_tx) {
                    continue;
                }
                final_steps = Some(step);
                break;
            }

            let can_parallel = response.tool_calls.len() > 1
                && response.tool_calls.iter().all(|c| {
                    let is_readonly = self
                        .tools
                        .get(&c.name)
                        .map(|t| t.risk_level() == RiskLevel::ReadOnly)
                        .unwrap_or(false);
                    let policy_ok = !matches!(
                        self.config
                            .permission_policy
                            .evaluate(&c.name, &c.arguments),
                        Some(PermissionAction::Deny | PermissionAction::Ask)
                    );
                    is_readonly && policy_ok
                });

            let cancelled = if can_parallel {
                let _ = event_tx.send(AgentEvent::Status(format!(
                    "Running {} read-only tools in parallel...",
                    response.tool_calls.len()
                )));
                self.execute_parallel_readonly(response.tool_calls, &exec_ctx, &event_tx, &cancel)
                    .await
            } else {
                self.execute_sequential(
                    response.tool_calls,
                    &turn_id,
                    &mut turn_captured_any,
                    &exec_ctx,
                    &event_tx,
                    &cancel,
                )
                .await
            };

            if cancelled {
                let _ = event_tx.send(AgentEvent::Cancelled);
                break;
            }
            // Fold any mid-turn user steering messages right after tool execution completes.
            self.drain_steering(&event_tx);
        }

        // If the loop exhausted max_steps cleanly without error or cancellation, synthesize a final answer.
        if final_steps.is_none() && turn_err.is_none() && !cancel.is_cancelled() {
            let _ = event_tx.send(AgentEvent::Status(format!(
                "Reached maximum agent steps ({max_steps}) — synthesizing final answer..."
            )));
            let synth_system = format!(
                "{}\n\n[FINAL STEP] You have reached the tool-step budget. Do NOT call any tools. \
                 Synthesize the best, clearest answer from the evidence gathered so far and note any remaining items.",
                self.config.system_prompt
            );
            let projected_history = prune_stale_tool_outputs(&self.history, 2, 2000);
            match self
                .stream_with_cancel(&synth_system, &projected_history, &[], &event_tx, &cancel)
                .await
            {
                Ok(Some(resp)) => {
                    turn_usage.add(&resp.usage);
                    self.session_usage.add(&resp.usage);
                    let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
                        has_tool_calls: false,
                        usage: resp.usage,
                    });
                    self.history
                        .push(Message::assistant(resp.content, Vec::new()));
                    final_steps = Some(max_steps);
                }
                Ok(None) => {
                    let _ = event_tx.send(AgentEvent::Cancelled);
                }
                Err(_) => {
                    final_steps = Some(max_steps);
                }
            }
        }

        let snap = TurnSnapshot {
            turn_id,
            history_len_before,
            user_prompt: input_str,
            has_file_checkpoint: turn_captured_any,
        };
        let completion = if turn_err.is_none() && !cancel.is_cancelled() {
            Some((turn_usage, final_steps.unwrap_or(max_steps)))
        } else {
            None
        };
        self.finalize_turn(snap, exec_ctx, output_forwarder, completion, &event_tx)
            .await;

        if let Some(err) = turn_err {
            return Err(err);
        }
        Ok(())
    }

    async fn stream_with_cancel(
        &self,
        system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Option<ChatResponse>> {
        let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<String>();
        let fwd_tx = event_tx.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(chunk) = delta_rx.recv().await {
                let _ = fwd_tx.send(AgentEvent::TextDelta(chunk));
            }
        });

        let stream_future = self
            .provider
            .stream_chat(system_prompt, messages, tools, delta_tx);

        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                forwarder.abort();
                return Ok(None);
            }
            r = stream_future => r,
        };

        let _ = forwarder.await;
        res.map(Some)
    }

    async fn finalize_turn(
        &mut self,
        snap: TurnSnapshot,
        exec_ctx: ToolContext,
        output_forwarder: tokio::task::JoinHandle<()>,
        completion: Option<(TokenUsage, usize)>,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        self.undo_stack.push(snap);
        self.persist_session().await;
        drop(exec_ctx);
        let _ = output_forwarder.await;
        if let Some((total_usage, steps)) = completion {
            let _ = event_tx.send(AgentEvent::TurnCompleted { total_usage, steps });
        }
    }
}
