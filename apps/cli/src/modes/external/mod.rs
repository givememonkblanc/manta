pub(crate) mod commands;
mod repl;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rustcode_core::{
    AgentMode, ApprovalHandler, AutoApproveHandler, CancellationToken, McpServerSpec,
    RuntimeConfig, extract_image_attachments,
};
use rustcode_mcp::{ExternalAgentClient, ExternalBackendConfig, ExternalBackendKind};
use rustcode_storage::{AppPaths, load_ui_state};
use rustcode_tui::TuiApprovalHandler;
use tokio::sync::mpsc;

use crate::runtime::terminal as term_repl;
use crate::{Cli, ResumeTarget};

/// Runs `rustcode` (one-shot, TUI, or REPL) using an official external CLI backend
/// (`agy acp` or `codex app-server`) with zero extra LLM API keys.
pub async fn run(
    kind: ExternalBackendKind,
    cli: Cli,
    runtime_cfg: RuntimeConfig,
    workspace: PathBuf,
) -> Result<()> {
    let use_tui = cli.prompt.is_none() && !cli.repl;
    let workspace_str = workspace.display().to_string();
    let io_lock = Arc::new(Mutex::new(()));
    let (approval_tx, approval_rx) = mpsc::unbounded_channel();
    let (_question_tx, question_rx) = mpsc::unbounded_channel();

    let approval: Arc<dyn ApprovalHandler> = if cli.auto {
        Arc::new(AutoApproveHandler)
    } else if use_tui {
        Arc::new(TuiApprovalHandler::new(approval_tx))
    } else {
        Arc::new(term_repl::TerminalApprovalHandler::new(Arc::clone(
            &io_lock,
        )))
    };

    let saved_model = if cli.model.is_none() {
        let ui_state = load_ui_state(&AppPaths::resolve());
        let kind_name = match kind {
            ExternalBackendKind::Agy => "agy",
            ExternalBackendKind::Codex => "codex",
        };
        (ui_state.last_backend.as_deref() == Some(kind_name))
            .then_some(ui_state.last_model)
            .flatten()
    } else {
        None
    };

    let cfg = ExternalBackendConfig {
        kind,
        cwd: workspace.clone(),
        mcp_servers: build_mcp_specs(&cli, &runtime_cfg),
        approval: Arc::clone(&approval),
        auto_approve: cli.auto,
        // Only apply an explicit `--model` flag or saved model for this same external backend.
        model: cli.model.clone().or(saved_model),
        mode: cli.plan.then_some(AgentMode::Plan),
        instructions: None,
        ephemeral: cli.prompt.is_some(),
    };

    let client = Arc::new(ExternalAgentClient::connect(cfg).await?);

    let mut initial_history = Vec::new();
    let mut startup_notices = Vec::new();
    let mut open_session_picker = false;

    match cli.resume_target() {
        Some(ResumeTarget::Prefix(prefix)) => match client.resume_session(prefix).await {
            Ok((sid, history)) => {
                startup_notices.push(format!(
                    "Resumed `{}` session `{sid}` ({} messages).",
                    client.backend_label(),
                    history.len()
                ));
                initial_history = history;
            }
            Err(e) => {
                startup_notices.push(format!("Failed to resume `{prefix}`: {e:#}"));
            }
        },
        Some(ResumeTarget::Latest) => match client.list_sessions().await {
            Ok(list) => {
                if let Some(latest) = list.first() {
                    match client.resume_session(&latest.id).await {
                        Ok((sid, history)) => {
                            startup_notices.push(format!(
                                "Resumed `{}` session `{sid}` ({} messages): {}",
                                client.backend_label(),
                                history.len(),
                                latest.title
                            ));
                            initial_history = history;
                        }
                        Err(e) => startup_notices.push(format!("Failed to resume latest: {e:#}")),
                    }
                } else {
                    startup_notices.push(format!(
                        "No saved `{}` sessions for this workspace yet.",
                        client.backend_label()
                    ));
                }
            }
            Err(e) => startup_notices.push(format!("Failed to list sessions: {e:#}")),
        },
        Some(ResumeTarget::Pick) if cli.prompt.is_some() => {
            if let Ok(list) = client.list_sessions().await
                && let Some(latest) = list.first()
                && let Ok((sid, history)) = client.resume_session(&latest.id).await
            {
                startup_notices.push(format!(
                    "Resumed `{}` session `{sid}` ({} messages): {}",
                    client.backend_label(),
                    history.len(),
                    latest.title
                ));
                initial_history = history;
            }
        }
        Some(ResumeTarget::Pick) => {
            open_session_picker = true;
        }
        None => {}
    }

    if let Some(prompt) = &cli.prompt {
        for note in &startup_notices {
            eprintln!("notice: {note}");
        }
        run_oneshot(client, &workspace, prompt, io_lock).await
    } else if use_tui {
        crate::modes::tui::run_external(
            client,
            cli,
            runtime_cfg,
            approval,
            workspace,
            workspace_str,
            initial_history,
            startup_notices,
            open_session_picker,
            approval_rx,
            question_rx,
        )
        .await
    } else {
        repl::run(
            client,
            &cli,
            workspace,
            workspace_str,
            startup_notices,
            open_session_picker,
            io_lock,
        )
        .await
    }
}

fn build_mcp_specs(cli: &Cli, runtime_cfg: &RuntimeConfig) -> Vec<McpServerSpec> {
    let mut specs = runtime_cfg.mcp_servers.clone();
    if let Some(hub_url) = &cli.hub {
        let hub_token = cli
            .hub_token
            .clone()
            .or_else(|| std::env::var("MANTA_HUB_TOKEN").ok())
            .or_else(|| std::env::var("RUSTCODE_HUB_TOKEN").ok());
        specs.push(McpServerSpec::http_bearer(
            "manta_hub",
            format!("{}/mcp", hub_url.trim_end_matches('/')),
            hub_token.as_deref(),
        ));
    }
    specs
}

async fn run_oneshot(
    client: Arc<ExternalAgentClient>,
    workspace: &Path,
    prompt: &str,
    io_lock: Arc<Mutex<()>>,
) -> Result<()> {
    run_single_turn(&client, workspace, prompt, io_lock).await
}

pub(super) async fn run_single_turn(
    client: &ExternalAgentClient,
    workspace: &Path,
    input: &str,
    io_lock: Arc<Mutex<()>>,
) -> Result<()> {
    let images = extract_image_attachments(workspace, input);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let render_lock = Arc::clone(&io_lock);

    let renderer = tokio::spawn(async move {
        let mut state = term_repl::RenderState::default();
        while let Some(ev) = rx.recv().await {
            term_repl::render_event(ev, &render_lock, &mut state);
        }
    });

    let cancel = CancellationToken::new();
    let cancel_signal = cancel.clone();
    let ctrl_c_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_signal.cancel();
        }
    });

    let res = rustcode_storage::reef::observe_turn(
        client.provider_badge(),
        client.current_model().await,
        tx,
        |tx| client.prompt(input, &images, tx, cancel),
    )
    .await;
    ctrl_c_task.abort();
    let _ = renderer.await;
    res.map(|_| ())
}
