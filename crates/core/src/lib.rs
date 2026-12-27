pub mod agent;
pub mod domain;
pub mod ports;

// Re-export module paths for ergonomic and backwards-compatible imports.
pub use agent::subagent;
pub use domain::{config, context, event, mode, types};
pub use ports::{hooks, provider, storage, tool};

pub use agent::ledger::{ExecutionLedger, RunOutcome};
pub use agent::{
    Agent, AgentConfig, SteeringHandle, UndoOutcome, VerifyFailure, VerifyFailureKind,
};
pub use domain::config::{
    HookEvent, HookRule, LspServerSpec, McpServerSpec, McpTransportSpec, PermissionAction,
    PermissionPolicy, PermissionRule, RuntimeConfig,
};
pub use domain::context::{
    build_repo_map, discover_instruction_files, estimate_messages_tokens,
    extract_image_attachments, load_project_instructions, load_project_memory,
    prune_stale_tool_outputs,
};
pub use domain::event::AgentEvent;
pub use domain::mode::AgentMode;
pub use domain::types::{
    ExpectedFile, ImageAttachment, Message, Role, TokenUsage, ToolCall, ToolDefinition, ToolResult,
};
pub use ports::hooks::{PostEditListener, ShellHookRunner};
pub use ports::program::{find_program, program_not_found_hint, resolve_program};
pub use ports::provider::{ChatResponse, LlmProvider, OAuthToken, ProviderConfig, ProviderKind};
pub use ports::storage::{CheckpointStore, SessionStore, SessionSummary};
pub use ports::tool::{
    ApprovalDecision, ApprovalHandler, AutoApproveHandler, NonInteractivePrompter, RiskLevel,
    SandboxMode, Tool, ToolContext, ToolOutput, ToolRegistry, UserPrompter, UserQuestion,
};
pub use subagent::{SharedProvider, SubagentSpec, SubagentTool};
pub use tokio_util::sync::CancellationToken;
