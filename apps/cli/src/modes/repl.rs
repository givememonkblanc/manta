use std::sync::{Arc, Mutex};

use anyhow::Result;
use colored::Colorize;
use rustcode_core::{Agent, AgentMode, CancellationToken};
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;
use tokio::sync::mpsc;

use crate::runtime::bootstrap::AppRuntime;
use crate::runtime::commands::{CommandContext, CommandOutcome, execute_slash_command};
use crate::runtime::terminal as repl;

pub async fn run_oneshot(mut runtime: AppRuntime, prompt: &str) -> Result<()> {
    for note in &runtime.startup_notices {
        eprintln!("{} {}", "notice:".yellow().bold(), note);
    }
    run_single_turn(&mut runtime.agent, prompt, Arc::clone(&runtime.io_lock)).await
}

pub async fn run_repl(mut runtime: AppRuntime) -> Result<()> {
    for note in &runtime.startup_notices {
        println!("{} {}", "ℹ".cyan(), note.dimmed());
    }
    repl::print_banner(
        runtime.provider_cfg.kind.as_str(),
        &runtime.provider_cfg.model,
        &runtime.workspace_str,
        runtime.agent.session_id(),
        runtime.agent.mode().as_str(),
        runtime.agent.auto_approve(),
    );

    let history_path = runtime.paths.history_file();
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut rl = DefaultEditor::new()?;
    let _ = rl.load_history(&history_path);

    loop {
        let mode_badge = if runtime.agent.mode() == AgentMode::Plan {
            "[plan] ".magenta().bold().to_string()
        } else {
            String::new()
        };
        let prompt_str = format!("{}{} ", mode_badge, "you>".bright_green().bold());

        match rl.readline(&prompt_str) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let _ = rl.add_history_entry(trimmed);

                if let Some(cmd) = trimmed.strip_prefix('/') {
                    let outcome = {
                        let mut ctx = CommandContext {
                            agent: &mut runtime.agent,
                            provider_cfg: &mut runtime.provider_cfg,
                            shared_provider: &runtime.shared_provider,
                            session_store: runtime.session_store.as_ref(),
                            workspace_str: &runtime.workspace_str,
                            active_rules: &runtime.active_rules,
                            custom_commands: &runtime.custom_commands,
                            skills: &runtime.skills,
                        };
                        execute_slash_command(cmd, &mut ctx).await
                    };

                    match outcome {
                        CommandOutcome::Exit => {
                            println!("{}", "Bye!".dimmed());
                            break;
                        }
                        CommandOutcome::Message(msg)
                        | CommandOutcome::ClearChat(msg)
                        | CommandOutcome::MessageWithRestoreInput { message: msg, .. } => {
                            println!("{msg}");
                        }
                        CommandOutcome::Error(err) => {
                            eprintln!("{} {err}", "error:".red().bold());
                        }
                        CommandOutcome::Compact => {
                            run_compact(&mut runtime.agent, Arc::clone(&runtime.io_lock)).await;
                        }
                        CommandOutcome::RunPrompt { label, prompt } => {
                            println!(
                                "{} Running custom command {}",
                                "⚙".cyan(),
                                label.bright_white()
                            );
                            if let Err(err) = run_single_turn(
                                &mut runtime.agent,
                                &prompt,
                                Arc::clone(&runtime.io_lock),
                            )
                            .await
                            {
                                eprintln!("\n{} {err:#}\n", "error:".red().bold());
                            }
                        }
                    }
                    continue;
                }

                if let Err(err) =
                    run_single_turn(&mut runtime.agent, trimmed, Arc::clone(&runtime.io_lock)).await
                {
                    eprintln!("\n{} {err:#}\n", "error:".red().bold());
                }
            }
            Err(ReadlineError::Interrupted) => {
                println!("{}", "^C (type /exit or Ctrl+D to quit)".dimmed());
            }
            Err(ReadlineError::Eof) => {
                println!("{}", "Bye!".dimmed());
                break;
            }
            Err(err) => {
                eprintln!("{} {err}", "readline error:".red().bold());
                break;
            }
        }
    }

    let _ = rl.save_history(&history_path);
    Ok(())
}

async fn run_single_turn(agent: &mut Agent, input: &str, io_lock: Arc<Mutex<()>>) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let render_lock = Arc::clone(&io_lock);

    let renderer = tokio::spawn(async move {
        let mut state = repl::RenderState::default();
        while let Some(ev) = rx.recv().await {
            repl::render_event(ev, &render_lock, &mut state);
        }
    });

    let cancel = CancellationToken::new();
    let cancel_signal = cancel.clone();
    let ctrl_c_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_signal.cancel();
        }
    });

    let turn_result = agent.run_turn_cancellable(input, tx, cancel).await;
    ctrl_c_task.abort();
    let _ = renderer.await;
    turn_result
}

async fn run_compact(agent: &mut Agent, io_lock: Arc<Mutex<()>>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let renderer = tokio::spawn(async move {
        let mut state = repl::RenderState::default();
        while let Some(ev) = rx.recv().await {
            repl::render_event(ev, &io_lock, &mut state);
        }
    });
    let res = agent.compact(tx).await;
    let _ = renderer.await;
    if let Err(e) = res {
        eprintln!("{} {e:#}", "error:".red().bold());
    }
}
