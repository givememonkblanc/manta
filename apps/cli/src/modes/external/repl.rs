use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use colored::Colorize;
use rustcode_core::AgentMode;
use rustcode_mcp::ExternalAgentClient;
use rustcode_storage::AppPaths;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use super::commands::{SlashOutcome, execute_backend_slash_command};
use super::run_single_turn;
use crate::Cli;
use crate::runtime::terminal as term_repl;

pub async fn run(
    client: Arc<ExternalAgentClient>,
    cli: &Cli,
    workspace: PathBuf,
    workspace_str: String,
    io_lock: Arc<Mutex<()>>,
) -> Result<()> {
    term_repl::print_banner(
        client.provider_badge(),
        &client.current_model().await,
        &workspace_str,
        &client.session_id().await,
        client.mode().await.as_str(),
        cli.auto,
    );

    let history_path = AppPaths::resolve().history_file();
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut rl = DefaultEditor::new()?;
    let _ = rl.load_history(&history_path);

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
