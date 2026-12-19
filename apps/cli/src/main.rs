mod modes;
mod runtime;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rustcode_mcp::ExternalBackendKind;
use rustcode_storage::{AppPaths, load_runtime_config};

#[derive(Subcommand, Debug, Clone)]
pub enum Commands {
    /// Run rustcode as a standard Agent Client Protocol (ACP) stdio server for HAPI / Zed
    Acp,
}

#[derive(Parser, Debug, Clone)]
#[command(
    name = "rustcode",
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

    /// Resume a specific saved session by ID or prefix
    #[arg(long)]
    pub resume: Option<String>,

    /// Start in read-only PLAN mode instead of BUILD mode
    #[arg(long, global = true)]
    pub plan: bool,

    /// Automatically approve write and shell tool calls without prompting
    #[arg(long, global = true)]
    pub auto: bool,

    /// Optional rustcode-hub URL (e.g. http://127.0.0.1:7700) to enable remote device/screen tools
    #[arg(long, global = true)]
    pub hub: Option<String>,

    /// Optional rustcode-hub auth token (otherwise reads RUSTCODE_HUB_TOKEN)
    #[arg(long, global = true)]
    pub hub_token: Option<String>,

    /// Shell sandbox mode: off, bwrap (Linux bubblewrap), strict, or auto
    #[arg(long, global = true)]
    pub sandbox: Option<String>,

    /// Use the lightweight line REPL instead of the full-screen ratatui TUI
    #[arg(long)]
    pub repl: bool,

    /// Run a single prompt non-interactively and exit
    #[arg(short, long)]
    pub prompt: Option<String>,

    /// Run as a standard Agent Client Protocol (ACP) server over stdio
    #[arg(long)]
    pub acp: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.acp || matches!(cli.command, Some(Commands::Acp)) {
        return modes::acp_server::run(cli).await;
    }

    let workspace = match &cli.cwd {
        Some(p) => p.clone(),
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    let paths = AppPaths::resolve();
    let runtime_cfg = load_runtime_config(&paths, &workspace).unwrap_or_default();

    let resolved_backend = cli
        .backend
        .as_deref()
        .or(runtime_cfg.default_backend.as_deref())
        .unwrap_or("native")
        .trim()
        .to_ascii_lowercase();

    if let Some(kind) = ExternalBackendKind::parse(&resolved_backend) {
        return modes::external::run(kind, cli, runtime_cfg, workspace).await;
    }

    let use_tui = cli.prompt.is_none() && !cli.repl;
    let runtime = runtime::bootstrap::build_runtime(&cli, use_tui).await?;

    if let Some(prompt) = &cli.prompt {
        modes::repl::run_oneshot(runtime, prompt).await
    } else if use_tui {
        modes::tui::run(runtime).await
    } else {
        modes::repl::run_repl(runtime).await
    }
}
