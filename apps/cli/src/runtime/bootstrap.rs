use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context, Result};
use colored::Colorize;
use rustcode_core::{
    Agent, AgentConfig, AgentMode, AutoApproveHandler, CheckpointStore, McpServerSpec,
    PermissionPolicy, PermissionRule, PostEditListener, ProviderConfig, ProviderKind, SandboxMode,
    SessionStore, SharedProvider, ShellHookRunner, SubagentTool, ToolContext, ToolRegistry,
    build_repo_map, load_project_instructions, load_project_memory,
};
use rustcode_lsp::{LspManager, register_lsp_tools};
use rustcode_mcp::connect_and_register_mcp_servers;
use rustcode_providers::create_provider;
use rustcode_storage::{
    AppPaths, CustomCommand, FileCheckpointStore, FileSessionStore, SkillSummary, discover_skills,
    format_skills_prompt_section, load_custom_commands, load_global_instructions,
    load_runtime_config,
};
use rustcode_tools::{
    AskUserQuestionTool, ReadSkillTool, register_coding_tools,
    register_remote_device_tools_with_token,
};
use rustcode_tui::{PendingApproval, PendingQuestion, TuiApprovalHandler, TuiPrompter};
use tokio::sync::mpsc;

use super::env::{build_provider_config, detect_provider_kind, resume_session_by_prefix};
use super::terminal as repl;
use crate::Cli;

/// Assembled runtime state shared across one-shot, TUI, and REPL execution modes.
pub struct AppRuntime {
    pub agent: Agent,
    pub provider_cfg: ProviderConfig,
    pub shared_provider: SharedProvider,
    pub session_store: Arc<dyn SessionStore>,
    pub active_rules: Vec<PermissionRule>,
    pub custom_commands: HashMap<String, CustomCommand>,
    pub skills: Vec<SkillSummary>,
    pub workspace: PathBuf,
    pub workspace_str: String,
    pub paths: AppPaths,
    pub io_lock: Arc<Mutex<()>>,
    pub startup_notices: Vec<String>,
    pub approval_rx: mpsc::UnboundedReceiver<PendingApproval>,
    pub question_rx: mpsc::UnboundedReceiver<PendingQuestion>,
}

pub async fn build_runtime(cli: &Cli, use_tui: bool) -> Result<AppRuntime> {
    build_runtime_with_extra_mcp(cli, use_tui, &[]).await
}

