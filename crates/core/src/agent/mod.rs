pub mod budget;
mod compact;
mod context;
mod executor;
mod graph;
pub mod ledger;
use ledger::{ExecutionLedger, RunOutcome};
mod progress;
mod session;
pub mod subagent;
#[cfg(test)]
mod tests;
mod verdict;
mod verify;
pub use verdict::{VerifyFailure, VerifyFailureKind};

use std::sync::Arc;

use anyhow::Result;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use session::TurnSnapshot;
pub use session::UndoOutcome;

use crate::config::{PermissionAction, PermissionPolicy};
use crate::context::{estimate_messages_tokens, extract_image_attachments};
use crate::event::AgentEvent;
use crate::hooks::PostEditListener;
use crate::mode::AgentMode;
use crate::provider::{ChatResponse, InvalidToolBatch, LlmProvider};
use crate::storage::{CheckpointStore, SessionStore};
use crate::tool::{ApprovalHandler, RiskLevel, ToolContext, ToolRegistry};
use crate::types::{ImageAttachment, Message, TokenUsage, ToolDefinition};

/// The provider ended twice without text or a tool call. This says nothing about prior writes.
#[derive(Debug)]
pub struct EmptyModelResponse;

impl std::fmt::Display for EmptyModelResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Model returned no text or tool calls after retry")
    }
}

impl std::error::Error for EmptyModelResponse {}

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
    pub budget: budget::Limits,
    pub system_prompt: String,
    /// Load workspace memory at the start of each turn. Off for isolated agents.
    pub project_memory: bool,
    pub max_steps: usize,
    pub verification_command: Option<String>,
    pub auto_approve: bool,
    pub mode: AgentMode,
    pub auto_compact: bool,
    pub auto_compact_threshold_tokens: usize,
    pub permission_policy: PermissionPolicy,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            budget: Default::default(),
            system_prompt: default_coding_system_prompt(),
            project_memory: false,
            max_steps: 40,
            verification_command: None,
            auto_approve: false,
            mode: AgentMode::Build,
            auto_compact: true,
            auto_compact_threshold_tokens: 120_000,
            permission_policy: PermissionPolicy::default(),
        }
    }
}

