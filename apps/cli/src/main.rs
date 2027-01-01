mod aws;
mod claims;
mod cloud;
mod delivery;
mod docs;
mod drift;
mod handover;
mod hook;
mod modes;
mod notes;
mod reads;
mod res;
mod rules;
mod runtime;
mod session;
mod share;
mod submit;
mod sync;
mod task;
mod tidy;
mod web;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rustcode_mcp::ExternalBackendKind;
use rustcode_storage::{AppPaths, load_runtime_config, load_ui_state};

#[derive(Subcommand, Debug, Clone)]
pub enum Commands {
    /// Print the desktop integration contract as JSON without loading credentials or a model
    IdeInfo,
    /// Print the delivery plan and Git working-file fingerprint without executing project commands
    Delivery,
    /// Preview and operate a supervised HTTP release locally or over SSH
    Cloud(Box<cloud::Args>),
    /// Provision and operate an AWS HTTPS service with optional PostgreSQL
    Aws(Box<aws::Args>),
    /// Share loopback HTTP apps or publish reviewed static assets to Workers
    Share(Box<share::Args>),
    /// Run manta as a standard Agent Client Protocol (ACP) stdio server for HAPI / Zed
    Acp,
    /// Pick a saved session to resume (or pass a session ID/prefix directly)
    Resume {
        /// Optional saved session ID or prefix (opens the session picker when omitted)
        session: Option<String>,
    },
    /// Show configured providers, auth status, local backends, and workspace diagnostics
    Doctor,
    /// Project rules that agents check themselves: init, show, check, propose, approve
    Rules {
        #[command(subcommand)]
        command: rules::RulesCommand,
    },
    /// Tell other sessions what this one is working on, and see theirs: start, list, check, done
    Claim {
        #[command(subcommand)]
        command: claims::ClaimCommand,
    },
    /// Record how the intent moved (what was wanted, decided, given up), or read the recent trail
    Note {
        #[command(subcommand)]
        command: notes::NoteCommand,
    },
    /// Where the project's work has drifted apart: unmerged branches, work outside Git, name-only variants, stray worktrees
    Drift(drift::DriftArgs),
    /// Commands the agent harness calls by itself (Claude Code hooks): session-start, stop, install
    Hook {
        #[command(subcommand)]
        command: hook::HookCommand,
    },
    /// Cross-agent execution, handoff and independent review
    #[command(subcommand)]
    Control(session::control::Action),
    /// What the person does: give an order; pado assigns a session to it. new, list, dispatch
    Order {
        #[command(subcommand)]
        command: session::OrderCommand,
    },
    /// The one door sessions come through: start (project, task, engine and mode required), list, show, send, stop
    Session {
        #[command(subcommand)]
        command: session::SessionCommand,
    },
    /// Work that outlives sessions: start (own folder and branch), list, show, drop, gc, log
    Task {
        #[command(subcommand)]
        command: task::TaskCommand,
    },
    /// Hand finished work back to the main line: refuses a stale base, runs the checks, fast-forwards
    Submit(submit::SubmitArgs),
    /// Devices, ports and containers on this computer, and who holds what: list, hold, release
    Res {
        #[command(subcommand)]
        command: res::ResCommand,
    },
    /// Where things are reached (SSH hosts, tailnet, added addresses): list, add, remove
    Access {
        #[command(subcommand)]
        command: res::AccessCommand,
    },
    /// Decisions agents ask the person for: request, list, show, decide
    Approval {
        #[command(subcommand)]
        command: res::ApprovalCommand,
    },
    /// How this project is run: trunk, gated or release
    Method {
        #[command(subcommand)]
        command: res::MethodCommand,
    },
    /// Merge another computer's records into ours without conflicts (a folder, or `user@host`)
    Sync(sync::SyncArgs),
    /// The projects on this computer in a browser: tasks, what was accepted, drift, records, rules
    Web(web::WebArgs),
    /// One answer of the web page's data on standard output, for programs (`/api/home`, `/api/orders`, …)
    Api(web::ApiArgs),
    /// The work is finished: commit, put it on the main line, close the task, record what was decided — one command
    Finish(handover::HandArgs),
    /// Stopping before it is finished: commit, put the piece on the main line, and leave the next session what it needs
    Handover(handover::HandArgs),
    /// What has been handed over in this project, as a starting session reads it
    HandoverList,
    /// Put superseded versions (`_v01` … `_v17`) into the archive folder beside the current one; shows the plan unless `--apply`
    Tidy(tidy::TidyArgs),
    /// The private store for agent documents (rules, records): path, status, remote, sync, migrate
    Docs {
        #[command(subcommand)]
        command: docs::DocsCommand,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeTarget<'a> {
    Pick,
    Latest,
    Prefix(&'a str),
}

#[derive(Parser, Debug, Clone)]
#[command(
    name = "manta",
    version,
    about = "Scratch-built Rust coding agent with full-screen TUI, multi-provider streaming, ACP server, and safe tool execution"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Execution backend: native (direct LLM API), agy (`agy acp`), or codex (`codex app-server`)
    #[arg(long, global = true)]
    pub backend: Option<String>,

    /// LLM provider: openai, anthropic, gemini, ollama (auto-detected from env if omitted)
    #[arg(long, global = true)]
    pub provider: Option<String>,

    /// Model name override (defaults to config.toml or provider's recommended model)
    #[arg(short, long, global = true)]
    pub model: Option<String>,

    /// API key override (otherwise read from provider environment variable)
    #[arg(long, global = true)]
    pub api_key: Option<String>,

    /// Custom base URL (e.g. for OpenRouter, vLLM, LiteLLM, or remote Ollama)
    #[arg(long, global = true)]
    pub base_url: Option<String>,

    /// Workspace directory (defaults to current working directory)
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,

    /// Resume the most recent saved session for this workspace
    #[arg(short = 'c', long = "continue")]
    pub continue_last: bool,

    /// Pick a saved session to resume, or pass a specific session ID or prefix
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "SESSION")]
    pub resume: Option<String>,

    /// Start in read-only PLAN mode instead of BUILD mode
    #[arg(long, global = true)]
    pub plan: bool,

    /// Automatically approve write and shell tool calls without prompting
    #[arg(long, global = true)]
    pub auto: bool,

    /// Optional manta-hub URL (e.g. http://127.0.0.1:7700) to enable remote device/screen tools
    #[arg(long, global = true)]
    pub hub: Option<String>,

    /// Optional manta-hub auth token (otherwise reads MANTA_HUB_TOKEN, or legacy RUSTCODE_HUB_TOKEN)
    #[arg(long, global = true)]
    pub hub_token: Option<String>,

    /// Shell sandbox mode: off, bwrap (Linux bubblewrap), strict, docker (cross-platform container), or auto
    #[arg(long, global = true)]
    pub sandbox: Option<String>,

    /// Use the lightweight line REPL instead of the full-screen ratatui TUI
    #[arg(long, global = true)]
    pub repl: bool,

    /// Run a single prompt non-interactively and exit
    #[arg(short, long, global = true)]
    pub prompt: Option<String>,

    /// Acceptance command for a native one-shot prompt. Allow up to two repair attempts.
    #[arg(
        long,
        global = true,
        requires = "prompt",
        conflicts_with = "plan",
        value_name = "COMMAND"
    )]
    pub verify: Option<String>,

    /// Run as a standard Agent Client Protocol (ACP) server over stdio
    #[arg(long)]
    pub acp: bool,
}

