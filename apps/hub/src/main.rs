use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use manta_hub::{
    DevicePool, HubChatBackend, HubChatManager, HubState, SharedFileStore, build_router,
};
use rustcode_core::{LlmProvider, ProviderConfig, ProviderKind};
use rustcode_mcp::ExternalBackendKind;
use rustcode_providers::create_provider;
use rustcode_storage::AppPaths;

#[derive(Parser, Debug)]
#[command(
    name = "manta-hub",
    version,
    about = "Central device pool, per-device AI chat coordinator, shared DFS, and Web Control Room"
)]
struct Cli {
    /// Listen address (use 0.0.0.0:7700 to accept Tailscale / LAN device nodes)
    #[arg(long, default_value = "127.0.0.1:7700")]
    bind: String,

    /// Chat AI backend: auto (API key -> native, else agy/codex if installed), native, agy, or codex
    #[arg(long, default_value = "auto")]
    backend: String,

    /// Optional LLM provider for built-in Web Control Room chat (openai, anthropic, gemini, ollama)
    #[arg(long)]
    provider: Option<String>,

    /// Optional model override for Hub chat agents
    #[arg(short, long)]
    model: Option<String>,

    /// Optional custom LLM base URL (otherwise reads OPENAI_BASE_URL / etc.)
    #[arg(long)]
    base_url: Option<String>,

    /// Optional API key override
    #[arg(long)]
    api_key: Option<String>,

    /// Shared file storage directory (defaults to ~/.local/share/rustcode/shared_files)
    #[arg(long)]
    shared_dir: Option<PathBuf>,

    /// Optional shared secret token (also read from MANTA_HUB_TOKEN) protecting all Hub API & WebSocket endpoints
    #[arg(long)]
    token: Option<String>,
}

