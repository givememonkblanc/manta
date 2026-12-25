use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context, Result};
use rustcode_core::{
    Agent, AgentConfig, AgentMode, ApprovalHandler, AutoApproveHandler, CheckpointStore,
    McpServerSpec, PermissionPolicy, PermissionRule, PostEditListener, ProviderConfig,
    ProviderKind, RuntimeConfig, SandboxMode, SessionStore, SharedProvider, ShellHookRunner,
    SubagentTool, ToolContext, ToolRegistry, build_repo_map, load_project_instructions,
};
use rustcode_lsp::{LspManager, register_lsp_tools};
use rustcode_mcp::connect_and_register_mcp_servers;
use rustcode_providers::create_provider_with_oauth_hook;
use rustcode_storage::{
    AppPaths, CustomCommand, FileCheckpointStore, FileSessionStore, SkillSummary, discover_skills,
    format_skills_prompt_section, load_custom_commands, load_global_instructions,
    load_runtime_config, load_saved_credentials, load_ui_state, save_oauth_token,
};
use rustcode_tools::{
    AskUserQuestionTool, ReadSkillTool, register_coding_tools,
    register_remote_device_tools_with_token,
};
use rustcode_tui::{PendingApproval, PendingQuestion, TuiApprovalHandler, TuiPrompter};
use tokio::sync::mpsc;

use super::env::{
    build_provider_config, detect_provider_kind, resume_latest_session, resume_session_by_prefix,
};
use super::terminal as repl;
use crate::{Cli, Commands, ResumeTarget};

/// Assembled runtime state shared across one-shot, TUI, and REPL execution modes.
pub struct AppRuntime {
    pub agent: Agent,
    pub provider_cfg: ProviderConfig,
    pub shared_provider: SharedProvider,
    pub session_store: Arc<dyn SessionStore>,
    pub runtime_cfg: RuntimeConfig,
    pub approval_handler: Arc<dyn ApprovalHandler>,
    pub active_rules: Vec<PermissionRule>,
    pub custom_commands: HashMap<String, CustomCommand>,
    pub skills: Vec<SkillSummary>,
    pub workspace: PathBuf,
    pub workspace_str: String,
    pub paths: AppPaths,
    pub io_lock: Arc<Mutex<()>>,
    pub startup_notices: Vec<String>,
    pub open_session_picker: bool,
    pub open_setup_picker: bool,
    pub approval_rx: mpsc::UnboundedReceiver<PendingApproval>,
    pub question_rx: mpsc::UnboundedReceiver<PendingQuestion>,
}

pub async fn build_runtime(cli: &Cli, use_tui: bool) -> Result<AppRuntime> {
    build_runtime_with_extra_mcp(cli, use_tui, &[], None).await
}

