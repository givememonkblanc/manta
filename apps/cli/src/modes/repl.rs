use std::sync::{Arc, Mutex};

use anyhow::Result;
use colored::Colorize;
use rustcode_core::{
    Agent, AgentMode, CancellationToken, ProviderConfig, SessionStore, SharedProvider,
};
use rustcode_providers::catalog::list_available_models;
use rustcode_storage::{record_model_selection, save_provider_api_key};
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;
use tokio::sync::mpsc;

use crate::runtime::bootstrap::AppRuntime;
use crate::runtime::commands::{
    CommandContext, CommandOutcome, execute_slash_command, switch_model,
};
use crate::runtime::env::resume_session_by_prefix;
use crate::runtime::model_picker::auth_command_for;
use crate::runtime::terminal as repl;

pub async fn run_oneshot(mut runtime: AppRuntime, prompt: &str) -> Result<()> {
    for note in &runtime.startup_notices {
        eprintln!("{} {}", "notice:".yellow().bold(), note);
    }
    run_single_turn(&mut runtime.agent, prompt, Arc::clone(&runtime.io_lock)).await
}

pub async fn run_repl(mut runtime: AppRuntime) -> Result<()> {
    let history_path = runtime.paths.history_file();
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut rl = DefaultEditor::new()?;
    let _ = rl.load_history(&history_path);

    if runtime.open_session_picker {
        pick_and_resume_session(
            &mut rl,
            &mut runtime.agent,
            runtime.session_store.as_ref(),
            &runtime.workspace_str,
        )
        .await;
    }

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
                            paths: &runtime.paths,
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
                        CommandOutcome::OpenSessionPicker => {
                            pick_and_resume_session(
                                &mut rl,
                                &mut runtime.agent,
                                runtime.session_store.as_ref(),
                                &runtime.workspace_str,
                            )
                            .await;
                        }
                        CommandOutcome::OpenModelPicker => {
                            pick_and_select_model(
                                &mut rl,
                                &mut runtime.agent,
                                &mut runtime.provider_cfg,
                                &runtime.shared_provider,
                                &runtime.paths,
                            )
                            .await;
                        }
                        CommandOutcome::OpenLoginPicker => {
                            println!(
                                "Sign in with: `/login chatgpt` (ChatGPT OAuth — no CLI needed), `/login openai`, `/login anthropic`, `/login gemini`, `/login codex`, `/login agy`."
                            );
                        }
                        CommandOutcome::OpenRemoraConsole { open_browser } => {
                            match crate::runtime::remora::open_or_copy_remora_console(
                                &runtime.paths,
                                open_browser,
                            )
                            .await
                            {
                                Ok(msg) => println!("{msg}"),
                                Err(err) => eprintln!("{} {err}", "error:".red().bold()),
                            }
                        }
                        CommandOutcome::StartAuth(backend) => {
                            if backend.eq_ignore_ascii_case("chatgpt") {
                                if let Ok(pkce) = rustcode_providers::chatgpt::PkceChallenge::generate() {
                                    let url = rustcode_providers::chatgpt::build_authorize_url(&pkce);
                                    println!("Open this URL to sign in with ChatGPT:\n{url}");
                                    if let Ok(line) = rl.readline("Paste callback URL or code: ") {
                                        match rustcode_providers::chatgpt::extract_code_from_callback(&line, Some(&pkce.state)) {
                                            Ok(code) => match rustcode_providers::chatgpt::exchange_authorization_code(&code, &pkce.verifier).await {
                                                Ok(tok) => match rustcode_storage::save_oauth_token(&runtime.paths, "chatgpt", tok) {
                                                    Ok(()) => println!("Signed in with ChatGPT OAuth (saved with 0600). Switch with `/provider chatgpt`."),
                                                    Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
                                                },
                                                Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
                                            },
                                            Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
                                        }
                                    }
                                }
                            } else if let Some((cmd, args)) = auth_command_for(&backend) {
                                if crate::runtime::model_picker::command_exists(cmd) {
                                    let _ = std::process::Command::new(rustcode_core::resolve_program(cmd)).args(&args).status();
                                } else {
                                    println!("{}", crate::runtime::model_picker::missing_cli_install_hint(&backend));
                                }
                            }
                        }
                        CommandOutcome::PromptApiKey(provider) => {
                            if let Ok(line) = rl.readline(&format!("Enter API key for {provider}: "))
                                && !line.trim().is_empty()
                            {
                                match save_provider_api_key(&runtime.paths, &provider, line.trim())
                                {
                                    Ok(()) => println!("Saved API key for `{provider}` (0600)."),
                                    Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
                                }
                            }
                        }
                        CommandOutcome::ToggleMouseCapture | CommandOutcome::EnterChatSelect => {
                            println!("This interactive control is only available in full-screen TUI mode.");
                        }
                        CommandOutcome::RunDoctor => {
                            println!(
                                "{}",
                                crate::runtime::doctor::run_doctor_report(
                                    &runtime.paths,
                                    &runtime.runtime_cfg,
                                    &runtime.workspace,
                                )
                                .await
                            );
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

async fn pick_and_resume_session(
    rl: &mut DefaultEditor,
    agent: &mut Agent,
    session_store: &dyn SessionStore,
    workspace_str: &str,
) {
    let list = match session_store.list_sessions(Some(workspace_str)).await {
        Ok(list) => list,
        Err(e) => {
            eprintln!("{} {e:#}", "error:".red().bold());
            return;
        }
    };
    if list.is_empty() {
        println!("{}", "No saved sessions for this workspace yet.".dimmed());
        return;
    }

    let candidates: Vec<_> = list.into_iter().take(20).collect();
    println!("{}", "Saved sessions:".bold());
    for (idx, s) in candidates.iter().enumerate() {
        let mark = if s.id == agent.session_id() { "*" } else { " " };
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

    match resume_session_by_prefix(agent, session_store, workspace_str, target).await {
        Ok(Some(msg)) => println!("{} {}", "ℹ".cyan(), msg),
        Ok(None) => println!("No session matching `{target}`."),
        Err(e) => eprintln!("{} {e:#}", "error:".red().bold()),
    }
}

async fn pick_and_select_model(
    rl: &mut DefaultEditor,
    agent: &mut Agent,
    provider_cfg: &mut ProviderConfig,
    shared_provider: &SharedProvider,
    paths: &rustcode_storage::AppPaths,
) {
    let models = list_available_models(provider_cfg).await;
    if models.is_empty() {
        println!(
            "Current model: `{}` ({})",
            provider_cfg.model,
            provider_cfg.kind.as_str()
        );
        return;
    }

    println!(
        "{} ({}):",
        "Available models".bold(),
        provider_cfg.kind.as_str()
    );
    for (idx, id) in models.iter().enumerate() {
        let mark = if *id == provider_cfg.model { "*" } else { " " };
        println!("  {:>2}.{} {}", idx + 1, mark, id.cyan());
    }

    let choice = match rl.readline("Select # or model ID (q=cancel): ") {
        Ok(line) => line.trim().to_string(),
        Err(ReadlineError::Interrupted | ReadlineError::Eof) => return,
        Err(err) => {
            eprintln!("{} {err}", "readline error:".red().bold());
            return;
        }
    };
    if choice.is_empty() || choice.eq_ignore_ascii_case("q") {
        return;
    }

    let target = if let Ok(num) = choice.parse::<usize>()
        && (1..=models.len()).contains(&num)
    {
        models[num - 1].as_str()
    } else {
        choice.as_str()
    };

    let msg = switch_model(agent, provider_cfg, shared_provider, target);
    let _ = record_model_selection(paths, "native", provider_cfg.kind.as_str(), &provider_cfg.model);
    println!("{} {}", "ℹ".cyan(), msg);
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

    let turn_result = rustcode_storage::reef::observe_turn_with_prompt(
        "native",
        agent.provider().model().to_owned(),
        Some(input),
        tx,
        |tx| agent.run_turn_cancellable(input, tx, cancel),
    )
    .await;
    ctrl_c_task.abort();
    let _ = renderer.await;
    turn_result
}

async fn run_compact(agent: &mut Agent, io_lock: Arc<Mutex<()>>) {
    if agent.history_len() < 2 {
        println!(
            "{}",
            "Nothing to compact yet (need at least one completed turn).".dimmed()
        );
        return;
    }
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
