use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use anyhow::Result;
use rustcode_core::{
    Agent, AgentMode, ApprovalHandler, CancellationToken, McpServerSpec, Message, PermissionRule,
    ProviderConfig, ProviderKind, RuntimeConfig, SessionStore, SharedProvider,
    estimate_messages_tokens, extract_image_attachments,
};
use rustcode_mcp::{ExternalAgentClient, ExternalBackendConfig, ExternalBackendKind};
use rustcode_providers::catalog::{estimate_usage_cost_usd, lookup_model};
use rustcode_providers::create_provider_with_oauth_hook;
use rustcode_storage::{
    AppPaths, CustomCommand, SkillSummary, load_saved_credentials, record_model_selection,
    save_oauth_token, save_provider_api_key,
};
use rustcode_tui::{
    ModelPicker, ModelPickerAction, PendingApproval, PendingQuestion, SessionPicker,
    SessionPickerItem, TuiApp, TuiMeta, UiAction, UiUpdate, run_tui, scan_workspace_files,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use crate::Cli;
use crate::modes::external::commands::{SlashOutcome, execute_backend_slash_command};
use crate::runtime::bootstrap::{AppRuntime, build_runtime_with_extra_mcp};
use crate::runtime::commands::{CommandContext, CommandOutcome, execute_slash_command};
use crate::runtime::doctor::{
    build_handoff_context, copy_to_clipboard, open_url_in_browser, run_doctor_report,
};
use crate::runtime::env::{
    REMORA_BASE_URL, build_provider_config, detect_git_branch, is_remora_url, remora_key,
    remora_product_name, resume_session_by_prefix,
};
use crate::runtime::model_picker::{
    auth_command_for, build_unified_model_picker, command_exists, missing_cli_install_hint,
    native_provider_is_ready, ollama_is_reachable,
};

mod worker;

use worker::{NativeState, WorkerCtx};

pub async fn run(runtime: AppRuntime, cli: Cli) -> Result<()> {
    let AppRuntime {
        agent,
        provider_cfg,
        shared_provider,
        session_store,
        runtime_cfg,
        approval_handler,
        active_rules,
        custom_commands,
        skills,
        workspace,
        workspace_str,
        paths,
        startup_notices,
        open_session_picker,
        open_setup_picker,
        approval_rx,
        question_rx,
        ..
    } = runtime;

    let git_branch = detect_git_branch(&workspace);
    let context_window = lookup_model(&provider_cfg.model)
        .map(|m| m.context_window)
        .unwrap_or(128_000);

    let meta = TuiMeta {
        provider: native_provider_badge(&provider_cfg),
        model: provider_cfg.model.clone(),
        session_id: agent.session_id().to_string(),
        workspace: workspace_str.clone(),
        git_branch,
        mode: agent.mode(),
        auto_approve: agent.auto_approve(),
        context_window,
    };

    let files = scan_workspace_files(&workspace);
    let mut app = TuiApp::new(meta, files);
    if !agent.history().is_empty() {
        app.replace_entries_from_history(agent.history());
    }
    let mut cmd_names: Vec<String> = custom_commands.keys().cloned().collect();
    cmd_names.sort();
    app.custom_commands = cmd_names;
    app.estimated_ctx_tokens = estimate_messages_tokens(agent.history());
    for note in startup_notices {
        app.push_notice(note);
    }
    if open_session_picker {
        match load_picker_items(
            session_store.as_ref(),
            Some(&workspace_str),
            agent.session_id(),
        )
        .await
        {
            Ok(items) if !items.is_empty() => {
                app.session_picker = Some(SessionPicker {
                    items,
                    selected: 0,
                    filter: String::new(),
                    all_workspaces: false,
                });
            }
            Ok(_) => {
                app.push_notice(format!(
                    "No saved sessions for this workspace yet. Started new session {}.",
                    agent.session_id()
                ));
            }
            Err(e) => {
                app.push_notice(format!("**Error:** {e:#}"));
            }
        }
    }

    if open_setup_picker && app.session_picker.is_none() {
        let items =
            build_unified_model_picker(&paths, Some(&provider_cfg), None, true).await;
        if !items.is_empty() {
            app.model_picker = Some(ModelPicker {
                items,
                selected: 0,
                filter: String::new(),
                active_tab: 0,
            });
        }
    }

    let steering = agent.steering_handle();
    let native = NativeState {
        agent: Arc::new(AsyncMutex::new(agent)),
        steering,
        provider_cfg,
        shared_provider,
        session_store,
        active_rules,
        custom_commands,
        skills,
    };

    run_unified_tui(
        app,
        Some(native),
        None,
        false,
        cli,
        runtime_cfg,
        approval_handler,
        workspace,
        workspace_str,
        paths,
        approval_rx,
        question_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_external(
    client: Arc<ExternalAgentClient>,
    cli: Cli,
    runtime_cfg: RuntimeConfig,
    approval_handler: Arc<dyn ApprovalHandler>,
    workspace: PathBuf,
    workspace_str: String,
    initial_history: Vec<Message>,
    startup_notices: Vec<String>,
    open_session_picker: bool,
    approval_rx: mpsc::UnboundedReceiver<PendingApproval>,
    question_rx: mpsc::UnboundedReceiver<PendingQuestion>,
) -> Result<()> {
    let paths = AppPaths::resolve();
    let meta = TuiMeta {
        provider: client.provider_badge().to_string(),
        model: client.current_model().await,
        session_id: client.session_id().await,
        workspace: workspace_str.clone(),
        git_branch: detect_git_branch(&workspace),
        mode: client.mode().await,
        auto_approve: cli.auto,
        context_window: client.context_window(),
    };

    let files = scan_workspace_files(&workspace);
    let mut app = TuiApp::new(meta, files);
    if !initial_history.is_empty() {
        app.replace_entries_from_history(&initial_history);
    }
    app.push_notice(format!(
        "Backend: {}. Use `/model`, `/login`, `/resume`, `/sessions`, `/mode`, `/clear`, or Ctrl+R.",
        client.backend_desc()
    ));
    if let Some(hub_url) = &cli.hub {
        app.push_notice(format!("Attached manta-hub MCP server at {hub_url}/mcp"));
    }
    for note in startup_notices {
        app.push_notice(note);
    }
    if open_session_picker {
        match load_external_picker_items(&client, false).await {
            Ok(items) if !items.is_empty() => {
                app.session_picker = Some(SessionPicker {
                    items,
                    selected: 0,
                    filter: String::new(),
                    all_workspaces: false,
                });
            }
            Ok(_) => {
                app.push_notice(format!(
                    "No saved `{}` sessions for this workspace yet.",
                    client.backend_label()
                ));
            }
            Err(e) => {
                app.push_notice(format!("**Error:** {e:#}"));
            }
        }
    }

    run_unified_tui(
        app,
        None,
        Some(client),
        true,
        cli,
        runtime_cfg,
        approval_handler,
        workspace,
        workspace_str,
        paths,
        approval_rx,
        question_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_unified_tui(
    app: TuiApp,
    native: Option<NativeState>,
    external: Option<Arc<ExternalAgentClient>>,
    active_is_external: bool,
    cli: Cli,
    runtime_cfg: RuntimeConfig,
    approval_handler: Arc<dyn ApprovalHandler>,
    workspace: PathBuf,
    workspace_str: String,
    paths: AppPaths,
    approval_rx: mpsc::UnboundedReceiver<PendingApproval>,
    question_rx: mpsc::UnboundedReceiver<PendingQuestion>,
) -> Result<()> {
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<UiAction>();
    let (update_tx, update_rx) = mpsc::unbounded_channel::<UiUpdate>();

    let active_cancel: Arc<AsyncMutex<Option<CancellationToken>>> = Arc::new(AsyncMutex::new(None));
    let last_external_reply: Arc<AsyncMutex<String>> = Arc::new(AsyncMutex::new(String::new()));
    let worker_cancel = Arc::clone(&active_cancel);
    let worker_actions = action_tx.clone();
    let worker_updates = update_tx.clone();
    let auto_approve = cli.auto;

    let worker = tokio::spawn(async move {
        let mut ctx = WorkerCtx {
            active_auth: None,
            native,
            external,
            active_is_external,
            cli,
            runtime_cfg,
            approval_handler,
            workspace,
            workspace_str,
            paths,
            auto_approve,
            worker_cancel,
            last_external_reply,
            worker_actions,
            worker_updates,
            should_quit: false,
        };
        while let Some(action) = action_rx.recv().await {
            ctx.handle_action(action).await;
            if ctx.should_quit {
                break;
            }
        }
    });

    let tui_res = run_tui(app, action_tx, update_rx, approval_rx, question_rx).await;
    if let Some(c) = active_cancel.lock().await.take() {
        c.cancel();
    }
    worker.abort();
    tui_res
}

async fn switch_to_native_model(
    native: &mut Option<NativeState>,
    cli: &Cli,
    runtime_cfg: &RuntimeConfig,
    approval: &Arc<dyn ApprovalHandler>,
    paths: &AppPaths,
    provider_str: &str,
    model: &str,
) -> Result<String> {
    if native.is_none() {
        let mut native_cli = cli.clone();
        native_cli.backend = Some("native".into());
        native_cli.provider = Some(provider_str.to_string());
        if !model.trim().is_empty() {
            native_cli.model = Some(model.to_string());
        }
        native_cli.resume = None;
        native_cli.continue_last = false;
        native_cli.command = None;
        let rt = build_runtime_with_extra_mcp(&native_cli, true, &[], Some(Arc::clone(approval)))
            .await?;
        let steering = rt.agent.steering_handle();
        *native = Some(NativeState {
            agent: Arc::new(AsyncMutex::new(rt.agent)),
            steering,
            provider_cfg: rt.provider_cfg,
            shared_provider: rt.shared_provider,
            session_store: rt.session_store,
            active_rules: rt.active_rules,
            custom_commands: rt.custom_commands,
            skills: rt.skills,
        });
    }

    let nat = native.as_mut().unwrap();
    let is_remora = provider_str.trim().eq_ignore_ascii_case("remora");
    let kind = if is_remora {
        ProviderKind::OpenAi
    } else {
        ProviderKind::from_str(provider_str)?
    };
    let saved_creds = load_saved_credentials(paths);
    let base_url = if is_remora {
        Some(REMORA_BASE_URL)
    } else if kind == nat.provider_cfg.kind && !is_remora_url(&nat.provider_cfg.base_url) {
        Some(nat.provider_cfg.base_url.as_str())
    } else {
        runtime_cfg
            .default_base_url
            .as_deref()
            .filter(|u| !is_remora_url(u))
    };
    let mut remora_install_note: Option<String> = None;
    let remora = if is_remora {
        if crate::runtime::remora::find_remora_binary().is_none()
            && !crate::runtime::model_picker::remora_is_reachable().await
        {
            let bin = crate::runtime::remora::install_remora_binary()
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Remora auto-install failed ({e:#}). Kept current model `{}`.",
                        nat.provider_cfg.model
                    )
                })?;
            remora_install_note = Some(format!("Installed Remora at `{}`.", bin.display()));
        }
        let _ = crate::runtime::remora::ensure_remora_config(paths);
        if let Ok(info) = crate::runtime::remora::prepare_remora_console(paths).await {
            let notice = crate::runtime::remora::format_console_notice(&info);
            remora_install_note = Some(match remora_install_note {
                Some(prefix) => format!("{prefix}\n{notice}"),
                None => notice,
            });
        }
        match remora_key(&paths.config_dir, Some(REMORA_BASE_URL), &remora_product_name())? {
            Some(k) => Some(k),
            None => anyhow::bail!(
                "Remora is not configured. Kept current model `{}` — run `/remora` or `/login`.",
                nat.provider_cfg.model
            ),
        }
    } else {
        None
    };

    let target_model = if model.trim().is_empty() {
        is_remora.then_some("remora-gate")
    } else {
        Some(model)
    };
    let mut next_cfg = build_provider_config(
        kind,
        target_model,
        remora.as_deref(),
        base_url,
        nat.provider_cfg.prompt_caching,
    );
    if kind == ProviderKind::ChatGpt {
        let Some(oauth) = saved_creds.get_oauth("chatgpt").cloned() else {
            anyhow::bail!(
                "ChatGPT account is not signed in yet. Run `/login chatgpt` (native OAuth — no Codex CLI required)."
            );
        };
        if next_cfg.api_key.is_empty() {
            next_cfg.api_key = oauth.access_token.clone();
        }
        next_cfg.oauth = Some(oauth);
    } else if !is_remora
        && next_cfg.api_key.is_empty()
        && let Some(saved) = saved_creds.get(kind.as_str())
    {
        next_cfg.api_key = saved.to_string();
    }

    if !is_remora
        && matches!(
            kind,
            ProviderKind::OpenAi | ProviderKind::Anthropic | ProviderKind::Gemini
        )
        && next_cfg.api_key.trim().is_empty()
    {
        anyhow::bail!(
            "No API key configured for `{}`. Kept current model `{}` — run `/login {}` to save a key.",
            kind.as_str(),
            nat.provider_cfg.model,
            kind.as_str()
        );
    }

    if kind == ProviderKind::Ollama && !ollama_is_reachable(Some(&next_cfg.base_url)).await {
        if command_exists("ollama") {
            anyhow::bail!(
                "Ollama is installed but not running at `{}`.\n\
                 Start it with `ollama serve` (and `ollama pull {}`), or run `/login` to use ChatGPT (OAuth) or an API key.",
                next_cfg.base_url,
                next_cfg.model
            );
        }
        anyhow::bail!(
            "Ollama is not installed.\n\
             Install from https://ollama.com/download (Linux: `curl -fsSL https://ollama.com/install.sh | sh`), \
             or run `/login` to use ChatGPT (OAuth) or an API key."
        );
    }

    nat.provider_cfg = next_cfg;
    let refresh_paths = paths.clone();
    let oauth_hook: rustcode_providers::chatgpt::TokenRefreshHook = Arc::new(move |tok| {
        let _ = save_oauth_token(&refresh_paths, "chatgpt", tok.clone());
    });
    let next_provider = create_provider_with_oauth_hook(nat.provider_cfg.clone(), Some(oauth_hook));
    *nat.shared_provider
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Arc::clone(&next_provider);
    let mut ag = nat.agent.lock().await;
    ag.set_provider(next_provider);
    let base_msg = format!(
        "Switched model to `{}` ({}).",
        nat.provider_cfg.model,
        native_provider_badge(&nat.provider_cfg)
    );
    Ok(match remora_install_note {
        Some(note) => format!("{base_msg}\n{note}"),
        None => base_msg,
    })
}

#[allow(clippy::too_many_arguments)]
async fn switch_to_external_backend(
    external: &mut Option<Arc<ExternalAgentClient>>,
    kind: ExternalBackendKind,
    model: &str,
    mode: Option<AgentMode>,
    handoff_instructions: Option<String>,
    workspace: &Path,
    cli: &Cli,
    runtime_cfg: &RuntimeConfig,
    approval: &Arc<dyn ApprovalHandler>,
    updates: &mpsc::UnboundedSender<UiUpdate>,
) -> Result<String> {
    if let Some(existing) = external.as_ref()
        && existing.kind() == kind
    {
        if !model.trim().is_empty() {
            existing.set_model(model).await?;
        }
        return Ok(format!(
            "Switched `{}` model to `{}`.",
            existing.backend_label(),
            existing.current_model().await
        ));
    }

    let _ = updates.send(UiUpdate::Notice(format!(
        "Connecting to {}...",
        kind.display_desc()
    )));

    let mut specs = runtime_cfg.mcp_servers.clone();
    if let Some(hub_url) = &cli.hub {
        let hub_token = cli
            .hub_token
            .clone()
            .or_else(|| std::env::var("RUSTCODE_HUB_TOKEN").ok());
        specs.push(McpServerSpec::http_bearer(
            "rustcode_hub",
            format!("{}/mcp", hub_url.trim_end_matches('/')),
            hub_token.as_deref(),
        ));
    }

    let had_handoff = handoff_instructions.is_some();
    let cfg = ExternalBackendConfig {
        kind,
        cwd: workspace.to_path_buf(),
        mcp_servers: specs,
        approval: Arc::clone(approval),
        auto_approve: cli.auto,
        model: (!model.trim().is_empty()).then(|| model.to_string()),
        mode,
        instructions: handoff_instructions,
        ephemeral: false,
    };
    let client = Arc::new(ExternalAgentClient::connect(cfg).await?);
    let active_model = client.current_model().await;
    let label = client.backend_label().to_string();
    *external = Some(client);
    if had_handoff {
        Ok(format!(
            "Switched to `{label}` (`{active_model}`) with recent conversation context handed off."
        ))
    } else {
        Ok(format!("Switched to `{label}` (`{active_model}`)."))
    }
}

async fn send_session_picker(
    active_is_external: bool,
    external: Option<&Arc<ExternalAgentClient>>,
    native: Option<&NativeState>,
    workspace_str: &str,
    all_workspaces: bool,
    updates: &mpsc::UnboundedSender<UiUpdate>,
) {
    let res = if active_is_external
        && let Some(client) = external
    {
        load_external_picker_items(client, all_workspaces).await
    } else if let Some(nat) = native {
        let current_id = nat.agent.lock().await.session_id().to_string();
        let ws_filter = (!all_workspaces).then_some(workspace_str);
        load_picker_items(nat.session_store.as_ref(), ws_filter, &current_id).await
    } else {
        Ok(Vec::new())
    };
    match res {
        Ok(items) => {
            let _ = updates.send(UiUpdate::OpenSessionPicker {
                items,
                all_workspaces,
            });
        }
        Err(e) => {
            let _ = updates.send(UiUpdate::Error(format!("{e:#}")));
        }
    }
}

async fn load_picker_items(
    session_store: &dyn SessionStore,
    workspace_filter: Option<&str>,
    current_id: &str,
) -> Result<Vec<SessionPickerItem>> {
    let list = session_store.list_sessions(workspace_filter).await?;
    Ok(list
        .into_iter()
        .take(30)
        .map(|s| SessionPickerItem {
            is_current: s.id == current_id,
            id: s.id,
            title: s.title,
            message_count: s.message_count,
            updated_at_epoch_secs: s.updated_at_epoch_secs,
            workspace: s.workspace,
        })
        .collect())
}

async fn load_external_picker_items(
    client: &ExternalAgentClient,
    all_workspaces: bool,
) -> Result<Vec<SessionPickerItem>> {
    let current_id = client.session_id().await;
    let list = client.list_sessions_scoped(all_workspaces).await?;
    Ok(list
        .into_iter()
        .take(30)
        .map(|s| SessionPickerItem {
            is_current: s.id == current_id,
            id: s.id,
            title: s.title,
            message_count: s.message_count,
            updated_at_epoch_secs: s.updated_at_epoch_secs,
            workspace: s.workspace,
        })
        .collect())
}

async fn resume_external_in_tui(
    client: &ExternalAgentClient,
    id: &str,
    auto_approve: bool,
    tx: &mpsc::UnboundedSender<UiUpdate>,
) {
    match client.resume_session(id).await {
        Ok((sid, history)) => {
            if !history.is_empty() {
                let _ = tx.send(UiUpdate::ReplaceHistory(history.clone()));
            }
            let _ = tx.send(UiUpdate::Notice(format!(
                "Resumed `{}` session `{sid}` ({} messages).",
                client.backend_label(),
                history.len()
            )));
        }
        Err(e) => {
            let _ = tx.send(UiUpdate::Error(format!("Failed to resume `{id}`: {e:#}")));
        }
    }
    send_external_sync(client, auto_approve, tx).await;
}

fn spawn_native_turn(
    agent: Arc<AsyncMutex<Agent>>,
    prompt: String,
    provider_cfg: ProviderConfig,
    upd: mpsc::UnboundedSender<UiUpdate>,
) -> CancellationToken {
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();

    tokio::spawn(async move {
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let upd_fwd = upd.clone();
        let fwd = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                let _ = upd_fwd.send(UiUpdate::AgentEvent(ev));
            }
        });

        let mut ag = agent.lock().await;
        let res = rustcode_storage::reef::observe_turn(
            "native",
            ag.provider().model().to_owned(),
            ev_tx,
            |ev_tx| ag.run_turn_cancellable(prompt, ev_tx, cancel_clone),
        )
        .await;
        let _ = fwd.await;

        if let Err(err) = res {
            let _ = upd.send(UiUpdate::Error(format_turn_error(&err)));
        }
        send_sync(&ag, &provider_cfg, &upd);
        let _ = upd.send(UiUpdate::TurnEnded);
    });

    cancel
}

fn spawn_external_turn(
    client: Arc<ExternalAgentClient>,
    prompt: String,
    workspace: PathBuf,
    auto_approve: bool,
    last_reply: Arc<AsyncMutex<String>>,
    upd: mpsc::UnboundedSender<UiUpdate>,
) -> CancellationToken {
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();

    tokio::spawn(async move {
        let images = extract_image_attachments(&workspace, &prompt);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let upd_fwd = upd.clone();
        let reply_buf = Arc::clone(&last_reply);
        let fwd = tokio::spawn(async move {
            let mut collected = String::new();
            while let Some(ev) = ev_rx.recv().await {
                if let rustcode_core::AgentEvent::TextDelta(ref chunk) = ev {
                    collected.push_str(chunk);
                }
                let _ = upd_fwd.send(UiUpdate::AgentEvent(ev));
            }
            if !collected.trim().is_empty() {
                *reply_buf.lock().await = collected;
            }
        });

        let res = rustcode_storage::reef::observe_turn(
            client.provider_badge(),
            client.current_model().await,
            ev_tx,
            |ev_tx| client.prompt(&prompt, &images, ev_tx, cancel_clone),
        )
        .await;
        let _ = fwd.await;

        if let Err(err) = res {
            let _ = upd.send(UiUpdate::Error(format_turn_error(&err)));
        }
        send_external_sync(&client, auto_approve, &upd).await;
        let _ = upd.send(UiUpdate::TurnEnded);
    });

    cancel
}

fn start_in_tui_auth(
    active_auth: &mut Option<(mpsc::UnboundedSender<String>, oneshot::Sender<()>)>,
    backend: &str,
    paths: &AppPaths,
    updates: &mpsc::UnboundedSender<UiUpdate>,
    actions: &mpsc::UnboundedSender<UiAction>,
) {
    if backend.trim().eq_ignore_ascii_case("chatgpt") {
        start_native_chatgpt_auth(active_auth, paths.clone(), updates, actions);
        return;
    }

    let Some((cmd, args)) = auth_command_for(backend) else {
        let _ = updates.send(UiUpdate::Error(format!(
            "Unsupported sign-in target `{backend}`."
        )));
        return;
    };
    if !command_exists(cmd) {
        let _ = updates.send(UiUpdate::Notice(missing_cli_install_hint(backend)));
        return;
    }
    if let Some((_, prev_cancel)) = active_auth.take() {
        let _ = prev_cancel.send(());
    }

    let command_display = format!("{cmd} {}", args.join(" "));
    let _ = updates.send(UiUpdate::AuthStarted {
        backend: backend.to_string(),
        command: command_display,
    });

    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    *active_auth = Some((stdin_tx, cancel_tx));

    let backend_owned = backend.to_string();
    let cmd_owned = cmd.to_string();
    let upd = updates.clone();
    let act = actions.clone();

    tokio::spawn(async move {
        let mut child = match tokio::process::Command::new(&cmd_owned)
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(err) => {
                let _ = upd.send(UiUpdate::AuthClosed);
                let _ = act.send(UiAction::AuthFinished {
                    backend: backend_owned.clone(),
                    success: false,
                    message: format!(
                        "Failed to start `{cmd_owned}` for `{backend_owned}` sign-in: {err}"
                    ),
                });
                return;
            }
        };

        if let Some(mut child_stdin) = child.stdin.take() {
            tokio::spawn(async move {
                while let Some(line) = stdin_rx.recv().await {
                    if child_stdin.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    if child_stdin.write_all(b"\n").await.is_err() {
                        break;
                    }
                    let _ = child_stdin.flush().await;
                }
            });
        }

        if let Some(stdout) = child.stdout.take() {
            let tx = upd.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                let mut copied_url = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = strip_ansi(&line);
                    if !clean.trim().is_empty() {
                        if !copied_url
                            && let Some(url) = rustcode_tui::extract_first_url(&clean)
                        {
                            copied_url = true;
                            if let Ok(tool) = copy_to_clipboard(&url) {
                                let _ = tx.send(UiUpdate::AuthStatus(format!(
                                    "✓ URL 클립보드 자동 복사됨 ({tool}) · 브라우저 주소창에 Ctrl+V"
                                )));
                            }
                        }
                        let _ = tx.send(UiUpdate::AuthOutput(clean));
                    }
                }
            });
        }

        if let Some(stderr) = child.stderr.take() {
            let tx = upd.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                let mut copied_url = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = strip_ansi(&line);
                    if !clean.trim().is_empty() {
                        if !copied_url
                            && let Some(url) = rustcode_tui::extract_first_url(&clean)
                        {
                            copied_url = true;
                            if let Ok(tool) = copy_to_clipboard(&url) {
                                let _ = tx.send(UiUpdate::AuthStatus(format!(
                                    "✓ URL 클립보드 자동 복사됨 ({tool}) · 브라우저 주소창에 Ctrl+V"
                                )));
                            }
                        }
                        let _ = tx.send(UiUpdate::AuthOutput(clean));
                    }
                }
            });
        }

        tokio::select! {
            _ = &mut cancel_rx => {
                let _ = child.kill().await;
            }
            status_res = child.wait() => {
                let _ = upd.send(UiUpdate::AuthClosed);
                let (success, message) = match status_res {
                    Ok(status) if status.success() => (
                        true,
                        format!("Signed in to `{backend_owned}` successfully."),
                    ),
                    Ok(status) => (
                        false,
                        format!(
                            "`{cmd_owned}` exited with status {} during `{backend_owned}` sign-in.",
                            status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into())
                        ),
                    ),
                    Err(err) => (false, format!("`{cmd_owned}` wait error: {err}")),
                };
                let _ = act.send(UiAction::AuthFinished {
                    backend: backend_owned,
                    success,
                    message,
                });
            }
        }
    });
}

