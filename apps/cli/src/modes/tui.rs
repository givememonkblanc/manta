use std::sync::Arc;

use anyhow::Result;
use rustcode_core::{Agent, CancellationToken, ProviderConfig, estimate_messages_tokens};
use rustcode_providers::catalog::{estimate_usage_cost_usd, lookup_model};
use rustcode_tui::{
    SessionPickerItem, TuiApp, TuiMeta, UiAction, UiUpdate, run_tui, scan_workspace_files,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::runtime::bootstrap::AppRuntime;
use crate::runtime::commands::{CommandContext, CommandOutcome, execute_slash_command};
use crate::runtime::env::{detect_git_branch, resume_session_by_prefix};

pub async fn run(runtime: AppRuntime) -> Result<()> {
    let AppRuntime {
        agent,
        mut provider_cfg,
        shared_provider,
        session_store,
        active_rules,
        custom_commands,
        skills,
        workspace,
        workspace_str,
        startup_notices,
        approval_rx,
        question_rx,
        ..
    } = runtime;

    let git_branch = detect_git_branch(&workspace);
    let context_window = lookup_model(&provider_cfg.model)
        .map(|m| m.context_window)
        .unwrap_or(128_000);

    let meta = TuiMeta {
        provider: provider_cfg.kind.as_str().to_string(),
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

    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<UiAction>();
    let (update_tx, update_rx) = mpsc::unbounded_channel::<UiUpdate>();

    let steering = agent.steering_handle();
    let agent_arc = Arc::new(AsyncMutex::new(agent));
    let active_cancel: Arc<AsyncMutex<Option<CancellationToken>>> = Arc::new(AsyncMutex::new(None));
    let worker_agent = Arc::clone(&agent_arc);
    let worker_cancel = Arc::clone(&active_cancel);
    let worker_updates = update_tx.clone();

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
                UiAction::SteerTurn(msg) => {
                    steering.push(msg);
                }
                UiAction::ToggleMode => {
                    let mut ag = worker_agent.lock().await;
                    let next = ag.mode().toggle();
                    ag.set_mode(next);
                    let _ = worker_updates.send(UiUpdate::Notice(format!(
                        "Switched mode to **{}**.",
                        next.as_str().to_uppercase()
                    )));
                    send_sync(&ag, &provider_cfg, &worker_updates);
                }
                UiAction::OpenSessionPicker => {
                    let current_id = worker_agent.lock().await.session_id().to_string();
                    match session_store.list_sessions(Some(&workspace_str)).await {
                        Ok(list) => {
                            let items = list
                                .into_iter()
                                .take(20)
                                .map(|s| SessionPickerItem {
                                    is_current: s.id == current_id,
                                    id: s.id,
                                    title: s.title,
                                    message_count: s.message_count,
                                })
                                .collect();
                            let _ = worker_updates.send(UiUpdate::OpenSessionPicker(items));
                        }
                        Err(e) => {
                            let _ = worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                        }
                    }
                }
                UiAction::ResumeSession(id) => {
                    let mut ag = worker_agent.lock().await;
                    match resume_session_by_prefix(
                        &mut ag,
                        session_store.as_ref(),
                        &workspace_str,
                        &id,
                    )
                    .await
                    {
                        Ok(Some(msg)) => {
                            let _ = worker_updates
                                .send(UiUpdate::ReplaceHistory(ag.history().to_vec()));
                            let _ = worker_updates.send(UiUpdate::Notice(msg));
                        }
                        Ok(None) => {
                            let _ = worker_updates
                                .send(UiUpdate::Notice(format!("Session `{id}` not found.")));
                        }
                        Err(e) => {
                            let _ = worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                        }
                    }
                    send_sync(&ag, &provider_cfg, &worker_updates);
                }
                UiAction::SubmitPrompt(prompt) => {
                    let tok = spawn_turn(
                        Arc::clone(&worker_agent),
                        prompt,
                        provider_cfg.clone(),
                        worker_updates.clone(),
                    );
                    *worker_cancel.lock().await = Some(tok);
                }
                UiAction::SlashCommand(cmd) => {
                    let cmd_lower = crate::runtime::commands::split_command_and_args(&cmd)
                        .0
                        .to_ascii_lowercase();
                    let (outcome, updated_history) = {
                        let mut ag = worker_agent.lock().await;
                        let mut ctx = CommandContext {
                            agent: &mut ag,
                            provider_cfg: &mut provider_cfg,
                            shared_provider: &shared_provider,
                            session_store: session_store.as_ref(),
                            workspace_str: &workspace_str,
                            active_rules: &active_rules,
                            custom_commands: &custom_commands,
                            skills: &skills,
                        };
                        let outcome = execute_slash_command(&cmd, &mut ctx).await;
                        let hist = matches!(cmd_lower.as_str(), "undo" | "redo" | "resume")
                            .then(|| ag.history().to_vec());
                        send_sync(&ag, &provider_cfg, &worker_updates);
                        (outcome, hist)
                    };

                    if let Some(hist) = updated_history
                        && !matches!(outcome, CommandOutcome::Error(_))
                    {
                        let _ = worker_updates.send(UiUpdate::ReplaceHistory(hist));
                    }

                    match outcome {
                        CommandOutcome::Exit => {
                            let _ = worker_updates.send(UiUpdate::Quit);
                        }
                        CommandOutcome::Message(msg) => {
                            let _ = worker_updates.send(UiUpdate::Notice(msg));
                        }
                        CommandOutcome::MessageWithRestoreInput {
                            message,
                            restore_input,
                        } => {
                            let _ = worker_updates.send(UiUpdate::Notice(message));
                            if !restore_input.is_empty() {
                                let _ = worker_updates.send(UiUpdate::RestoreInput(restore_input));
                            }
                        }
                        CommandOutcome::Error(err) => {
                            let _ = worker_updates.send(UiUpdate::Error(err));
                        }
                        CommandOutcome::ClearChat(msg) => {
                            let _ = worker_updates.send(UiUpdate::ClearChat);
                            let _ = worker_updates.send(UiUpdate::Notice(msg));
                        }
                        CommandOutcome::Compact => {
                            let _ = worker_updates.send(UiUpdate::TurnStarted);
                            let mut ag = worker_agent.lock().await;
                            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
                            let tx_fwd = worker_updates.clone();
                            let fwd = tokio::spawn(async move {
                                while let Some(ev) = ev_rx.recv().await {
                                    let _ = tx_fwd.send(UiUpdate::AgentEvent(ev));
                                }
                            });
                            let res = ag.compact(ev_tx).await;
                            let _ = fwd.await;
                            match res {
                                Ok(_) => {
                                    let _ = worker_updates
                                        .send(UiUpdate::ReplaceHistory(ag.history().to_vec()));
                                }
                                Err(e) => {
                                    let _ = worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                                }
                            }
                            send_sync(&ag, &provider_cfg, &worker_updates);
                            let _ = worker_updates.send(UiUpdate::TurnEnded);
                        }
                        CommandOutcome::RunPrompt { label, prompt } => {
                            let _ = worker_updates.send(UiUpdate::Notice(format!(
                                "Running custom command `{label}`..."
                            )));
                            let _ = worker_updates.send(UiUpdate::TurnStarted);
                            let tok = spawn_turn(
                                Arc::clone(&worker_agent),
                                prompt,
                                provider_cfg.clone(),
                                worker_updates.clone(),
                            );
                            *worker_cancel.lock().await = Some(tok);
                        }
                    }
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

fn spawn_turn(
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
        let res = ag.run_turn_cancellable(prompt, ev_tx, cancel_clone).await;
        let _ = fwd.await;

        if let Err(err) = res {
            let _ = upd.send(UiUpdate::Error(format!("{err:#}")));
        }
        send_sync(&ag, &provider_cfg, &upd);
        let _ = upd.send(UiUpdate::TurnEnded);
    });

    cancel
}

fn send_sync(agent: &Agent, provider_cfg: &ProviderConfig, tx: &mpsc::UnboundedSender<UiUpdate>) {
    let usage = agent.session_usage().clone();
    let context_window = lookup_model(&provider_cfg.model)
        .map(|m| m.context_window)
        .unwrap_or(128_000);
    let estimated_cost_usd = estimate_usage_cost_usd(&provider_cfg.model, &usage);
    let _ = tx.send(UiUpdate::SyncState {
        provider: provider_cfg.kind.as_str().to_string(),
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