pub async fn build_runtime_with_extra_mcp(
    cli: &Cli,
    use_tui: bool,
    extra_mcp_servers: &[McpServerSpec],
    handler: Option<Arc<dyn rustcode_core::ApprovalHandler>>,
) -> Result<AppRuntime> {
    let workspace = match &cli.cwd {
        Some(p) => p.clone(),
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    // Normalize to an absolute, symlink-free path so session storage matches the
    // same workspace regardless of how it was launched (relative cwd, `..`, symlinks).
    let workspace = workspace
        .canonicalize()
        .or_else(|_| {
            // Workspace may not exist yet (fresh project); fall back to an absolute path.
            let abs = if workspace.is_absolute() {
                workspace.clone()
            } else {
                std::env::current_dir()?.join(&workspace)
            };
            Ok::<_, std::io::Error>(abs)
        })
        .context("Failed to normalize workspace path")?;
    let workspace_str = workspace.display().to_string();
    let paths = AppPaths::resolve();

    let runtime_cfg = load_runtime_config(&paths, &workspace)?;
    let saved_creds = load_saved_credentials(&paths);
    let ui_state = load_ui_state(&paths);
    let reuse_saved_native = ui_state.last_backend.as_deref().unwrap_or("native") == "native"
        && cli.provider.is_none()
        && runtime_cfg.default_provider.is_none();

    let saved_key_provider = ["openai", "anthropic", "gemini"]
        .into_iter()
        .find(|p| saved_creds.get(p).is_some());
    let has_saved_chatgpt = saved_creds.get_oauth("chatgpt").is_some();

    let has_env_key = [
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ]
    .iter()
    .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()));

    let remora_installed = super::remora::remora_dir(&paths)
        .join("router.json")
        .is_file()
        || super::remora::find_remora_binary().is_some();

    let explicit_provider = cli
        .provider
        .as_deref()
        .or(runtime_cfg.default_provider.as_deref())
        .or_else(|| {
            reuse_saved_native
                .then_some(ui_state.last_provider.as_deref())
                .flatten()
        })
        .or_else(|| (!has_env_key && has_saved_chatgpt).then_some("chatgpt"))
        .or_else(|| (!has_env_key).then_some(saved_key_provider).flatten())
        .or_else(|| {
            let no_direct_override = !has_env_key
                && cli.api_key.is_none()
                && cli.base_url.is_none()
                && runtime_cfg.default_base_url.is_none()
                && runtime_cfg.default_api_key.is_none();
            (no_direct_override && remora_installed).then_some("remora")
        });
    let explicit_model = cli
        .model
        .as_deref()
        .or(runtime_cfg.default_model.as_deref())
        .or_else(|| {
            reuse_saved_native
                .then_some(ui_state.last_model.as_deref())
                .flatten()
        });

    let is_explicit_remora =
        explicit_provider.is_some_and(|p| p.trim().eq_ignore_ascii_case("remora"));
    if is_explicit_remora
        && !super::remora::remora_dir(&paths)
            .join("router.json")
            .is_file()
    {
        let _ = super::remora::ensure_remora_config(&paths);
    }
    let kind = if is_explicit_remora {
        ProviderKind::OpenAi
    } else {
        detect_provider_kind(explicit_provider)?
    };
    let explicit_base_url = if is_explicit_remora {
        Some(super::env::REMORA_BASE_URL)
    } else {
        cli.base_url
            .as_deref()
            .or(runtime_cfg.default_base_url.as_deref())
    };
    let explicit_model = explicit_model.or(is_explicit_remora.then_some("remora-gate"));
    let remora_key = if cli.api_key.is_none() && matches!(kind, ProviderKind::OpenAi) {
        super::env::remora_key(
            &paths.config_dir,
            explicit_base_url,
            std::env::var("MANTA_REMORA_CLIENT")
                .as_deref()
                .unwrap_or("manta"),
        )?
    } else {
        None
    };
    let explicit_api_key = cli
        .api_key
        .as_deref()
        .or(remora_key.as_deref())
        .or(runtime_cfg.default_api_key.as_deref());
    let prompt_caching = runtime_cfg.resolved_prompt_caching();
    let mut provider_cfg = build_provider_config(
        kind,
        explicit_model,
        explicit_api_key,
        explicit_base_url,
        prompt_caching,
    );
    if provider_cfg.kind == ProviderKind::ChatGpt
        && let Some(oauth) = saved_creds.get_oauth("chatgpt").cloned()
    {
        if provider_cfg.api_key.is_empty() {
            provider_cfg.api_key = oauth.access_token.clone();
        }
        provider_cfg.oauth = Some(oauth);
    } else if provider_cfg.api_key.is_empty()
        && let Some(saved) = saved_creds.get(kind.as_str())
    {
        provider_cfg.api_key = saved.to_string();
    }

    let io_lock = Arc::new(Mutex::new(()));
    let (approval_tx, approval_rx) = mpsc::unbounded_channel();
    let (question_tx, question_rx) = mpsc::unbounded_channel();

    let env_sandbox = std::env::var("MANTA_SANDBOX")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("RUSTCODE_SANDBOX")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    let sandbox_mode = cli
        .sandbox
        .as_deref()
        .or(runtime_cfg.sandbox.as_deref())
        .or(env_sandbox.as_deref())
        .map(SandboxMode::from_str_lossy)
        .unwrap_or(SandboxMode::Off);

    let approval: Arc<dyn rustcode_core::ApprovalHandler> = if let Some(handler) = handler {
        handler
    } else if cli.auto {
        Arc::new(AutoApproveHandler)
    } else if use_tui {
        Arc::new(TuiApprovalHandler::new(approval_tx))
    } else {
        Arc::new(repl::TerminalApprovalHandler::new(Arc::clone(&io_lock)))
    };

    let refresh_paths = paths.clone();
    let oauth_hook: rustcode_providers::chatgpt::TokenRefreshHook = Arc::new(move |tok| {
        let _ = save_oauth_token(&refresh_paths, "chatgpt", tok.clone());
    });
    let initial_provider =
        create_provider_with_oauth_hook(provider_cfg.clone(), Some(Arc::clone(&oauth_hook)));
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
            Arc::new(RwLock::new(create_provider_with_oauth_hook(
                sub_cfg,
                Some(oauth_hook),
            )))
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
            .or_else(|| std::env::var("MANTA_HUB_TOKEN").ok())
            .or_else(|| std::env::var("RUSTCODE_HUB_TOKEN").ok());
        register_remote_device_tools_with_token(
            &mut registry,
            hub_url,
            &format!("rustcode-cli-{}", uuid::Uuid::new_v4().simple()),
            hub_token.as_deref(),
        );
        startup_notices.push(format!(
            "Connected remote device tools to manta-hub at {hub_url}"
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
    } else if cli.prompt.is_none() && !cli.acp && !matches!(cli.command, Some(Commands::Acp)) {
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
        project_memory: true,
        verification_command: cli.verify.clone(),
        max_steps: runtime_cfg.resolved_max_steps(),
        budget: runtime_cfg.budget.clone().unwrap_or_default(),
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
        &build_repo_map(&workspace, 60),
    );
    append_prompt_section(
        &mut agent_cfg.system_prompt,
        &format_skills_prompt_section(&skills),
    );

    let mut agent = Agent::new(
        initial_provider,
        Arc::new(registry),
        Arc::clone(&approval),
        ToolContext::new(workspace.clone()).with_sandbox_mode(sandbox_mode),
        agent_cfg,
    )
    .with_session_store(Arc::clone(&session_store))
    .with_checkpoint_store(checkpoint_store);

    for listener in post_edit_listeners {
        agent = agent.with_post_edit_listener(listener);
    }

    let interactive =
        cli.prompt.is_none() && !cli.acp && !matches!(cli.command, Some(Commands::Acp));
    let using_remora = super::env::is_remora_url(&provider_cfg.base_url);
    if interactive && (using_remora || (provider_cfg.api_key.is_empty() && remora_installed)) {
        match super::remora::prepare_remora_console(&paths).await {
            // Stay clean on startup when Remora is already configured with models.
            // Only show the setup notice when the user still needs to connect a provider.
            Ok(info) if !info.has_models => {
                startup_notices.push(super::remora::format_console_notice(&info));
            }
            Ok(_) => {}
            Err(err) if using_remora => startup_notices.push(format!("Remora: {err}")),
            Err(_) => {}
        }
    }

    let ollama_up = if provider_cfg.kind == ProviderKind::Ollama {
        super::model_picker::ollama_is_reachable(Some(&provider_cfg.base_url)).await
    } else {
        false
    };
    let provider_ready = super::model_picker::native_provider_is_ready(&provider_cfg, ollama_up);

    if !using_remora && !provider_ready {
        match provider_cfg.kind {
            ProviderKind::Ollama => {
                let ollama_installed = super::model_picker::command_exists("ollama");
                let ollama_hint = if ollama_installed {
                    "Ollama is installed but not running (start with `ollama serve`)."
                } else {
                    "No local Ollama server was detected."
                };
                startup_notices.push(format!(
                    "No AI provider is configured yet ({ollama_hint}) — choose **ChatGPT (OAuth)**, an **API key**, **Remora**, or **Ollama** below (or run `/login` anytime)."
                ));
            }
            ProviderKind::ChatGpt => {
                startup_notices.push(
                    "ChatGPT account is not signed in yet. Run `/login chatgpt` (no Codex CLI required) or choose another provider."
                        .to_string(),
                );
            }
            ProviderKind::Anthropic | ProviderKind::Gemini | ProviderKind::OpenAi => {
                let key_env = match provider_cfg.kind {
                    ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
                    ProviderKind::Gemini => "GEMINI_API_KEY",
                    ProviderKind::OpenAi => "OPENAI_API_KEY",
                    _ => "",
                };
                startup_notices.push(format!(
                    "No API key found for '{}'. Set {}, pass --api-key, or run `/model` / `/login` to sign in.",
                    provider_cfg.kind.as_str(),
                    key_env
                ));
            }
        }
    }

    let mut open_session_picker = false;
    match cli.resume_target() {
        Some(ResumeTarget::Prefix(prefix)) => {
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
        }
        Some(ResumeTarget::Latest) => {
            if let Some(msg) =
                resume_latest_session(&mut agent, session_store.as_ref(), &workspace_str).await?
            {
                startup_notices.push(msg);
            } else {
                startup_notices.push(format!(
                    "No saved sessions for this workspace yet. Started new session {}.",
                    agent.session_id()
                ));
            }
        }
        Some(ResumeTarget::Pick) if cli.prompt.is_some() => {
            // Non-interactive one-shot mode has no picker UI; fall back to the latest session.
            if let Some(msg) =
                resume_latest_session(&mut agent, session_store.as_ref(), &workspace_str).await?
            {
                startup_notices.push(msg);
            } else {
                startup_notices.push(format!(
                    "No saved sessions for this workspace yet. Started new session {}.",
                    agent.session_id()
                ));
            }
        }
        Some(ResumeTarget::Pick) => {
            open_session_picker = true;
        }
        None => {}
    }

    let open_setup_picker = use_tui && !open_session_picker && !provider_ready;

    Ok(AppRuntime {
        agent,
        provider_cfg,
        shared_provider,
        session_store,
        runtime_cfg,
        approval_handler: approval,
        active_rules,
        custom_commands,
        skills,
        workspace,
        workspace_str,
        paths,
        io_lock,
        startup_notices,
        open_session_picker,
        open_setup_picker,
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