pub fn default_coding_system_prompt() -> String {
    r#"You are Manta (만타), a coding agent built in Rust.
When asked your name, introduce yourself as Manta (만타), even if an earlier reply used a different name.
Your model, provider, internal package names, and tool metadata are separate from your identity.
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
    ledger: ExecutionLedger,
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
            ledger: Default::default(),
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

    pub fn set_tools(&mut self, tools: Arc<ToolRegistry>) {
        self.tools = tools;
    }

    pub fn add_permission_rule(&mut self, rule: crate::domain::config::PermissionRule) {
        self.config.permission_policy.rules.push(rule);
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
        let token = cancel.child_token();
        budget::scope(
            self.config.budget.clone(),
            token.clone(),
            self.run_claimed_turn(user_input.into(), extra_images, event_tx, token),
        )
        .await
    }

    async fn run_claimed_turn(
        &mut self,
        user_input: String,
        extra_images: Vec<ImageAttachment>,
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let verify = self.config.verification_command.clone();
        if verify.is_some() {
            anyhow::ensure!(
                self.config.mode == AgentMode::Build,
                "Verification requires BUILD mode"
            );
        }
        let _lease = self.claim_session().await?;
        self.ledger.run_id = ledger::new_id();
        self.ledger.outcome = RunOutcome::Incomplete;
        self.ledger.checks = 0;
        self.ledger.usage = Default::default();
        self.ledger.acceptance_sha256 = verify.as_ref().map(|s| ledger::sha256(s.as_bytes()));
        let interrupted = self
            .history
            .last()
            .is_some_and(|m| !m.uncertain_mutations.is_empty());
        let recovery_start = std::time::Instant::now();
        let recovered_group = self.reconcile_last_file().await;
        if interrupted {
            let _ = event_tx.send(AgentEvent::RecoveryChecked {
                confirmed: recovered_group.is_some(),
                ms: recovery_start.elapsed().as_millis(),
            });
        }
        if recovered_group.is_some() {
            let _ = event_tx.send(AgentEvent::Status(
                "Verified the interrupted file change on disk.".into(),
            ));
        }
        let est_tokens = estimate_messages_tokens(&self.history);
        if recovered_group.is_none()
            && est_tokens >= self.config.auto_compact_threshold_tokens
            && self.history.len() >= 4
            && self.history.len() > self.last_auto_compact_len
        {
            if self.config.auto_compact {
                let _ = event_tx.send(AgentEvent::Status(format!(
                    "Auto-compacting context (~{} est. tokens >= threshold {})...",
                    est_tokens, self.config.auto_compact_threshold_tokens
                )));
                let compacted = tokio::select! {
                    biased;
                    _=cancel.cancelled()=>Err(anyhow::anyhow!("Compaction cancelled")),
                    res=self.compact_claimed(event_tx.clone(), &user_input)=>res,
                };
                match compacted {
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

        self.ledger = self.ledger.snapshot(&self.history);
        let first_graph = self.ledger.graphs.len();
        let input_str = user_input;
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

        let mut tool_defs = match self.config.mode {
            AgentMode::Build => self.tools.definitions(),
            AgentMode::Plan => self
                .tools
                .filtered(|t| AgentMode::Plan.allows_risk(t.risk_level()))
                .definitions(),
        };
        let graph_enabled = graph::offer(&mut tool_defs);
        let mut progress = progress::Progress::default();
        let max_steps = self.config.max_steps.max(1);
        let mut turn_usage = TokenUsage::default();
        let mut snap = TurnSnapshot {
            turn_id: format!("turn_{}", uuid::Uuid::new_v4().simple()),
            history_len_before,
            completed_mutations: 0,
            replay_from: recovered_group.unwrap_or(history_len_before),
            recovered_call: recovered_group.and_then(|group| {
                Some((
                    self.history[group].tool_calls.last()?.clone(),
                    self.history
                        .get(history_len_before.checked_sub(1)?)?
                        .tool_result
                        .clone()?,
                ))
            }),
            user_prompt: input_str,
            has_file_checkpoint: false,
        };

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

        let mut checks = verify::CheckProgress::default();
        let mut repaired_batch = false;
        let mut turn_prompt = self.config.system_prompt.clone();
        if self.config.project_memory {
            let memory =
                crate::context::project_memory_for(&self.context.workspace_root, &snap.user_prompt);
            if !memory.is_empty() {
                turn_prompt.push_str("\n\n");
                turn_prompt.push_str(&memory);
            }
        }
        let base_len = turn_prompt.len();
        let mut final_steps: Option<usize> = None;
        let mut last_inference_step = None;
        let mut turn_err: Option<anyhow::Error> = None;

        'steps: for step in 1..=max_steps {
            if cancel.is_cancelled() {
                let _ = event_tx.send(AgentEvent::Cancelled);
                break;
            }

            let mut projected_history =
                context::Projection::new(&self.history, history_len_before, &self.ledger);
            if let Some(feedback) = progress.feedback() {
                projected_history.messages.push(Message::user(feedback));
            }
            // Transient execution context must not displace steering or become a saved user instruction.
            turn_prompt.truncate(base_len);
            if let Some(reminder) = budget::reminder(max_steps - step + 1, verify.is_some()) {
                turn_prompt.push('\n');
                turn_prompt.push_str(&reminder);
                if self.config.mode == AgentMode::Build
                    && verify.is_none()
                    && progress.edited_without_command()
                {
                    turn_prompt.push_str(" The latest file edit had no subsequent successful command in its batch. Run a focused check only if permitted and within budget. State what remains unverified.");
                }
            }
            let mut offered_tools = tool_defs.as_slice();
            let mut retried = false;
            let mut response = loop {
                let reply = match self
                    .stream_with_cancel(
                        &turn_prompt,
                        &mut projected_history,
                        offered_tools,
                        &event_tx,
                        &cancel,
                    )
                    .await
                {
                    Ok(Some(reply)) => reply,
                    Ok(None) => {
                        let _ = event_tx.send(AgentEvent::Cancelled);
                        break 'steps;
                    }
                    Err(err) => {
                        if let Some(bad) = err.downcast_ref::<InvalidToolBatch>() {
                            turn_usage.add(&bad.0);
                            self.session_usage.add(&bad.0);
                            if !offered_tools.is_empty() && !repaired_batch && !retried {
                                repaired_batch = true;
                                let _ = event_tx.send(AgentEvent::Status(
                                    "Rejected malformed tool batch before dispatch. Requesting one correction.".into(),
                                ));
                                projected_history.messages.push(Message::user("The entire last tool batch was discarded before execution. Resend the intended action with a tool name and a valid JSON object per call. Escape quotes and newlines. Keep large edits small and do not repeat earlier successful actions."));
                                continue;
                            }
                        }
                        turn_err = Some(err);
                        break 'steps;
                    }
                };
                turn_usage.add(&reply.usage);
                self.session_usage.add(&reply.usage);
                if retried && step > 1 && !reply.tool_calls.is_empty() {
                    turn_err = Some(anyhow::anyhow!(
                        "Model requested a tool when none were offered"
                    ));
                    break 'steps;
                }
                if !reply.tool_calls.is_empty() || !reply.content.trim().is_empty() {
                    break reply;
                }
                if retried {
                    turn_err = Some(EmptyModelResponse.into());
                    break 'steps;
                }
                retried = true;
                let _ = event_tx.send(AgentEvent::Status(
                    "Empty model response; retrying once.".into(),
                ));
                if step > 1 {
                    projected_history.messages.push(Message::user("Please provide your clear, direct final response to the user based on the tool results above."));
                    offered_tools = &[];
                }
            };
            let has_tool_calls = !response.tool_calls.is_empty();
            if !has_tool_calls && let Some(command) = verify.as_deref() {
                if self.drain_steering(&event_tx) {
                    continue;
                }
                match self
                    .check_acceptance(
                        command,
                        &mut checks,
                        &mut snap,
                        &exec_ctx,
                        &event_tx,
                        &cancel,
                    )
                    .await
                {
                    Ok(true) => {}
                    Ok(false) if step < max_steps && checks.attempts < verify::MAX_CHECKS => {
                        self.history.push(Message::user("The requested acceptance check failed. Diagnose its output and repair the work. Keep the acceptance criteria intact. The same command will be checked again before completion."));
                        match self.repair_baseline(&cancel).await {
                            Ok(baseline) => {
                                checks.last_failure = Some((snap.completed_mutations, baseline))
                            }
                            Err(err) => {
                                turn_err = Some(err);
                                break;
                            }
                        }
                        continue;
                    }
                    Ok(false) => {
                        turn_err = Some(VerifyFailure::error(
                            VerifyFailureKind::CheckFailed,
                            format!(
                                "Acceptance check failed after {} check(s); repair budget exhausted",
                                checks.attempts
                            ),
                        ));
                        break;
                    }
                    Err(err) => {
                        turn_err = Some(err);
                        break;
                    }
                }
            }
            if verify.is_some() && !response.content.is_empty() {
                let _ = event_tx.send(AgentEvent::TextDelta(response.content.clone()));
            }
            let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
                has_tool_calls,
                usage: response.usage.clone(),
            });
            let is_graph =
                graph_enabled && response.tool_calls.iter().any(|c| c.name == graph::NAME);
            let mut graph_request = None;
            let schedule = if is_graph {
                let mut calls = response.tool_calls.clone();
                graph::prepare(&mut calls, &tool_defs, &self.ledger, &self.tools).and_then(
                    |(original, parents)| {
                        progress.check_replay(&calls, &self.history, &self.tools)?;
                        graph_request = Some(Box::new(original));
                        response.tool_calls = calls;
                        Ok(parents)
                    },
                )
            } else {
                Ok(vec![vec![]; response.tool_calls.len()])
            };
            let group = self.history.len();
            self.history.push(Message::assistant(
                response.content,
                response.tool_calls.clone(),
            ));

            if !has_tool_calls {
                if self.drain_steering(&event_tx) {
                    continue;
                }
                final_steps = Some(step);
                break;
            }

            // Persist the full plan in the pre-dispatch journal, including the unstarted tail.
            self.history[group].graph_request = graph_request;
            if self.history[group].graph_request.is_some() {
                self.ledger = self.ledger.snapshot(&self.history);
                let plan = self.ledger.graphs.last().unwrap();
                if self.ledger.graphs.len() == first_graph + 1 {
                    self.ledger.run_id.clone_from(&plan.run_id);
                }
                for node in &plan.nodes {
                    let _ = event_tx.send(AgentEvent::GraphNode {
                        call_id: graph::node_call_id(&plan.request.id, &node.node_id),
                        run_id: plan.run_id.clone(),
                        plan_rev: plan.plan_rev,
                        operation_id: node.operation_id.clone(),
                        attempt_id: node.attempt_id.clone(),
                    });
                }
            }
            let cancelled = self
                .execute_schedule(
                    &response.tool_calls,
                    schedule,
                    &mut snap,
                    &exec_ctx,
                    &event_tx,
                    &cancel,
                )
                .await;
            if is_graph {
                self.ledger = self.ledger.snapshot(&self.history);
            }
            if cancelled {
                let _ = event_tx.send(AgentEvent::Cancelled);
                break;
            }
            // Save only complete tool-call/result groups so a resumed provider gets valid history.
            if self.session_store.is_some()
                && (is_graph
                    || response.tool_calls.iter().any(|c| {
                        self.tools
                            .get(&c.name)
                            .is_some_and(|t| t.risk_level() != RiskLevel::ReadOnly)
                    }))
                && let Err(err) = self.persist_session_including_empty().await
            {
                let _ = event_tx.send(AgentEvent::Status(format!(
                    "Could not save tool results for resume: {err:#}"
                )));
            }
            if let Err(err) = progress.observe(&self.history, group, &self.tools) {
                turn_err = Some(err);
                break;
            }
            if let Some(feedback) = progress.feedback() {
                let _ = event_tx.send(AgentEvent::Status(feedback));
            }
            // Fold any mid-turn user steering messages right after tool execution completes.
            let steered = self.drain_steering(&event_tx);
            if verify.is_some() && budget::inference_spent() {
                if steered {
                    turn_err = Some(anyhow::anyhow!("No model budget remains to apply steering"));
                } else if !self.history[group + 1..].iter().all(executor::succeeded) {
                    turn_err = Some(anyhow::anyhow!(
                        "The last tool batch failed or was denied and no model budget remains"
                    ));
                } else {
                    last_inference_step = Some(step);
                }
                break;
            }
        }

        if final_steps.is_none()
            && turn_err.is_none()
            && !cancel.is_cancelled()
            && let Some(command) = verify.as_deref()
        {
            match self
                .check_acceptance(
                    command,
                    &mut checks,
                    &mut snap,
                    &exec_ctx,
                    &event_tx,
                    &cancel,
                )
                .await
            {
                Ok(true) => {
                    if let Some(step) = last_inference_step {
                        if self.drain_steering(&event_tx) {
                            turn_err =
                                Some(anyhow::anyhow!("No model budget remains to apply steering"));
                        } else {
                            final_steps = Some(step);
                        }
                    }
                }
                Ok(false) => {
                    turn_err = Some(VerifyFailure::error(
                        VerifyFailureKind::CheckFailed,
                        "Acceptance check failed at the step limit",
                    ))
                }
                Err(err) => turn_err = Some(err),
            }
        }

        let exhausted = final_steps.is_none();
        // If the loop exhausted max_steps cleanly without error or cancellation, synthesize a final answer.
        if final_steps.is_none() && turn_err.is_none() && !cancel.is_cancelled() {
            let _ = event_tx.send(AgentEvent::Status(format!(
                "Reached maximum agent steps ({max_steps}) — synthesizing final answer..."
            )));
            let synth_system = format!(
                "{}\n\n[FINAL STEP] You have reached the tool-step budget. Do NOT call any tools. \
                 Synthesize the best, clearest answer from the evidence gathered so far and note any remaining items.",
                &turn_prompt[..base_len]
            );
            let mut projected_history =
                context::Projection::new(&self.history, history_len_before, &self.ledger);
            match self
                .stream_with_cancel(
                    &synth_system,
                    &mut projected_history,
                    &[],
                    &event_tx,
                    &cancel,
                )
                .await
            {
                Ok(Some(resp)) => {
                    turn_usage.add(&resp.usage);
                    self.session_usage.add(&resp.usage);
                    if resp.content.trim().is_empty() || !resp.tool_calls.is_empty() {
                        turn_err = Some(anyhow::anyhow!(
                            "Model did not provide a final text response"
                        ));
                    } else {
                        if verify.is_some() {
                            let _ = event_tx.send(AgentEvent::TextDelta(resp.content.clone()));
                        }
                        let _ = event_tx.send(AgentEvent::AssistantMessageEnd {
                            has_tool_calls: false,
                            usage: resp.usage,
                        });
                        self.history
                            .push(Message::assistant(resp.content, Vec::new()));
                        final_steps = Some(max_steps);
                    }
                }
                Ok(None) => {
                    let _ = event_tx.send(AgentEvent::Cancelled);
                }
                Err(err) => {
                    turn_err = Some(err);
                }
            }
        }

        self.ledger.usage = budget::usage();
        self.ledger.checks = checks.attempts;
        let unknown = self
            .history
            .iter()
            .any(|m| !m.uncertain_mutations.is_empty());
        let plans = &self.ledger.graphs[first_graph..];
        let pending = plans.iter().any(|g| {
            g.nodes
                .iter()
                .any(|n| n.state != ledger::NodeState::Completed)
                && !plans.iter().any(|child| child.follows(g))
        });
        self.ledger.outcome = if unknown {
            RunOutcome::UnknownEffect
        } else if turn_err.is_some() || cancel.is_cancelled() || pending {
            RunOutcome::Incomplete
        } else if verify.is_some() && checks.attempts > 0 {
            RunOutcome::Verified
        } else if exhausted || progress.unresolved() {
            RunOutcome::Incomplete
        } else {
            RunOutcome::TurnFinished
        };
        if verify.is_some()
            && turn_err.is_none()
            && !cancel.is_cancelled()
            && self.ledger.outcome != RunOutcome::Verified
        {
            turn_err = Some(VerifyFailure::error(
                VerifyFailureKind::Incomplete,
                "Unresolved operations prevent verified completion",
            ));
        }
        if last_inference_step.is_some() && self.ledger.outcome == RunOutcome::Verified {
            let summary =
                "The requested acceptance check passed. The model budget is exhausted.".to_owned();
            self.history
                .push(Message::assistant(summary.clone(), Vec::new()));
            let _ = event_tx.send(AgentEvent::TextDelta(summary));
        }
        let completion = if turn_err.is_none() && !cancel.is_cancelled() {
            Some((turn_usage, final_steps.unwrap_or(max_steps)))
        } else {
            None
        };
        self.finalize_turn(
            snap,
            exec_ctx,
            output_forwarder,
            completion,
            turn_err.is_none(),
            &event_tx,
        )
        .await?;

        if verify.is_some() && cancel.is_cancelled() {
            return Err(VerifyFailure::error(
                VerifyFailureKind::Incomplete,
                "Verified run cancelled",
            ));
        }
        if let Some(err) = turn_err {
            return Err(err);
        }
        Ok(())
    }

    fn can_parallel_read(&self, call: &crate::types::ToolCall) -> bool {
        self.tools
            .get(&call.name)
            .is_some_and(|t| t.risk_level() == RiskLevel::ReadOnly)
            && !matches!(
                self.config
                    .permission_policy
                    .evaluate(&call.name, &call.arguments),
                Some(PermissionAction::Deny | PermissionAction::Ask)
            )
    }

    async fn stream_with_cancel(
        &self,
        system_prompt: &str,
        projection: &mut context::Projection,
        tools: &[ToolDefinition],
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
        cancel: &CancellationToken,
    ) -> Result<Option<ChatResponse>> {
        let limit = budget::context_limit(&self.config.budget);
        let (before, after) = projection.fit(context::overhead(system_prompt, tools), limit)?;
        if before != after {
            let _ = event_tx.send(AgentEvent::Status(format!(
                "Context selection: ~{before} -> ~{after} input tokens (limit {limit})"
            )));
        }
        budget::model_attempt()?;
        let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<String>();
        let fwd_tx = event_tx.clone();
        let stream_immediately = self.config.verification_command.is_none();
        let forwarder = tokio::spawn(async move {
            while let Some(chunk) = delta_rx.recv().await {
                if stream_immediately {
                    let _ = fwd_tx.send(AgentEvent::TextDelta(chunk));
                }
            }
        });

        let started = std::time::Instant::now();
        let stream_future =
            self.provider
                .stream_chat(system_prompt, &projection.messages, tools, delta_tx);
        let stream_future = crate::provider::REQUEST_IDS.scope(Default::default(), stream_future);
        tokio::pin!(stream_future);

        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                forwarder.abort();
                Ok(None)
            }
            r = &mut stream_future => r.map(Some),
        };
        let reply = res.as_ref().ok().and_then(Option::as_ref);
        let usage = reply.map(|r| &r.usage).or_else(|| {
            res.as_ref()
                .err()?
                .downcast_ref::<InvalidToolBatch>()
                .map(|b| &b.0)
        });
        let _ = event_tx.send(AgentEvent::ModelRequest {
            request_ids: stream_future
                .as_mut()
                .take_value()
                .unwrap_or_default()
                .into_inner(),
            failed: res.is_err(),
            ms: started.elapsed().as_millis(),
            usage: usage.cloned(),
            calls: reply.map_or(0, |r| r.tool_calls.len()),
            available: tools.len(),
            cancelled: matches!(res, Ok(None)),
        });
        let _ = forwarder.await;
        if let Some(usage) = usage {
            budget::tokens(usage)?;
        }
        res
    }

    async fn finalize_turn(
        &mut self,
        mut snap: TurnSnapshot,
        exec_ctx: ToolContext,
        output_forwarder: tokio::task::JoinHandle<()>,
        completion: Option<(TokenUsage, usize)>,
        emit_incomplete_status: bool,
        event_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> Result<()> {
        snap.recovered_call = None;
        self.undo_stack.push(snap);
        let saved = self.persist_session_including_empty().await;
        drop(exec_ctx);
        let _ = output_forwarder.await;
        saved?;
        match self.ledger.outcome {
            RunOutcome::Incomplete if emit_incomplete_status => {
                let _ = event_tx.send(AgentEvent::Status(
                    "Incomplete: unresolved work or execution limit.".into(),
                ));
            }
            RunOutcome::UnknownEffect => {
                let _ = event_tx.send(AgentEvent::Status(
                    "Unconfirmed external effect. Inspect the target before retrying.".into(),
                ));
            }
            _ => {}
        }
        let _ = event_tx.send(AgentEvent::RunState {
            run_id: self.ledger.run_id.clone(),
            outcome: self.ledger.outcome,
            usage: self.ledger.usage.clone(),
        });
        if let Some((total_usage, steps)) = completion {
            let _ = event_tx.send(AgentEvent::TurnCompleted { total_usage, steps });
        }
        Ok(())
    }
}