fn build_optional_provider(cli: &Cli) -> Option<Arc<dyn LlmProvider>> {
    let kind = if let Some(p) = &cli.provider {
        ProviderKind::from_str(p).ok()?
    } else if std::env::var("ANTHROPIC_API_KEY").is_ok() {
        ProviderKind::Anthropic
    } else if std::env::var("GEMINI_API_KEY").is_ok() || std::env::var("GOOGLE_API_KEY").is_ok() {
        ProviderKind::Gemini
    } else if std::env::var("OPENAI_API_KEY").is_ok() {
        ProviderKind::OpenAi
    } else {
        return None;
    };

    let api_key = cli.api_key.clone().unwrap_or_else(|| match kind {
        ProviderKind::Anthropic => std::env::var("ANTHROPIC_API_KEY").unwrap_or_default(),
        ProviderKind::Gemini => std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .unwrap_or_default(),
        ProviderKind::OpenAi => std::env::var("OPENAI_API_KEY").unwrap_or_default(),
        ProviderKind::ChatGpt | ProviderKind::Ollama => String::new(),
    });

    let mut cfg = ProviderConfig::new(kind, api_key);
    if let Some(u) = &cli.base_url {
        cfg.base_url = u.clone();
    } else {
        let env_url = match kind {
            ProviderKind::OpenAi => std::env::var("OPENAI_BASE_URL").ok(),
            ProviderKind::ChatGpt => None,
            ProviderKind::Anthropic => std::env::var("ANTHROPIC_BASE_URL").ok(),
            ProviderKind::Gemini => std::env::var("GEMINI_BASE_URL").ok(),
            ProviderKind::Ollama => std::env::var("OLLAMA_BASE_URL").ok(),
        };
        if let Some(u) = env_url {
            cfg.base_url = u;
        }
    }
    if let Some(m) = &cli.model {
        cfg.model = m.clone();
    }
    Some(create_provider(cfg))
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let addr: SocketAddr = cli.bind.parse()?;
    let self_url = if addr.ip().is_unspecified() {
        if addr.is_ipv6() {
            format!("http://[::1]:{}", addr.port())
        } else {
            format!("http://127.0.0.1:{}", addr.port())
        }
    } else {
        format!("http://{addr}")
    };

    let shared_dir = cli
        .shared_dir
        .clone()
        .unwrap_or_else(|| AppPaths::resolve().data_dir.join("shared_files"));

    let auth_token = cli
        .token
        .clone()
        .or_else(|| std::env::var("MANTA_HUB_TOKEN").ok())
        .or_else(|| std::env::var("RUSTCODE_HUB_TOKEN").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    anyhow::ensure!(
        addr.ip().is_loopback() || auth_token.is_some(),
        "A non-loopback Hub listener requires --token or MANTA_HUB_TOKEN"
    );
    let pool = DevicePool::new();
    let files = SharedFileStore::new(shared_dir.clone());
    let (backend, backend_label) = resolve_chat_backend(&cli);
    let chat = Arc::new(HubChatManager::with_backend(
        backend,
        self_url.clone(),
        auth_token.clone(),
        pool.clone(),
    ));

    let app = build_router(HubState {
        pool,
        files,
        chat,
        auth_token: auth_token.clone(),
    });
    let listener = tokio::net::TcpListener::bind(addr).await?;

    println!("manta-hub listening on {self_url}");
    println!("  Control Room UI : {self_url}/");
    println!("  MCP Endpoint    : {self_url}/mcp");
    println!("  Chat Backend    : {backend_label}");
    println!("  UI Event Stream : ws://{addr}/ws/ui");
    println!("  Node WebSocket  : ws://{addr}/ws/node");
    println!("  Shared DFS dir  : {}", shared_dir.display());
    if auth_token.is_some() {
        println!("  Auth            : Bearer / ?token= ENABLED");
    } else {
        println!("  Auth            : open (pass --token or MANTA_HUB_TOKEN for Tailscale/LAN)");
    }

    axum::serve(listener, app).await?;
    Ok(())
}

fn resolve_chat_backend(cli: &Cli) -> (HubChatBackend, String) {
    let make_external = |kind: ExternalBackendKind, auto_detected: bool| {
        let base = kind.provider_badge();
        let detail = match (&cli.model, auto_detected) {
            (Some(m), true) => format!("{base} (auto-detected, model: {m}, via /mcp)"),
            (Some(m), false) => format!("{base} (model: {m}, via /mcp)"),
            (None, true) => format!("{base} (auto-detected, via /mcp)"),
            (None, false) => format!("{base} ({}, via /mcp)", kind.display_desc()),
        };
        (
            HubChatBackend::External {
                kind,
                model: cli.model.clone(),
            },
            detail,
        )
    };

    if let Some(kind) = ExternalBackendKind::parse(&cli.backend) {
        return make_external(kind, false);
    }

    match cli.backend.trim().to_ascii_lowercase().as_str() {
        "native" => match build_optional_provider(cli) {
            Some(p) => {
                let label = format!("native ({} / {})", p.kind().as_str(), p.model());
                (HubChatBackend::Native(p), label)
            }
            None => (
                HubChatBackend::None,
                "none (no API key or --provider configured)".to_string(),
            ),
        },
        _ => {
            if let Some(p) = build_optional_provider(cli) {
                let label = format!("native ({} / {})", p.kind().as_str(), p.model());
                (HubChatBackend::Native(p), label)
            } else if command_in_path("agy") {
                make_external(ExternalBackendKind::Agy, true)
            } else if command_in_path("codex") {
                make_external(ExternalBackendKind::Codex, true)
            } else {
                (
                    HubChatBackend::None,
                    "none (install `agy`/`codex` or set an LLM API key)".to_string(),
                )
            }
        }
    }
}

fn command_in_path(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    let exts: &[&str] = if cfg!(target_os = "windows") {
        &["", ".exe", ".cmd", ".bat", ".com"]
    } else {
        &[""]
    };
    std::env::split_paths(&paths).any(|dir| {
        exts.iter()
            .any(|ext| dir.join(format!("{name}{ext}")).is_file())
    })
}
