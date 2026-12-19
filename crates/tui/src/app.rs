use std::collections::VecDeque;
use std::time::Instant;

use async_trait::async_trait;
use rustcode_core::{
    AgentEvent, AgentMode, ApprovalDecision, ApprovalHandler, Message, RiskLevel, Role, TokenUsage,
    ToolCall, UserPrompter, UserQuestion,
};
use tokio::sync::{mpsc, oneshot};

use crate::input::{CompletionItem, InputBuffer, compute_completions};

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRunStatus {
    Running,
    Done,
    Error,
    Rejected,
}

#[derive(Debug, Clone)]
pub enum ChatEntry {
    User(String),
    Assistant(String),
    ToolRun {
        tool_call_id: String,
        name: String,
        summary: String,
        status: ToolRunStatus,
        output_lines: Vec<String>,
        started_at: Option<Instant>,
        elapsed_ms: Option<u128>,
    },
    SystemNotice(String),
}

#[derive(Debug, Clone)]
pub struct SessionPickerItem {
    pub id: String,
    pub title: String,
    pub message_count: usize,
    pub is_current: bool,
}

#[derive(Debug, Clone)]
pub struct SessionPicker {
    pub items: Vec<SessionPickerItem>,
    pub selected: usize,
}

pub struct PendingApproval {
    pub call: ToolCall,
    pub risk: RiskLevel,
    pub preview: Option<String>,
    pub scroll: u16,
    responder: Option<oneshot::Sender<ApprovalDecision>>,
}

impl PendingApproval {
    pub fn respond(&mut self, decision: ApprovalDecision) {
        if let Some(tx) = self.responder.take() {
            let _ = tx.send(decision);
        }
    }
}

/// Non-blocking approval handler that pops up an interactive modal inside the TUI.
pub struct TuiApprovalHandler {
    tx: mpsc::UnboundedSender<PendingApproval>,
}

