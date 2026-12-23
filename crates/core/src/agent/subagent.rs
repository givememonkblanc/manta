use std::sync::{Arc, RwLock};

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::agent::{Agent, AgentConfig};
use crate::config::PermissionPolicy;
use crate::event::AgentEvent;
use crate::hooks::PostEditListener;
use crate::mode::AgentMode;
use crate::provider::LlmProvider;
use crate::storage::CheckpointStore;
use crate::tool::{
    ApprovalHandler, AutoApproveHandler, RiskLevel, Tool, ToolContext, ToolOutput, ToolRegistry,
};
use crate::types::Role;

/// Shared dynamic provider slot so subagents always inherit live `/model` & `/provider` switches.
pub type SharedProvider = Arc<RwLock<Arc<dyn LlmProvider>>>;

/// Specification for spawning an isolated subagent (e.g. codebase explorer, parallel worker).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentSpec {
    pub name: String,
    pub role: String,
    pub system_prompt: String,
    pub read_only: bool,
    pub max_steps: usize,
}

impl SubagentSpec {
    pub fn explorer() -> Self {
        Self {
            name: "explore_subagent".to_string(),
            role: "Codebase Explorer".to_string(),
            system_prompt: "You are a read-only codebase exploration subagent inside Manta. \
                 Use read_file, grep_search, glob_files, and list_dir to investigate thoroughly, \
                 then return a concise, factual summary with exact file paths and line numbers."
                .to_string(),
            read_only: true,
            max_steps: 12,
        }
    }

    pub fn worker() -> Self {
        Self {
            name: "worker_subagent".to_string(),
            role: "Isolated Coding Worker".to_string(),
            system_prompt:
                "You are an isolated coding worker subagent inside Manta. \
                 Complete the assigned scoped task cleanly, verify with tests/checks if applicable, \
                 and return a concise summary of changes made."
                    .to_string(),
            read_only: false,
            max_steps: 15,
        }
    }
}

/// Tool that launches an isolated subagent with its own clean message history.
/// Read-only `explore_subagent` instances can be run concurrently in parallel batches.
pub struct SubagentTool {
    spec: SubagentSpec,
    provider: SharedProvider,
    base_tools: Arc<ToolRegistry>,
    approval: Arc<dyn ApprovalHandler>,
    permission_policy: PermissionPolicy,
    checkpoint_store: Option<Arc<dyn CheckpointStore>>,
    post_edit_listeners: Vec<Arc<dyn PostEditListener>>,
}

impl SubagentTool {
    pub fn new(
        spec: SubagentSpec,
        provider: SharedProvider,
        base_tools: Arc<ToolRegistry>,
        approval: Arc<dyn ApprovalHandler>,
    ) -> Self {
        Self {
            spec,
            provider,
            base_tools,
            approval,
            permission_policy: PermissionPolicy::default(),
            checkpoint_store: None,
            post_edit_listeners: Vec::new(),
        }
    }

    pub fn with_permission_policy(mut self, permission_policy: PermissionPolicy) -> Self {
        self.permission_policy = permission_policy;
        self
    }

    pub fn with_checkpoint_store(mut self, checkpoint_store: Arc<dyn CheckpointStore>) -> Self {
        self.checkpoint_store = Some(checkpoint_store);
        self
    }

    pub fn with_post_edit_listeners(
        mut self,
        post_edit_listeners: Vec<Arc<dyn PostEditListener>>,
    ) -> Self {
        self.post_edit_listeners = post_edit_listeners;
        self
    }

    pub fn explorer(provider: SharedProvider, base_tools: Arc<ToolRegistry>) -> Self {
        Self::new(
            SubagentSpec::explorer(),
            provider,
            base_tools,
            Arc::new(AutoApproveHandler),
        )
    }

    pub fn worker(
        provider: SharedProvider,
        base_tools: Arc<ToolRegistry>,
        approval: Arc<dyn ApprovalHandler>,
    ) -> Self {
        Self::new(SubagentSpec::worker(), provider, base_tools, approval)
    }
}

#[async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn description(&self) -> &str {
        if self.spec.read_only {
            "Launch an isolated read-only subagent to explore the codebase or research a topic without bloating main context. Safe to call in parallel."
        } else {
            "Launch an isolated coding worker subagent to execute a scoped implementation/verification subtask in its own context."
        }
    }

    fn risk_level(&self) -> RiskLevel {
        if self.spec.read_only {
            RiskLevel::ReadOnly
        } else {
            RiskLevel::Execute
        }
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task": {
                    "type": "string",
                    "description": "Clear, self-contained task prompt describing what to investigate or do and what to return."
                }
            },
            "required": ["task"]
        })
    }

    async fn preview(&self, input: &Value, _ctx: &ToolContext) -> Option<String> {
        let task = input.get("task")?.as_str()?;
        Some(format!("[{}] {}", self.spec.role, task))
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(task) = input.get("task").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: task"));
        };

        let provider = self
            .provider
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        // Filter tools: prevent recursive subagent spawning, and enforce read-only for explorers.
        let sub_tools = self.base_tools.filtered(|t| {
            let not_subagent = !t.name().ends_with("_subagent");
            if self.spec.read_only {
                not_subagent && t.risk_level() == RiskLevel::ReadOnly
            } else {
                not_subagent
            }
        });

        let sub_cfg = AgentConfig {
            system_prompt: self.spec.system_prompt.clone(),
            max_steps: self.spec.max_steps,
            auto_approve: self.spec.read_only,
            mode: if self.spec.read_only {
                AgentMode::Plan
            } else {
                AgentMode::Build
            },
            permission_policy: self.permission_policy.clone(),
            ..AgentConfig::default()
        };

        let mut sub_agent = Agent::new(
            provider,
            Arc::new(sub_tools),
            Arc::clone(&self.approval),
            ToolContext::new(ctx.workspace_root.clone()).with_sandbox_mode(ctx.sandbox_mode()),
            sub_cfg,
        );
        if let Some(store) = &self.checkpoint_store {
            sub_agent = sub_agent.with_checkpoint_store(Arc::clone(store));
        }
        for listener in &self.post_edit_listeners {
            sub_agent = sub_agent.with_post_edit_listener(Arc::clone(listener));
        }

        let (tx, mut rx) = mpsc::unbounded_channel();
        let ctx_fwd = ctx.clone();
        let tool_name = self.spec.name.clone();
        let progress = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let AgentEvent::ToolCallStarted { call, .. } = ev {
                    ctx_fwd.emit_output(&tool_name, format!("[subagent] -> {}\n", call.name));
                }
            }
        });

        let run_res = sub_agent
            .run_turn_cancellable(task, tx, ctx.cancel_token().child_token())
            .await;
        let _ = progress.await;
        if sub_agent.execution_ledger().outcome == crate::RunOutcome::UnknownEffect {
            return Ok(ToolOutput::uncertain(
                "Subagent has an unconfirmed effect. Inspect the target before retrying.",
            ));
        }
        run_res?;

        if ctx.cancel_token().is_cancelled() {
            return Ok(ToolOutput::err("Subagent cancelled"));
        }

        let final_reply = sub_agent
            .history()
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant && !m.content.is_empty())
            .map(|m| m.content.clone())
            .unwrap_or_else(|| "(subagent returned no text output)".to_string());

        let usage = sub_agent.session_usage();
        Ok(ToolOutput::ok(format!(
            "[{} report | tokens: {} in / {} out]\n{}",
            self.spec.role, usage.input_tokens, usage.output_tokens, final_reply
        )))
    }
}
