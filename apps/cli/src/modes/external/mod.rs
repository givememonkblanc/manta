mod commands;
mod repl;
mod tui;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rustcode_core::{
    AgentMode, ApprovalHandler, AutoApproveHandler, CancellationToken, McpServerSpec,
    RuntimeConfig, extract_image_attachments,
};
use rustcode_mcp::{ExternalAgentClient, ExternalBackendConfig, ExternalBackendKind};
use rustcode_tui::TuiApprovalHandler;
use tokio::sync::mpsc;

use crate::Cli;
use crate::runtime::terminal as term_repl;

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

    let cfg = ExternalBackendConfig {
        kind,
        cwd: workspace.clone(),
        mcp_servers: build_mcp_specs(&cli, &runtime_cfg),
        approval,
        auto_approve: cli.auto,
        // Only apply an explicit `--model` flag (avoid passing native config.toml model IDs).
        model: cli.model.clone(),
        mode: cli.plan.then_some(AgentMode::Plan),
        instructions: None,
        ephemeral: cli.prompt.is_some(),
    };

    let client = Arc::new(ExternalAgentClient::connect(cfg).await?);

    if let Some(prompt) = &cli.prompt {
        run_oneshot(client, &workspace, prompt, io_lock).await
    } else if use_tui {
        tui::run(
            client,
            &cli,
            workspace,
            workspace_str,
            approval_rx,
            question_rx,
        )
        .await
    } else {
        repl::run(client, &cli, workspace, workspace_str, io_lock).await
    }
}

fn build_mcp_specs(cli: &Cli, runtime_cfg: &RuntimeConfig) -> Vec<McpServerSpec> {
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

    let res = client.prompt(input, &images, tx, cancel).await;
    ctrl_c_task.abort();
    let _ = renderer.await;
    res.map(|_| ())
}
