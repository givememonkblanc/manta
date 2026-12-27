use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use colored::Colorize;
use rustcode_core::AgentMode;
use rustcode_mcp::ExternalAgentClient;
use rustcode_storage::{AppPaths, save_provider_api_key};
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use super::commands::{SlashOutcome, execute_backend_slash_command};
use super::run_single_turn;
use crate::Cli;
use crate::runtime::model_picker::auth_command_for;
use crate::runtime::terminal as term_repl;

pub async fn run(
    client: Arc<ExternalAgentClient>,
    cli: &Cli,
    workspace: PathBuf,
    workspace_str: String,
    startup_notices: Vec<String>,
    open_session_picker: bool,
    io_lock: Arc<Mutex<()>>,
) -> Result<()> {
    let history_path = AppPaths::resolve().history_file();
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut rl = DefaultEditor::new()?;
    let _ = rl.load_history(&history_path);

    if open_session_picker {
        pick_and_resume_external(&mut rl, &client).await;
    }

    for note in &startup_notices {
        println!("{} {}", "ℹ".cyan(), note.dimmed());
    }
    term_repl::print_banner(
        client.provider_badge(),
        &client.current_model().await,
        &workspace_str,
        &client.session_id().await,
        client.mode().await.as_str(),
        cli.auto,
    );

    loop {
        let mode_badge = if client.mode().await == AgentMode::Plan {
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
                    match execute_backend_slash_command(cmd, &client).await {
                        SlashOutcome::Exit => {
                            println!("{}", "Bye!".dimmed());
                            break;
                        }
                        SlashOutcome::Notice(msg) | SlashOutcome::ClearChat(msg) => {
                            println!("{msg}");
                        }
                        SlashOutcome::OpenModelPicker => {
                            let cur = client.current_model().await;
                            let list = client.available_models().await;
                            if list.is_empty() {
                                println!("Current model: `{cur}` (no model catalog reported)");
                            } else {
                                println!("Available `{}` models:", client.backend_label());
                                for (idx, m) in list.iter().enumerate() {
                                    let mark = if m.id == cur { "*" } else { " " };
                                    println!("  {:>2}.{} {} — {}", idx + 1, mark, m.id.cyan(), m.name);
                                }
                                if let Ok(line) = rl.readline("Select # or model ID (q=cancel): ") {
                                    let choice = line.trim();
                                    if !choice.is_empty() && !choice.eq_ignore_ascii_case("q") {
                                        let target = if let Ok(num) = choice.parse::<usize>()
                                            && (1..=list.len()).contains(&num)
                                        {
                                            list[num - 1].id.as_str()
                                        } else {
                                            choice
                                        };
                                        match client.set_model(target).await {
                                            Ok(()) => println!(
                                                "Switched `{}` model to `{target}`.",
                                                client.backend_label()
                                            ),
                                            Err(e) => eprintln!(
                                                "{} Failed to switch model: {e:#}",
                                                "error:".red().bold()
                                            ),
                                        }
                                    }
                                }
                            }
                        }
                        SlashOutcome::OpenLoginPicker => {
                            println!(
                                "Sign in with: `/login chatgpt` (ChatGPT OAuth — no CLI needed), `/login openai`, `/login anthropic`, `/login gemini`, `/login codex`, `/login agy`."
                            );
                        }
                        SlashOutcome::OpenRemoraConsole { open_browser } => {
                            let paths = AppPaths::resolve();
                            match crate::runtime::remora::open_or_copy_remora_console(
                                &paths,
                                open_browser,
                            )
                            .await
                            {
                                Ok(msg) => println!("{msg}"),
                                Err(err) => eprintln!("{} {err}", "error:".red().bold()),
                            }
                        }
                        SlashOutcome::StartAuth(backend) => {
                            if let Some((cmd, args)) = auth_command_for(&backend) {
                                if crate::runtime::model_picker::command_exists(cmd) {
                                    let _ = std::process::Command::new(rustcode_core::resolve_program(cmd)).args(&args).status();
                                } else {
                                    println!("{}", crate::runtime::model_picker::missing_cli_install_hint(&backend));
                                }
                            } else if backend.eq_ignore_ascii_case("chatgpt") {
                                println!("Run Manta in TUI mode (`manta`) and use `/login chatgpt` for native ChatGPT OAuth.");
                            }
                        }
                        SlashOutcome::PromptApiKey(provider) => {
                            if let Ok(line) = rl.readline(&format!("Enter API key for {provider}: "))
                                && !line.trim().is_empty()
                            {
                                match save_provider_api_key(&AppPaths::resolve(), &provider, line.trim())
                                {
                                    Ok(()) => println!("Saved API key for `{provider}` (0600)."),
                                    Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
                                }
                            }
                        }
                        SlashOutcome::OpenSessionPicker => {
                            pick_and_resume_external(&mut rl, &client).await;
                        }
                        SlashOutcome::ResumeSession(id) => match client.resume_session(&id).await {
                            Ok((sid, history)) => println!(
                                "{} Resumed `{}` session `{sid}` ({} messages).",
                                "ℹ".cyan(),
                                client.backend_label(),
                                history.len()
                            ),
                            Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
                        },
                        SlashOutcome::CopyLastResponse => {
                            println!(
                                "{}",
                                "`/copy` is available in full-screen TUI mode (or native REPL)."
                                    .dimmed()
                            );
                        }
                        SlashOutcome::ToggleMouseCapture | SlashOutcome::EnterChatSelect => {
                            println!("This interactive control is only available in full-screen TUI mode.");
                        }
                        SlashOutcome::RunDoctor => {
                            let paths = AppPaths::resolve();
                            let cfg = rustcode_storage::load_runtime_config(&paths, &workspace)
                                .unwrap_or_default();
                            println!(
                                "{}",
                                crate::runtime::doctor::run_doctor_report(&paths, &cfg, &workspace)
                                    .await
                            );
                        }
                        SlashOutcome::Error(err) => {
                            eprintln!("{} {err}", "error:".red().bold());
                        }
                    }
                    continue;
                }

                if let Err(err) =
                    run_single_turn(&client, &workspace, trimmed, Arc::clone(&io_lock)).await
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

async fn pick_and_resume_external(rl: &mut DefaultEditor, client: &ExternalAgentClient) {
    let list = match client.list_sessions().await {
        Ok(list) => list,
        Err(e) => {
            eprintln!("{} {e:#}", "error:".red().bold());
            return;
        }
    };
    if list.is_empty() {
        println!(
            "{}",
            format!(
                "No saved `{}` sessions for this workspace yet.",
                client.backend_label()
            )
            .dimmed()
        );
        return;
    }

    let cur = client.session_id().await;
    let candidates: Vec<_> = list.into_iter().take(20).collect();
    println!("{}", format!("Saved `{}` sessions:", client.backend_label()).bold());
    for (idx, s) in candidates.iter().enumerate() {
        let mark = if s.id == cur { "*" } else { " " };
        println!(
            "  {:>2}.{} {} ({} msgs) — {}",
            idx + 1,
            mark,
            s.id.cyan(),
            s.message_count,
            s.title
        );
    }

    let choice = match rl.readline("Select # or ID (Enter=1, q=cancel): ") {
        Ok(line) => line.trim().to_string(),
        Err(ReadlineError::Interrupted | ReadlineError::Eof) => return,
        Err(err) => {
            eprintln!("{} {err}", "readline error:".red().bold());
            return;
        }
    };
    if choice.eq_ignore_ascii_case("q") {
        return;
    }

    let target = if choice.is_empty() {
        candidates[0].id.as_str()
    } else if let Ok(num) = choice.parse::<usize>()
        && (1..=candidates.len()).contains(&num)
    {
        candidates[num - 1].id.as_str()
    } else {
        choice.as_str()
    };

    match client.resume_session(target).await {
        Ok((sid, history)) => println!(
            "{} Resumed `{}` session `{sid}` ({} messages).",
            "ℹ".cyan(),
            client.backend_label(),
            history.len()
        ),
        Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
    }
}
