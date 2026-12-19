use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use rustcode_core::{CancellationToken, extract_image_attachments};
use rustcode_mcp::ExternalAgentClient;
use rustcode_tui::{
    PendingApproval, PendingQuestion, TuiApp, TuiMeta, UiAction, UiUpdate, run_tui,
    scan_workspace_files,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use super::commands::{SlashOutcome, execute_backend_slash_command};
use crate::Cli;
use crate::runtime::env::detect_git_branch;

pub async fn run(
    client: Arc<ExternalAgentClient>,
    cli: &Cli,
    workspace: PathBuf,
    workspace_str: String,
    approval_rx: mpsc::UnboundedReceiver<PendingApproval>,
    question_rx: mpsc::UnboundedReceiver<PendingQuestion>,
) -> Result<()> {
    let meta = TuiMeta {
        provider: client.provider_badge().to_string(),
        model: client.current_model().await,
        session_id: client.session_id().await,
        workspace: workspace_str,
        git_branch: detect_git_branch(&workspace),
        mode: client.mode().await,
        auto_approve: cli.auto,
        context_window: client.context_window(),
    };

    let files = scan_workspace_files(&workspace);
    let mut app = TuiApp::new(meta, files);
    app.push_notice(format!(
        "Backend: {}. Use `/models`, `/model <id>`, `/mode`, `/clear`, or Shift+Tab.",
        client.backend_desc()
    ));
    if let Some(hub_url) = &cli.hub {
        app.push_notice(format!("Attached rustcode-hub MCP server at {hub_url}/mcp"));
    }

    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<UiAction>();
    let (update_tx, update_rx) = mpsc::unbounded_channel::<UiUpdate>();

    let active_cancel: Arc<AsyncMutex<Option<CancellationToken>>> = Arc::new(AsyncMutex::new(None));
    let worker_client = Arc::clone(&client);
    let worker_cancel = Arc::clone(&active_cancel);
    let worker_updates = update_tx.clone();
    let worker_ws = workspace.clone();
    let auto_approve = cli.auto;

    let worker = tokio::spawn(async move {
        while let Some(action) = action_rx.recv().await {
            match action {
                UiAction::Quit => {
                    if let Some(c) = worker_cancel.lock().await.take() {
                        c.cancel();
                    }
                    break;
                }
                UiAction::CancelTurn => {
                    if let Some(c) = worker_cancel.lock().await.take() {
                        c.cancel();
                    }
                }
                UiAction::SteerTurn(msg) => match worker_client.steer(&msg).await {
                    Some(Ok(())) => {
                        let _ = worker_updates
                            .send(UiUpdate::Notice(format!("Steered active turn with: {msg}")));
                    }
                    Some(Err(e)) => {
                        let _ =
                            worker_updates.send(UiUpdate::Error(format!("Steer failed: {e:#}")));
                    }
                    None => {
                        let _ = worker_updates.send(UiUpdate::Notice(
                            "Mid-turn steering is supported on `--backend native` and `--backend codex`; press Esc to cancel on `agy`.".to_string(),
                        ));
                    }
                },
                UiAction::ToggleMode => {
                    let next = worker_client.mode().await.toggle();
                    match worker_client.set_mode(next).await {
                        Ok(()) => {
                            let _ = worker_updates.send(UiUpdate::Notice(format!(
                                "Switched mode to **{}**.",
                                next.as_str().to_uppercase()
                            )));
                            send_backend_sync(&worker_client, auto_approve, &worker_updates).await;
                        }
                        Err(e) => {
                            let _ = worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                        }
                    }
                }
                UiAction::OpenSessionPicker | UiAction::ResumeSession(_) => {
                    let _ = worker_updates.send(UiUpdate::Notice(format!(
                        "Session picker is managed locally on `--backend native`. Use `/clear` to start a fresh `{}` session.",
                        worker_client.backend_label()
                    )));
                }
                UiAction::SubmitPrompt(prompt) => {
                    let cancel = CancellationToken::new();
                    let cancel_clone = cancel.clone();
                    *worker_cancel.lock().await = Some(cancel);

                    let c = Arc::clone(&worker_client);
                    let ws = worker_ws.clone();
                    let upd = worker_updates.clone();
                    tokio::spawn(async move {
                        let images = extract_image_attachments(&ws, &prompt);
                        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
                        let upd_fwd = upd.clone();
                        let fwd = tokio::spawn(async move {
                            while let Some(ev) = ev_rx.recv().await {
                                let _ = upd_fwd.send(UiUpdate::AgentEvent(ev));
                            }
                        });

                        let res = c.prompt(&prompt, &images, ev_tx, cancel_clone).await;
                        let _ = fwd.await;

                        if let Err(err) = res {
                            let _ = upd.send(UiUpdate::Error(format!("{err:#}")));
                        }
                        send_backend_sync(&c, auto_approve, &upd).await;
                        let _ = upd.send(UiUpdate::TurnEnded);
                    });
                }
                UiAction::SlashCommand(cmd) => {
                    match execute_backend_slash_command(&cmd, &worker_client).await {
                        SlashOutcome::Exit => {
                            let _ = worker_updates.send(UiUpdate::Quit);
                        }
                        SlashOutcome::Notice(msg) => {
                            let _ = worker_updates.send(UiUpdate::Notice(msg));
                        }
                        SlashOutcome::ClearChat(msg) => {
                            let _ = worker_updates.send(UiUpdate::ClearChat);
                            let _ = worker_updates.send(UiUpdate::Notice(msg));
                        }
                        SlashOutcome::Error(err) => {
                            let _ = worker_updates.send(UiUpdate::Error(err));
                        }
                    }
                    send_backend_sync(&worker_client, auto_approve, &worker_updates).await;
                }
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

async fn send_backend_sync(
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