pub async fn build_runtime_with_extra_mcp(
    cli: &Cli,
    use_tui: bool,
    extra_mcp_servers: &[McpServerSpec],
) -> Result<AppRuntime> {
    let workspace = match &cli.cwd {
        Some(p) => p.clone(),
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    let workspace_str = workspace.display().to_string();
    let paths = AppPaths::resolve();

    let runtime_cfg = match load_runtime_config(&paths, &workspace) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!(
                "{} {err:#} (falling back to defaults)",
                "warning:".yellow().bold()
            );
            Default::default()
        }
    };

    let explicit_provider = cli
        .provider
        .as_deref()
        .or(runtime_cfg.default_provider.as_deref());
    let explicit_model = cli
        .model
        .as_deref()
        .or(runtime_cfg.default_model.as_deref());

    let kind = detect_provider_kind(explicit_provider)?;
    let explicit_api_key = cli
        .api_key
        .as_deref()
        .or(runtime_cfg.default_api_key.as_deref());
    let explicit_base_url = cli
        .base_url
        .as_deref()
        .or(runtime_cfg.default_base_url.as_deref());
    let prompt_caching = runtime_cfg.resolved_prompt_caching();
    let provider_cfg = build_provider_config(
        kind,
        explicit_model,
        explicit_api_key,
        explicit_base_url,
        prompt_caching,
    );

    let io_lock = Arc::new(Mutex::new(()));
    let (approval_tx, approval_rx) = mpsc::unbounded_channel();
    let (question_tx, question_rx) = mpsc::unbounded_channel();

    let env_sandbox = std::env::var("RUSTCODE_SANDBOX").ok();
    let sandbox_mode = cli
        .sandbox
        .as_deref()
        .or(runtime_cfg.sandbox.as_deref())
        .or(env_sandbox.as_deref())
        .map(SandboxMode::from_str_lossy)
        .unwrap_or(SandboxMode::Off);

    let approval: Arc<dyn rustcode_core::ApprovalHandler> = if cli.auto {
        Arc::new(AutoApproveHandler)
    } else if use_tui {
        Arc::new(TuiApprovalHandler::new(approval_tx))
    } else {
        Arc::new(repl::TerminalApprovalHandler::new(Arc::clone(&io_lock)))
    };

    let initial_provider = create_provider(provider_cfg.clone());
    let shared_provider: SharedProvider = Arc::new(RwLock::new(Arc::clone(&initial_provider)));

    // Optional dedicated fast/cheap provider for read-only explore_subagent (Claude Code pattern).
    let explorer_provider: SharedProvider =
        if runtime_cfg.subagent_model.is_some() || runtime_cfg.subagent_provider.is_some() {
            let sub_kind = runtime_cfg
                .subagent_provider
                .as_deref()
                .and_then(|s| detect_provider_kind(Some(s)).ok())
                .unwrap_or(provider_cfg.kind);
            let sub_cfg = build_provider_config(
                sub_kind,
                runtime_cfg.subagent_model.as_deref(),
                cli.api_key.as_deref(),
                cli.base_url.as_deref(),
                prompt_caching,
            );
            Arc::new(RwLock::new(create_provider(sub_cfg)))
        } else {
            Arc::clone(&shared_provider)
        };

    let mut registry = ToolRegistry::new();
    register_coding_tools(&mut registry);

    let mut startup_notices = Vec::new();
    if let Some(hub_url) = &cli.hub {
        let hub_token = cli
            .hub_token
            .clone()
            .or_else(|| std::env::var("RUSTCODE_HUB_TOKEN").ok());
        register_remote_device_tools_with_token(
            &mut registry,
            hub_url,
            "rustcode-cli",
            hub_token.as_deref(),
        );
        startup_notices.push(format!(
            "Connected remote device tools to rustcode-hub at {hub_url}"
        ));
    }
    let mut all_mcp_servers = runtime_cfg.mcp_servers.clone();
    all_mcp_servers.extend_from_slice(extra_mcp_servers);
    if !all_mcp_servers.is_empty() {
        let mcp_notices = connect_and_register_mcp_servers(&all_mcp_servers, &mut registry).await;
        startup_notices.extend(mcp_notices);
    }

    let custom_commands = load_custom_commands(&paths, &workspace);
    let skills = discover_skills(&paths, &workspace);
    if !skills.is_empty() {
        let skill_entries = skills
            .iter()
            .map(|s| (s.name.clone(), s.skill_file.clone()))
            .collect();
        registry.register(ReadSkillTool::new(skill_entries));
    }

    let active_rules = runtime_cfg.permissions.clone();
    let permission_policy = PermissionPolicy::new(active_rules.clone());
    let hook_runner = ShellHookRunner::new(runtime_cfg.hooks.clone());
    let lsp_manager = Arc::new(LspManager::with_auto_detected(
        &workspace,
        runtime_cfg.lsp_servers.clone(),
    ));
    if !lsp_manager.is_empty() {
        register_lsp_tools(&mut registry, Arc::clone(&lsp_manager));
        startup_notices.push(format!(
            "Enabled LSP code intelligence ({}) — lsp_definition, lsp_references, lsp_symbols",
            lsp_manager.languages().join(", ")
        ));
    }

    let session_store: Arc<dyn SessionStore> =
        Arc::new(FileSessionStore::new(paths.sessions_dir()));
    let checkpoint_store: Arc<dyn CheckpointStore> =
        Arc::new(FileCheckpointStore::new(paths.checkpoints_dir()));

    let mut post_edit_listeners: Vec<Arc<dyn PostEditListener>> = Vec::new();
    if !hook_runner.is_empty() {
        post_edit_listeners.push(Arc::new(hook_runner));
    }
    if !lsp_manager.is_empty() {
        post_edit_listeners.push(lsp_manager);
    }

    // Snapshot shared tool instances (including LSP, excluding interactive prompters) for subagents.
    let base_tools_arc = Arc::new(registry.filtered(|t| t.name() != "ask_user_question"));

    // Wire interactive clarification prompters for TUI (modal) and REPL (inline terminal).
    if use_tui {
        registry.register(AskUserQuestionTool::new(Arc::new(TuiPrompter::new(
            question_tx,
        ))));
    } else if cli.prompt.is_none() && !cli.acp && cli.command.is_none() {
        registry.register(AskUserQuestionTool::new(Arc::new(
            repl::TerminalPrompter::new(Arc::clone(&io_lock)),
        )));
    }
    registry.register(
        SubagentTool::explorer(explorer_provider, Arc::clone(&base_tools_arc))
            .with_permission_policy(permission_policy.clone()),
    );
    registry.register(
        SubagentTool::worker(
            Arc::clone(&shared_provider),
            Arc::clone(&base_tools_arc),
            Arc::clone(&approval),
        )
        .with_permission_policy(permission_policy.clone())
        .with_checkpoint_store(Arc::clone(&checkpoint_store))
        .with_post_edit_listeners(post_edit_listeners.clone()),
    );

    let mut agent_cfg = AgentConfig {
        auto_approve: cli.auto,
        max_steps: runtime_cfg.resolved_max_steps(),
        mode: if cli.plan {
            AgentMode::Plan
        } else {
            runtime_cfg.resolved_mode()
        },
        permission_policy,
        ..AgentConfig::default()
    };

    append_prompt_section(
        &mut agent_cfg.system_prompt,
        &load_global_instructions(&paths),
    );
    append_prompt_section(
        &mut agent_cfg.system_prompt,
        &load_project_instructions(&workspace),
    );
    append_prompt_section(
        &mut agent_cfg.system_prompt,
        &load_project_memory(&workspace),
    );
    append_prompt_section(
        &mut agent_cfg.system_prompt,
        &build_repo_map(&workspace, 60),
    );
    append_prompt_section(
        &mut agent_cfg.system_prompt,
        &format_skills_prompt_section(&skills),
    );

    let mut agent = Agent::new(
        initial_provider,
        Arc::new(registry),
        approval,
        ToolContext::new(workspace.clone()).with_sandbox_mode(sandbox_mode),
        agent_cfg,
    )
    .with_session_store(Arc::clone(&session_store))
    .with_checkpoint_store(checkpoint_store);

    for listener in post_edit_listeners {
        agent = agent.with_post_edit_listener(listener);
    }

    if provider_cfg.kind != ProviderKind::Ollama && provider_cfg.api_key.is_empty() {
        let key_env = match provider_cfg.kind {
            ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
            ProviderKind::Gemini => "GEMINI_API_KEY",
            ProviderKind::OpenAi => "OPENAI_API_KEY",
            ProviderKind::Ollama => "OLLAMA_API_KEY",
        };
        startup_notices.push(format!(
            "No API key found for '{}'. Set {} or pass --api-key (or switch with /provider ollama).",
            provider_cfg.kind.as_str(),
            key_env
        ));
    }

    if let Some(prefix) = &cli.resume {
        if let Some(msg) =
            resume_session_by_prefix(&mut agent, session_store.as_ref(), &workspace_str, prefix)
                .await?
        {
            startup_notices.push(msg);
        } else {
            startup_notices.push(format!(
                "No saved session matched '{}'. Started new session {}.",
                prefix,
                agent.session_id()
            ));
        }
    } else if cli.continue_last {
        let sessions = session_store.list_sessions(Some(&workspace_str)).await?;
        if let Some(latest) = sessions.first()
            && let Some(msg) = resume_session_by_prefix(
                &mut agent,
                session_store.as_ref(),
                &workspace_str,
                &latest.id,
            )
            .await?
        {
            startup_notices.push(msg);
        }
    }

    Ok(AppRuntime {
        agent,
        provider_cfg,
        shared_provider,
        session_store,
        active_rules,
        custom_commands,
        skills,
        workspace,
        workspace_str,
        paths,
        io_lock,
        startup_notices,
        approval_rx,
        question_rx,
    })
}

fn append_prompt_section(target: &mut String, section: &str) {
    if !section.is_empty() {
        target.push_str("\n\n");
        target.push_str(section);
    }
}