impl Cli {
    pub fn resume_target(&self) -> Option<ResumeTarget<'_>> {
        match &self.command {
            Some(Commands::Resume {
                session: Some(prefix),
            }) if !prefix.trim().is_empty() => {
                return Some(ResumeTarget::Prefix(prefix.trim()));
            }
            Some(Commands::Resume { .. }) => return Some(ResumeTarget::Pick),
            _ => {}
        }
        if let Some(prefix) = &self.resume {
            let trimmed = prefix.trim();
            return if trimmed.is_empty() {
                Some(ResumeTarget::Pick)
            } else {
                Some(ResumeTarget::Prefix(trimmed))
            };
        }
        self.continue_last.then_some(ResumeTarget::Latest)
    }
}

/// Process exit code for a failed run. `--verify` failures use the documented 10/11/12
/// contract (see `rustcode_core::VerifyFailureKind`); everything else stays `1`.
fn exit_code_for(err: &anyhow::Error) -> u8 {
    err.downcast_ref::<rustcode_core::VerifyFailure>()
        .map_or(1, |failure| failure.kind.exit_code())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err:#}");
            std::process::ExitCode::from(exit_code_for(&err))
        }
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    if matches!(cli.command, Some(Commands::IdeInfo)) {
        println!(
            "{}",
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": 1,
                "capabilities": ["acp", "docs", "rules", "task", "codex", "history", "delivery", "cloud", "aws", "share", "pado-control-v1", "pado-harnesses-v1", "pado-proof-v1"]
            })
        );
        return Ok(());
    }
    if cli.acp || matches!(cli.command, Some(Commands::Acp)) {
        anyhow::ensure!(
            cli.verify.is_none(),
            "--verify requires a native one-shot prompt"
        );
        return modes::acp_server::run(cli).await;
    }

    let workspace = match &cli.cwd {
        Some(p) => p.clone(),
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };

    if let Some(Commands::Share(args)) = &cli.command {
        return share::run(args, &workspace);
    }
    if let Some(Commands::Aws(args)) = &cli.command {
        return aws::run(args, &workspace);
    }
    if let Some(Commands::Cloud(args)) = &cli.command {
        return cloud::run(args, &workspace);
    }
    if matches!(cli.command, Some(Commands::Delivery)) {
        return delivery::run(&workspace);
    }

    // `manta rules ...` is a plain tool like `git`: no model, no config, no session.
    if let Some(Commands::Claim { command }) = &cli.command {
        if !claims::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Drift(args)) = &cli.command {
        if !drift::run(args, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Hook { command }) = &cli.command {
        if !hook::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Control(action)) = &cli.command {
        anyhow::ensure!(session::control::run(action,&workspace)?, "Pado control failed");
        return Ok(());
    }
    if let Some(Commands::Order { command }) = &cli.command {
        if !session::run_order(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Session { command }) = &cli.command {
        if !session::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Task { command }) = &cli.command {
        if !task::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Submit(args)) = &cli.command {
        if !submit::run(args, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Res { command }) = &cli.command {
        if !res::run_res(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Access { command }) = &cli.command {
        if !res::run_access(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Approval { command }) = &cli.command {
        if !res::run_approval(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Method { command }) = &cli.command {
        if !res::run_method(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Sync(args)) = &cli.command {
        if !sync::run(args, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    let handed = match &cli.command {
        Some(Commands::Finish(args)) => Some(handover::run(args, &workspace, true)?),
        Some(Commands::Handover(args)) => Some(handover::run(args, &workspace, false)?),
        Some(Commands::HandoverList) => Some(handover::list(&workspace)?),
        _ => None,
    };
    if let Some(ok) = handed {
        if !ok {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Api(args)) = &cli.command {
        if !web::api(args)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Web(args)) = &cli.command {
        if !web::run(args, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Tidy(args)) = &cli.command {
        if !tidy::run(args, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Note { command }) = &cli.command {
        if !notes::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Docs { command }) = &cli.command {
        if !docs::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(Commands::Rules { command }) = &cli.command {
        if !rules::run(command, &workspace)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    let paths = AppPaths::resolve();
    let runtime_cfg = load_runtime_config(&paths, &workspace)?;

    if matches!(cli.command, Some(Commands::Doctor)) {
        println!(
            "{}",
            runtime::doctor::run_doctor_report(&paths, &runtime_cfg, &workspace).await
        );
        return Ok(());
    }

    let ui_state = load_ui_state(&paths);
    let saved_creds = rustcode_storage::load_saved_credentials(&paths);
    let can_auto_pick_backend = cli.backend.is_none()
        && cli.provider.is_none()
        && cli.model.is_none()
        && cli.api_key.is_none()
        && cli.base_url.is_none()
        && cli.verify.is_none()
        && runtime_cfg.default_backend.is_none()
        && runtime_cfg.default_provider.is_none();

    let has_any_native_key = [
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ]
    .iter()
    .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()))
        || !saved_creds.api_keys.is_empty()
        || !saved_creds.oauth_tokens.is_empty();

    let auto_codex = can_auto_pick_backend
        && ui_state.last_backend.is_none()
        && cli.prompt.is_none()
        && !has_any_native_key
        && runtime::model_picker::command_exists("codex")
        && runtime::model_picker::codex_is_logged_in();

    let resolved_backend = cli
        .backend
        .as_deref()
        .or(runtime_cfg.default_backend.as_deref())
        .or_else(|| {
            can_auto_pick_backend
                .then_some(ui_state.last_backend.as_deref())
                .flatten()
        })
        .or_else(|| auto_codex.then_some("codex"))
        .unwrap_or("native")
        .trim()
        .to_ascii_lowercase();

    if let Some(command) = &cli.verify {
        anyhow::ensure!(
            resolved_backend == "native",
            "--verify requires the native backend"
        );
        anyhow::ensure!(
            !command.trim().is_empty(),
            "--verify requires a nonempty acceptance command"
        );
    }

    if let Some(kind) = ExternalBackendKind::parse(&resolved_backend) {
        return modes::external::run(kind, cli, runtime_cfg, workspace).await;
    }

    let use_tui = cli.prompt.is_none() && !cli.repl;
    let runtime = runtime::bootstrap::build_runtime(&cli, use_tui).await?;

    if let Some(prompt) = &cli.prompt {
        modes::repl::run_oneshot(runtime, prompt).await
    } else if use_tui {
        modes::tui::run(runtime, cli).await
    } else {
        modes::repl::run_repl(runtime).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_subcommand_and_flags_parse_expected_targets() {
        let cli = Cli::try_parse_from(["manta", "resume"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Pick));

        let cli = Cli::try_parse_from(["manta", "resume", "7744"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Prefix("7744")));

        let cli = Cli::try_parse_from(["manta", "resume", "--auto", "--repl"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Pick));
        assert!(cli.auto);
        assert!(cli.repl);

        let cli = Cli::try_parse_from(["manta", "resume", "-p", "continue"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Pick));
        assert_eq!(cli.prompt.as_deref(), Some("continue"));

        let cli = Cli::try_parse_from(["manta", "--resume"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Pick));

        let cli = Cli::try_parse_from(["manta", "--resume", "--auto"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Pick));
        assert!(cli.auto);

        let cli = Cli::try_parse_from(["manta", "--resume", "7744"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Prefix("7744")));

        let cli = Cli::try_parse_from(["manta", "-c"]).unwrap();
        assert_eq!(cli.resume_target(), Some(ResumeTarget::Latest));

        let cli = Cli::try_parse_from(["manta"]).unwrap();
        assert_eq!(cli.resume_target(), None);

        let cli = Cli::try_parse_from(["manta", "acp"]).unwrap();
        assert!(matches!(cli.command, Some(Commands::Acp)));
        assert_eq!(cli.resume_target(), None);
    }
}
