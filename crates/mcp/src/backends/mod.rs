pub mod acp;
pub mod codex;
pub mod rpc;

pub use codex::protocol as codex_protocol;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use rustcode_core::{
    AgentEvent, AgentMode, ApprovalHandler, CancellationToken, ImageAttachment, McpServerSpec,
    Message, TokenUsage,
};
use tokio::sync::mpsc;

pub use acp::{AcpClientConfig, AcpStdioClient};
pub use codex::{CodexAppServerClient, CodexClientConfig};

#[derive(Debug, Clone)]
pub struct ExternalModelOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSessionSummary {
    pub id: String,
    pub title: String,
    pub message_count: usize,
    pub updated_at_epoch_secs: u64,
    pub workspace: String,
}

pub(crate) fn resolve_external_session_id(
    sessions: &[ExternalSessionSummary],
    id_or_prefix: &str,
) -> Result<String> {
    let prefix = id_or_prefix.trim();
    if prefix.is_empty() {
        bail!("Session ID cannot be empty");
    }
    if let Some(exact) = sessions.iter().find(|s| s.id == prefix) {
        return Ok(exact.id.clone());
    }
    let matches: Vec<&ExternalSessionSummary> = sessions
        .iter()
        .filter(|s| s.id.starts_with(prefix))
        .collect();
    match matches.len() {
        0 => Ok(prefix.to_string()),
        1 => Ok(matches[0].id.clone()),
        n => {
            let ids: Vec<&str> = matches.iter().take(5).map(|s| s.id.as_str()).collect();
            bail!(
                "Ambiguous session prefix '{prefix}' matched {n} sessions ({}). Specify a longer prefix.",
                ids.join(", ")
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalBackendKind {
    Agy,
    Codex,
}

impl ExternalBackendKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agy" => Some(Self::Agy),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn provider_badge(self) -> &'static str {
        match self {
            Self::Agy => "agy-acp",
            Self::Codex => "codex-app",
        }
    }

    pub fn display_desc(self) -> &'static str {
        match self {
            Self::Agy => "official `agy acp` (logged-in AGY account)",
            Self::Codex => "official `codex app-server` (logged-in Codex/ChatGPT account)",
        }
    }
}

/// Unified launch configuration for external CLI backends (`agy` or `codex`).
#[derive(Clone)]
pub struct ExternalBackendConfig {
    pub kind: ExternalBackendKind,
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServerSpec>,
    pub approval: Arc<dyn ApprovalHandler>,
    pub auto_approve: bool,
    pub model: Option<String>,
    pub mode: Option<AgentMode>,
    pub instructions: Option<String>,
    pub ephemeral: bool,
}

/// Unified facade over official external agent CLI backends (`agy acp` and `codex app-server`).
pub enum ExternalAgentClient {
    Agy(AcpStdioClient),
    Codex(CodexAppServerClient),
}

impl ExternalAgentClient {
    pub async fn connect(cfg: ExternalBackendConfig) -> Result<Self> {
        match cfg.kind {
            ExternalBackendKind::Agy => {
                let mut acp_cfg = AcpClientConfig::agy(cfg.cwd, cfg.approval, cfg.auto_approve);
                acp_cfg.mcp_servers = cfg.mcp_servers;
                acp_cfg.model = cfg.model;
                acp_cfg.mode = cfg.mode;
                acp_cfg.system_prompt_append = cfg.instructions;
                Ok(Self::Agy(AcpStdioClient::connect(acp_cfg).await?))
            }
            ExternalBackendKind::Codex => {
                let mut codex_cfg =
                    CodexClientConfig::codex(cfg.cwd, cfg.approval, cfg.auto_approve);
                codex_cfg.mcp_servers = cfg.mcp_servers;
                codex_cfg.model = cfg.model;
                codex_cfg.mode = cfg.mode;
                codex_cfg.developer_instructions = cfg.instructions;
                codex_cfg.ephemeral = cfg.ephemeral;
                Ok(Self::Codex(CodexAppServerClient::connect(codex_cfg).await?))
            }
        }
    }

    pub fn kind(&self) -> ExternalBackendKind {
        match self {
            Self::Agy(_) => ExternalBackendKind::Agy,
            Self::Codex(_) => ExternalBackendKind::Codex,
        }
    }

    pub fn provider_badge(&self) -> &'static str {
        self.kind().provider_badge()
    }

    pub fn backend_desc(&self) -> &'static str {
        self.kind().display_desc()
    }

    pub fn backend_label(&self) -> &str {
        match self {
            Self::Agy(c) => c.backend_label(),
            Self::Codex(c) => c.backend_label(),
        }
    }

    pub async fn session_id(&self) -> String {
        match self {
            Self::Agy(c) => c.session_id().await,
            Self::Codex(c) => c.session_id().await,
        }
    }

    pub async fn current_model(&self) -> String {
        match self {
            Self::Agy(c) => c.current_model().await,
            Self::Codex(c) => c.current_model().await,
        }
    }

    pub async fn available_models(&self) -> Vec<ExternalModelOption> {
        match self {
            Self::Agy(c) => c.available_models().await,
            Self::Codex(c) => c.available_models().await,
        }
    }

    pub async fn mode(&self) -> AgentMode {
        match self {
            Self::Agy(c) => c.mode().await,
            Self::Codex(c) => c.mode().await,
        }
    }

    pub fn context_window(&self) -> usize {
        match self {
            Self::Agy(c) => c.context_window(),
            Self::Codex(c) => c.context_window(),
        }
    }

    pub fn estimated_ctx_tokens(&self) -> usize {
        match self {
            Self::Agy(c) => c.estimated_ctx_tokens(),
            Self::Codex(c) => c.estimated_ctx_tokens(),
        }
    }

    pub async fn total_usage(&self) -> TokenUsage {
        match self {
            Self::Agy(c) => c.total_usage().await,
            Self::Codex(c) => c.total_usage().await,
        }
    }

    pub async fn start_new_session(&self) -> Result<String> {
        match self {
            Self::Agy(c) => c.start_new_session().await,
            Self::Codex(c) => c.start_new_session().await,
        }
    }

    pub async fn list_sessions(&self) -> Result<Vec<ExternalSessionSummary>> {
        self.list_sessions_scoped(false).await
    }

    pub async fn list_sessions_scoped(
        &self,
        all_workspaces: bool,
    ) -> Result<Vec<ExternalSessionSummary>> {
        match self {
            Self::Agy(c) => c.list_sessions_scoped(all_workspaces).await,
            Self::Codex(c) => c.list_sessions_scoped(all_workspaces).await,
        }
    }

    pub async fn resume_session(&self, id_or_prefix: &str) -> Result<(String, Vec<Message>)> {
        match self {
            Self::Agy(c) => c.resume_session(id_or_prefix).await,
            Self::Codex(c) => c.resume_session(id_or_prefix).await,
        }
    }

    pub async fn set_mode(&self, mode: AgentMode) -> Result<()> {
        match self {
            Self::Agy(c) => c.set_mode(mode).await,
            Self::Codex(c) => c.set_mode(mode).await,
        }
    }

    pub async fn set_model(&self, model_id: &str) -> Result<()> {
        match self {
            Self::Agy(c) => c.set_model(model_id).await,
            Self::Codex(c) => c.set_model(model_id).await,
        }
    }

    pub async fn steer(&self, msg: &str) -> Option<Result<()>> {
        match self {
            Self::Agy(_) => None,
            Self::Codex(c) => Some(c.steer(msg).await),
        }
    }

    pub async fn compact(&self) -> Option<Result<()>> {
        match self {
            Self::Agy(_) => None,
            Self::Codex(c) => Some(c.compact().await),
        }
    }

    pub async fn prompt(
        &self,
        text: &str,
        images: &[ImageAttachment],
        event_tx: mpsc::UnboundedSender<AgentEvent>,
        cancel: CancellationToken,
    ) -> Result<TokenUsage> {
        match self {
            Self::Agy(c) => c.prompt(text, images, event_tx, cancel).await,
            Self::Codex(c) => c.prompt(text, images, event_tx, cancel).await,
        }
    }
}
