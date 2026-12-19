use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::types::{ImageAttachment, ToolCall, ToolDefinition};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    /// Safe read-only operation (read_file, grep, glob, list_dir).
    ReadOnly,
    /// Modifies files on disk (write_file, edit_file).
    Write,
    /// Executes arbitrary commands or external side effects (run_command, remote actions).
    Execute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxMode {
    #[default]
    Off,
    Bwrap,
    Strict,
    Auto,
}

impl SandboxMode {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bwrap" | "bubblewrap" => Self::Bwrap,
            "strict" | "bwrap-strict" => Self::Strict,
            "auto" => Self::Auto,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub workspace_root: PathBuf,
    output_tx: Option<mpsc::UnboundedSender<(String, String)>>,
    cancel: CancellationToken,
    sandbox_mode: SandboxMode,
}

impl ToolContext {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            output_tx: None,
            cancel: CancellationToken::new(),
            sandbox_mode: SandboxMode::Off,
        }
    }

    pub fn with_sandbox_mode(mut self, sandbox_mode: SandboxMode) -> Self {
        self.sandbox_mode = sandbox_mode;
        self
    }

    pub fn sandbox_mode(&self) -> SandboxMode {
        self.sandbox_mode
    }

    pub fn with_output_sender(&self, output_tx: mpsc::UnboundedSender<(String, String)>) -> Self {
        Self {
            workspace_root: self.workspace_root.clone(),
            output_tx: Some(output_tx),
            cancel: self.cancel.clone(),
            sandbox_mode: self.sandbox_mode,
        }
    }

    pub fn with_cancellation(&self, cancel: CancellationToken) -> Self {
        Self {
            workspace_root: self.workspace_root.clone(),
            output_tx: self.output_tx.clone(),
            cancel,
            sandbox_mode: self.sandbox_mode,
        }
    }

    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Streams incremental output (e.g. stdout/stderr lines from `run_command`) to the UI.
    pub fn emit_output(&self, tool_name: &str, chunk: impl Into<String>) {
        if let Some(tx) = &self.output_tx {
            let _ = tx.send((tool_name.to_string(), chunk.into()));
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub images: Vec<ImageAttachment>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            images: Vec::new(),
        }
    }

    pub fn ok_with_images(content: impl Into<String>, images: Vec<ImageAttachment>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            images,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            images: Vec::new(),
        }
    }
}

/// Core abstraction for any capability the agent can invoke.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    /// Optional human-readable preview (e.g. unified diff) shown before approval/execution.
    async fn preview(&self, _input: &Value, _ctx: &ToolContext) -> Option<String> {
        None
    }

    /// File paths this tool intends to modify, captured automatically for `/undo` checkpoints.
    fn target_paths(&self, _input: &Value, _ctx: &ToolContext) -> Vec<PathBuf> {
        Vec::new()
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAllSession,
    Deny(String),
}

#[async_trait]
pub trait ApprovalHandler: Send + Sync {
    async fn request_approval(
        &self,
        call: &ToolCall,
        risk: RiskLevel,
        preview: Option<&str>,
    ) -> ApprovalDecision;
}

/// Auto-approves all tool executions (useful for `--auto` mode and tests).
pub struct AutoApproveHandler;

#[async_trait]
impl ApprovalHandler for AutoApproveHandler {
    async fn request_approval(
        &self,
        _call: &ToolCall,
        _risk: RiskLevel,
        _preview: Option<&str>,
    ) -> ApprovalDecision {
        ApprovalDecision::AllowOnce
    }
}

/// A structured clarification question posed by the agent to the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserQuestion {
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
}

/// Interactive prompt bridge for `ask_user_question`.
#[async_trait]
pub trait UserPrompter: Send + Sync {
    /// Returns `Some(answers)` in interactive sessions, or `None` in non-interactive/one-shot mode.
    async fn ask(&self, questions: &[UserQuestion]) -> Option<Vec<String>>;
}

/// Non-interactive prompter used in `-p` one-shot mode, subagents, and tests.
pub struct NonInteractivePrompter;

#[async_trait]
impl UserPrompter for NonInteractivePrompter {
    async fn ask(&self, _questions: &[UserQuestion]) -> Option<Vec<String>> {
        None
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    order: Vec<String>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) {
        let name = tool.name().to_string();
        if !self.tools.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.tools.insert(name, Arc::new(tool));
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.order
            .iter()
            .filter_map(|name| self.tools.get(name))
            .map(|t| ToolDefinition {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters_schema(),
            })
            .collect()
    }

    /// Creates a new registry containing only tools matching `predicate`.
    pub fn filtered<F>(&self, predicate: F) -> Self
    where
        F: Fn(&dyn Tool) -> bool,
    {
        let mut next = ToolRegistry::new();
        for name in &self.order {
            if let Some(tool) = self.tools.get(name)
                && predicate(tool.as_ref())
            {
                next.order.push(name.clone());
                next.tools.insert(name.clone(), Arc::clone(tool));
            }
        }
        next
    }
}