impl TuiApprovalHandler {
    pub fn new(tx: mpsc::UnboundedSender<PendingApproval>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl ApprovalHandler for TuiApprovalHandler {
    async fn request_approval(
        &self,
        call: &ToolCall,
        risk: RiskLevel,
        preview: Option<&str>,
    ) -> ApprovalDecision {
        let (resp_tx, resp_rx) = oneshot::channel();
        let req = PendingApproval {
            call: call.clone(),
            risk,
            preview: preview.map(|s| s.to_string()),
            scroll: 0,
            responder: Some(resp_tx),
        };
        if self.tx.send(req).is_err() {
            return ApprovalDecision::Deny("TUI closed".into());
        }
        resp_rx
            .await
            .unwrap_or_else(|_| ApprovalDecision::Deny("approval cancelled".into()))
    }
}

/// Interactive question modal state driven by `ask_user_question` in TUI mode.
pub struct PendingQuestion {
    pub questions: Vec<UserQuestion>,
    pub current_idx: usize,
    pub selected_option: usize,
    pub custom_text: String,
    pub answers: Vec<String>,
    responder: Option<oneshot::Sender<Option<Vec<String>>>>,
}

impl PendingQuestion {
    pub fn current(&self) -> Option<&UserQuestion> {
        self.questions.get(self.current_idx)
    }

    /// Confirms the active question and returns `true` when all questions are answered.
    pub fn confirm_current(&mut self) -> bool {
        let answer = if !self.custom_text.trim().is_empty() {
            std::mem::take(&mut self.custom_text).trim().to_string()
        } else if let Some(q) = self.current()
            && let Some(opt) = q.options.get(self.selected_option)
        {
            opt.clone()
        } else {
            String::new()
        };
        self.answers.push(answer);
        self.current_idx += 1;
        self.selected_option = 0;
        self.custom_text.clear();

        if self.current_idx >= self.questions.len() {
            if let Some(tx) = self.responder.take() {
                let _ = tx.send(Some(std::mem::take(&mut self.answers)));
            }
            true
        } else {
            false
        }
    }

    pub fn cancel(&mut self) {
        if let Some(tx) = self.responder.take() {
            let _ = tx.send(None);
        }
    }
}

/// Non-blocking `UserPrompter` that displays an interactive question modal inside the TUI.
pub struct TuiPrompter {
    tx: mpsc::UnboundedSender<PendingQuestion>,
}

impl TuiPrompter {
    pub fn new(tx: mpsc::UnboundedSender<PendingQuestion>) -> Self {
        Self { tx }
    }
}

#[async_trait]
impl UserPrompter for TuiPrompter {
    async fn ask(&self, questions: &[UserQuestion]) -> Option<Vec<String>> {
        let (resp_tx, resp_rx) = oneshot::channel();
        let req = PendingQuestion {
            questions: questions.to_vec(),
            current_idx: 0,
            selected_option: 0,
            custom_text: String::new(),
            answers: Vec::with_capacity(questions.len()),
            responder: Some(resp_tx),
        };
        if self.tx.send(req).is_err() {
            return None;
        }
        resp_rx.await.ok().flatten()
    }
}

#[derive(Debug, Clone)]
pub struct TuiMeta {
    pub provider: String,
    pub model: String,
    pub session_id: String,
    pub workspace: String,
    pub git_branch: Option<String>,
    pub mode: AgentMode,
    pub auto_approve: bool,
    pub context_window: usize,
}

pub struct TuiApp {
    pub meta: TuiMeta,
    pub entries: Vec<ChatEntry>,
    pub input: InputBuffer,
    pub workspace_files: Vec<String>,
    pub custom_commands: Vec<String>,
    pub completions: Vec<CompletionItem>,
    pub selected_completion: usize,
    pub is_busy: bool,
    pub spinner_tick: usize,
    /// Scroll offset counted upward from the bottom (0 = pinned to latest output).
    pub scroll_from_bottom: u16,
    pub show_sidebar: bool,
    pub expand_tools: bool,
    pub total_usage: TokenUsage,
    pub estimated_cost_usd: Option<f64>,
    pub estimated_ctx_tokens: usize,
    pub checkpoint_count: usize,
    pub pending_approval: Option<PendingApproval>,
    pub pending_question: Option<PendingQuestion>,
    approval_queue: VecDeque<PendingApproval>,
    question_queue: VecDeque<PendingQuestion>,
    pub session_picker: Option<SessionPicker>,
    pub should_quit: bool,
    streaming_assistant_idx: Option<usize>,
    active_tool_idx: Option<usize>,
}

impl TuiApp {
    pub fn new(meta: TuiMeta, workspace_files: Vec<String>) -> Self {
        let welcome = format!(
            "Welcome to **rustcode** ({} / {}). Type a prompt, `@file` to attach/reference files, or `/help` for commands.",
            meta.provider, meta.model
        );
        Self {
            meta,
            entries: vec![ChatEntry::SystemNotice(welcome)],
            input: InputBuffer::default(),
            workspace_files,
            custom_commands: Vec::new(),
            completions: Vec::new(),
            selected_completion: 0,
            is_busy: false,
            spinner_tick: 0,
            scroll_from_bottom: 0,
            show_sidebar: true,
            expand_tools: false,
            total_usage: TokenUsage::default(),
            estimated_cost_usd: None,
            estimated_ctx_tokens: 0,
            checkpoint_count: 0,
            pending_approval: None,
            pending_question: None,
            approval_queue: VecDeque::new(),
            question_queue: VecDeque::new(),
            session_picker: None,
            should_quit: false,
            streaming_assistant_idx: None,
            active_tool_idx: None,
        }
    }

    pub fn spinner_char(&self) -> &'static str {
        SPINNER_FRAMES[self.spinner_tick % SPINNER_FRAMES.len()]
    }

    pub fn context_percent(&self) -> u16 {
        if self.meta.context_window == 0 {
            return 0;
        }
        let pct = (self.estimated_ctx_tokens * 100) / self.meta.context_window;
        pct.min(100) as u16
    }

    pub fn push_user_message(&mut self, text: String) {
        self.entries.push(ChatEntry::User(text));
        self.streaming_assistant_idx = None;
        self.active_tool_idx = None;
        self.scroll_from_bottom = 0;
    }

    /// Appends a mid-turn steering message without disrupting active streaming/tool indices.
    pub fn push_steering_message(&mut self, text: String) {
        self.entries
            .push(ChatEntry::User(format!("[steer] {text}")));
        self.scroll_from_bottom = 0;
    }

    pub fn push_notice(&mut self, text: impl Into<String>) {
        self.entries.push(ChatEntry::SystemNotice(text.into()));
        self.scroll_from_bottom = 0;
    }

    /// Rebuilds the chat viewport from the agent's canonical conversation history
    /// (used after `/resume`, `Ctrl+R`, `/undo`, `/redo`, and `/compact`).
    pub fn replace_entries_from_history(&mut self, messages: &[Message]) {
        self.entries.clear();
        self.streaming_assistant_idx = None;
        self.active_tool_idx = None;
        self.scroll_from_bottom = 0;

        for msg in messages {
            match msg.role {
                Role::System => {}
                Role::User => {
                    if !msg.content.is_empty() {
                        self.entries.push(ChatEntry::User(msg.content.clone()));
                    }
                }
                Role::Assistant => {
                    if !msg.content.is_empty() {
                        self.entries.push(ChatEntry::Assistant(msg.content.clone()));
                    }
                    for call in &msg.tool_calls {
                        self.entries.push(ChatEntry::ToolRun {
                            tool_call_id: call.id.clone(),
                            name: call.name.clone(),
                            summary: call.summary(),
                            status: ToolRunStatus::Done,
                            output_lines: Vec::new(),
                            started_at: None,
                            elapsed_ms: None,
                        });
                    }
                }
                Role::Tool => {
                    if let Some(res) = &msg.tool_result
                        && let Some(ChatEntry::ToolRun {
                            status,
                            output_lines,
                            ..
                        }) = self.entries.iter_mut().rev().find(|e| {
                            matches!(
                                e,
                                ChatEntry::ToolRun { tool_call_id, .. }
                                    if tool_call_id == &res.tool_call_id
                            )
                        })
                    {
                        *status = if res.is_error {
                            ToolRunStatus::Error
                        } else {
                            ToolRunStatus::Done
                        };
                        output_lines.extend(res.output.lines().take(20).map(ToString::to_string));
                    }
                }
            }
        }
    }

    pub fn refresh_completions(&mut self) {
        self.completions =
            compute_completions(&self.input, &self.workspace_files, &self.custom_commands);
        if self.selected_completion >= self.completions.len() {
            self.selected_completion = 0;
        }
    }

    pub fn accept_completion(&mut self) -> bool {
        let Some(item) = self.completions.get(self.selected_completion).cloned() else {
            return false;
        };
        self.input.replace_active_token(&item.insert);
        self.refresh_completions();
        true
    }

    pub fn enqueue_approval(&mut self, req: PendingApproval) {
        if self.pending_approval.is_none() {
            self.pending_approval = Some(req);
        } else {
            self.approval_queue.push_back(req);
        }
    }

    pub fn resolve_approval(&mut self, decision: ApprovalDecision) {
        if let Some(mut pending) = self.pending_approval.take() {
            if decision == ApprovalDecision::AllowAllSession {
                self.meta.auto_approve = true;
            }
            pending.respond(decision);
        }
        if self.pending_approval.is_none() {
            self.pending_approval = self.approval_queue.pop_front();
        }
    }

    pub fn enqueue_question(&mut self, req: PendingQuestion) {
        if self.pending_question.is_none() {
            self.pending_question = Some(req);
        } else {
            self.question_queue.push_back(req);
        }
    }

    pub fn confirm_current_question(&mut self) {
        let finished = self
            .pending_question
            .as_mut()
            .map(|p| p.confirm_current())
            .unwrap_or(false);
        if finished {
            self.pending_question = self.question_queue.pop_front();
        }
    }

    pub fn cancel_current_question(&mut self) {
        if let Some(mut pending) = self.pending_question.take() {
            pending.cancel();
        }
        self.pending_question = self.question_queue.pop_front();
    }

    pub fn dismiss_all_modals(&mut self) {
        if let Some(mut p) = self.pending_approval.take() {
            p.respond(ApprovalDecision::Deny("TUI closed".into()));
        }
        while let Some(mut p) = self.approval_queue.pop_front() {
            p.respond(ApprovalDecision::Deny("TUI closed".into()));
        }
        if let Some(mut q) = self.pending_question.take() {
            q.cancel();
        }
        while let Some(mut q) = self.question_queue.pop_front() {
            q.cancel();
        }
        self.session_picker = None;
    }

    pub fn finalize_running_tools(&mut self) {
        for entry in &mut self.entries {
            if let ChatEntry::ToolRun {
                status,
                started_at,
                elapsed_ms,
                ..
            } = entry
                && *status == ToolRunStatus::Running
            {
                *status = ToolRunStatus::Error;
                if let Some(t0) = started_at.take() {
                    *elapsed_ms = Some(t0.elapsed().as_millis());
                }
            }
        }
        self.active_tool_idx = None;
        self.streaming_assistant_idx = None;
    }

    pub fn apply_agent_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta(chunk) => {
                if let Some(idx) = self.streaming_assistant_idx {
                    if let Some(ChatEntry::Assistant(buf)) = self.entries.get_mut(idx) {
                        buf.push_str(&chunk);
                    }
                } else {
                    self.entries.push(ChatEntry::Assistant(chunk));
                    self.streaming_assistant_idx = Some(self.entries.len() - 1);
                }
            }
            AgentEvent::AssistantMessageEnd { usage, .. } => {
                self.streaming_assistant_idx = None;
                self.total_usage.add(&usage);
            }
            AgentEvent::ToolCallStarted { call, .. } => {
                self.streaming_assistant_idx = None;
                let summary = call.summary();
                self.entries.push(ChatEntry::ToolRun {
                    tool_call_id: call.id,
                    name: call.name,
                    summary,
                    status: ToolRunStatus::Running,
                    output_lines: Vec::new(),
                    started_at: Some(Instant::now()),
                    elapsed_ms: None,
                });
                self.active_tool_idx = Some(self.entries.len() - 1);
            }
            AgentEvent::ToolOutputDelta { tool_name, chunk } => {
                let target_idx = self
                    .active_tool_idx
                    .filter(|&idx| {
                        matches!(
                            self.entries.get(idx),
                            Some(ChatEntry::ToolRun {
                                name,
                                status: ToolRunStatus::Running,
                                ..
                            }) if name == &tool_name
                        )
                    })
                    .or_else(|| {
                        self.entries.iter().rposition(|e| {
                            matches!(
                                e,
                                ChatEntry::ToolRun {
                                    name,
                                    status: ToolRunStatus::Running,
                                    ..
                                } if name == &tool_name
                            )
                        })
                    });
                if let Some(idx) = target_idx
                    && let Some(ChatEntry::ToolRun { output_lines, .. }) = self.entries.get_mut(idx)
                {
                    for line in chunk.lines() {
                        output_lines.push(line.to_string());
                        if output_lines.len() > 40 {
                            output_lines.remove(0);
                        }
                    }
                }
            }
            AgentEvent::ToolCallFinished { result } => {
                // Match strictly by `tool_call_id` so parallel read-only batches never overwrite each other.
                let target_idx = self
                    .entries
                    .iter()
                    .rposition(|e| {
                        matches!(
                            e,
                            ChatEntry::ToolRun { tool_call_id, .. }
                                if tool_call_id == &result.tool_call_id
                        )
                    })
                    .or_else(|| {
                        self.entries.iter().rposition(|e| {
                            matches!(
                                e,
                                ChatEntry::ToolRun {
                                    name,
                                    status: ToolRunStatus::Running,
                                    ..
                                } if name == &result.tool_name
                            )
                        })
                    });
                if let Some(idx) = target_idx {
                    if self.active_tool_idx == Some(idx) {
                        self.active_tool_idx = None;
                    }
                    if let Some(ChatEntry::ToolRun {
                        status,
                        output_lines,
                        started_at,
                        elapsed_ms,
                        ..
                    }) = self.entries.get_mut(idx)
                    {
                        *status = if result.is_error {
                            ToolRunStatus::Error
                        } else {
                            ToolRunStatus::Done
                        };
                        if let Some(t0) = started_at.take() {
                            *elapsed_ms = Some(t0.elapsed().as_millis());
                        }
                        if output_lines.is_empty() {
                            for line in result.output.lines().take(40) {
                                output_lines.push(line.to_string());
                            }
                            let total = result.output.lines().count();
                            if total > 40 {
                                output_lines.push(format!("... ({} more lines)", total - 40));
                            }
                        }
                    }
                }
            }
            AgentEvent::ToolCallRejected { call, reason } => {
                let summary = call.summary();
                self.entries.push(ChatEntry::ToolRun {
                    tool_call_id: call.id,
                    name: call.name,
                    summary,
                    status: ToolRunStatus::Rejected,
                    output_lines: vec![reason],
                    started_at: None,
                    elapsed_ms: None,
                });
            }
            AgentEvent::Cancelled => {
                self.is_busy = false;
                self.finalize_running_tools();
                self.entries
                    .push(ChatEntry::SystemNotice("⊘ Turn cancelled.".to_string()));
            }
            AgentEvent::Status(msg) => {
                self.entries.push(ChatEntry::SystemNotice(msg));
            }
            AgentEvent::TurnCompleted { .. } => {
                self.is_busy = false;
                self.finalize_running_tools();
            }
        }
    }
}