fn start_native_chatgpt_auth(
    active_auth: &mut Option<(mpsc::UnboundedSender<String>, oneshot::Sender<()>)>,
    paths: AppPaths,
    updates: &mpsc::UnboundedSender<UiUpdate>,
    actions: &mpsc::UnboundedSender<UiAction>,
) {
    use rustcode_providers::chatgpt::{
        CHATGPT_CALLBACK_PORT, PkceChallenge, build_authorize_url, exchange_authorization_code,
        extract_code_from_callback,
    };

    if let Some((_, prev_cancel)) = active_auth.take() {
        let _ = prev_cancel.send(());
    }

    let pkce = match PkceChallenge::generate() {
        Ok(p) => p,
        Err(err) => {
            let _ = updates.send(UiUpdate::Error(format!(
                "Failed to initialize ChatGPT OAuth: {err:#}"
            )));
            return;
        }
    };
    let auth_url = build_authorize_url(&pkce);

    let _ = updates.send(UiUpdate::AuthStarted {
        backend: "chatgpt".to_string(),
        command: "ChatGPT OAuth (PKCE — no Codex CLI required)".to_string(),
    });
    let _ = updates.send(UiUpdate::AuthOutput(format!("Open in browser: {auth_url}")));

    match open_url_in_browser(&auth_url) {
        Ok(tool) => {
            let _ = updates.send(UiUpdate::AuthStatus(format!(
                "✓ 브라우저로 열었습니다 ({tool}) · 완료되면 자동 연결됩니다"
            )));
        }
        Err(_) => {
            if let Ok(tool) = copy_to_clipboard(&auth_url) {
                let _ = updates.send(UiUpdate::AuthStatus(format!(
                    "✓ URL 클립보드 복사됨 ({tool}) · 브라우저에 붙여넣으세요 (Ctrl+O 열기)"
                )));
            }
        }
    }

    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    *active_auth = Some((stdin_tx, cancel_tx));

    let upd = updates.clone();
    let act = actions.clone();

    tokio::spawn(async move {
        let (cb_tx, mut cb_rx) = oneshot::channel::<String>();
        let listener_handle = match tokio::net::TcpListener::bind((
            "127.0.0.1",
            CHATGPT_CALLBACK_PORT,
        ))
        .await
        {
            Ok(listener) => {
                let _ = upd.send(UiUpdate::AuthOutput(format!(
                    "Listening for callback on http://localhost:{CHATGPT_CALLBACK_PORT}/auth/callback"
                )));
                let _ = upd.send(UiUpdate::AuthOutput(
                    "Or paste the redirected callback URL / code below and press Enter (WSL/SSH fallback)."
                        .to_string(),
                ));
                Some(tokio::spawn(async move {
                    let mut tx = Some(cb_tx);
                    while let Ok((mut stream, _)) = listener.accept().await {
                        let mut buf = [0u8; 4096];
                        let n = tokio::io::AsyncReadExt::read(&mut stream, &mut buf)
                            .await
                            .unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let target = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("");
                        if target.starts_with("/auth/callback") {
                            let html = "<!doctype html><html><body style=\"font-family:sans-serif;padding:2rem\"><h2>Signed in to Manta!</h2><p>You can close this tab and return to your terminal.</p></body></html>";
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                html.len(),
                                html
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.shutdown().await;
                            if let Some(sender) = tx.take() {
                                let _ = sender.send(target.to_string());
                            }
                            break;
                        }
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                }))
            }
            Err(err) => {
                let _ = upd.send(UiUpdate::AuthOutput(format!(
                    "Port {CHATGPT_CALLBACK_PORT} unavailable ({err}). After signing in, paste the redirected URL or code below and press Enter."
                )));
                drop(cb_tx);
                None
            }
        };

        let raw_callback = tokio::select! {
            _ = &mut cancel_rx => {
                if let Some(h) = listener_handle {
                    h.abort();
                }
                return;
            }
            Ok(cb) = &mut cb_rx => cb,
            Some(pasted) = stdin_rx.recv() => pasted,
        };
        if let Some(h) = listener_handle {
            h.abort();
        }

        let _ = upd.send(UiUpdate::AuthOutput(
            "Exchanging authorization code for ChatGPT session token...".to_string(),
        ));
        let outcome = match extract_code_from_callback(&raw_callback, Some(&pkce.state)) {
            Ok(code) => match exchange_authorization_code(&code, &pkce.verifier).await {
                Ok(token) => match save_oauth_token(&paths, "chatgpt", token) {
                    Ok(()) => (
                        true,
                        "Signed in with ChatGPT OAuth (saved locally with 0600 permissions)."
                            .to_string(),
                    ),
                    Err(err) => (false, format!("Failed to save ChatGPT OAuth token: {err:#}")),
                },
                Err(err) => (false, format!("ChatGPT token exchange failed: {err:#}")),
            },
            Err(err) => (false, format!("Invalid OAuth callback: {err:#}")),
        };

        let _ = upd.send(UiUpdate::AuthClosed);
        let _ = act.send(UiAction::AuthFinished {
            backend: "chatgpt".to_string(),
            success: outcome.0,
            message: outcome.1,
        });
    });
}

fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for nc in chars.by_ref() {
                    if ('@'..='~').contains(&nc) {
                        break;
                    }
                }
            }
            continue;
        }
        if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn format_turn_error(err: &anyhow::Error) -> String {
    let msg = format!("{err:#}");
    let lower = msg.to_ascii_lowercase();
    if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("api key")
        || lower.contains("connection refused")
        || lower.contains("token")
    {
        format!("{msg}\nTip: run `/model` or `/login` to sign in or switch provider.")
    } else {
        msg
    }
}

fn native_provider_badge(cfg: &ProviderConfig) -> String {
    if is_remora_url(&cfg.base_url) {
        "remora".to_string()
    } else {
        cfg.kind.as_str().to_string()
    }
}

fn send_sync(agent: &Agent, provider_cfg: &ProviderConfig, tx: &mpsc::UnboundedSender<UiUpdate>) {
    let usage = agent.session_usage().clone();
    let context_window = lookup_model(&provider_cfg.model)
        .map(|m| m.context_window)
        .unwrap_or(128_000);
    let estimated_cost_usd = estimate_usage_cost_usd(&provider_cfg.model, &usage);
    let _ = tx.send(UiUpdate::SyncState {
        provider: native_provider_badge(provider_cfg),
        model: provider_cfg.model.clone(),
        session_id: agent.session_id().to_string(),
        mode: agent.mode(),
        auto_approve: agent.auto_approve(),
        est_ctx_tokens: estimate_messages_tokens(agent.history()),
        context_window,
        checkpoint_count: agent.checkpoint_count(),
        total_usage: usage,
        estimated_cost_usd,
    });
}

async fn send_external_sync(
    client: &ExternalAgentClient,
    auto_approve: bool,
    tx: &mpsc::UnboundedSender<UiUpdate>,
) {
    let _ = tx.send(UiUpdate::SyncState {
        provider: client.provider_badge().to_string(),
        model: client.current_model().await,
        session_id: client.session_id().await,
        mode: client.mode().await,
        auto_approve,
        est_ctx_tokens: client.estimated_ctx_tokens(),
        context_window: client.context_window(),
        checkpoint_count: 0,
        total_usage: client.total_usage().await,
        estimated_cost_usd: None,
    });
}
