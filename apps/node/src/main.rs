use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use manta_node::{
    AndroidAdbExecutor, DeviceCapabilities, DeviceKind, HostDesktopExecutor, NodeExecutor,
    VirtualScreenExecutor, WindowsDesktopExecutor, run_node_client,
};

#[derive(Parser, Debug)]
#[command(
    name = "manta-node",
    version,
    about = "Lightweight device node daemon connecting PC, Raspberry Pi, or Android to a rustcode Hub"
)]
struct Cli {
    /// Hub WebSocket URL (e.g. ws://100.64.0.1:7700/ws/node)
    #[arg(long, default_value = "ws://127.0.0.1:7700/ws/node")]
    hub: String,

    /// Human-friendly name for this device (e.g. home-pc, livingroom-pi, pixel-phone)
    #[arg(long)]
    name: String,

    /// Comma-separated capability tags (e.g. pc,gpu,browser or android,mobile)
    #[arg(long, default_value = "general")]
    tags: String,

    /// Run as an Android ADB bridge (optionally pass device serial)
    #[arg(long)]
    android: Option<Option<String>>,

    /// Run with a virtual SVG desktop screen (great for headless testing and demos)
    #[arg(long)]
    virtual_screen: bool,

    /// Working directory for shell commands
    #[arg(long)]
    cwd: Option<PathBuf>,

    /// Optional Hub auth token (otherwise reads MANTA_HUB_TOKEN, or legacy RUSTCODE_HUB_TOKEN)
    #[arg(long)]
    token: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let workdir = cli
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let tags: Vec<String> = cli
        .tags
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let (kind, os_name, executor, (screen_width, screen_height)): (
        DeviceKind,
        String,
        Arc<dyn NodeExecutor>,
        (u32, u32),
    ) = if let Some(serial_opt) = cli.android {
        let adb = AndroidAdbExecutor::new(serial_opt);
        let dims = adb.detect_resolution().await;
        (
            DeviceKind::Android,
            "android".to_string(),
            Arc::new(adb),
            dims,
        )
    } else if cli.virtual_screen {
        (
            DeviceKind::Virtual,
            std::env::consts::OS.to_string(),
            Arc::new(VirtualScreenExecutor::new(cli.name.clone(), workdir)),
            (960, 540),
        )
    } else if cfg!(target_os = "windows") {
        let dims = WindowsDesktopExecutor::detect_resolution().await;
        (
            DeviceKind::Desktop,
            std::env::consts::OS.to_string(),
            Arc::new(WindowsDesktopExecutor::new(workdir)),
            dims,
        )
    } else {
        let kind = if is_raspberry_pi() {
            DeviceKind::RaspberryPi
        } else {
            DeviceKind::Desktop
        };
        let dims = HostDesktopExecutor::detect_resolution().await;
        (
            kind,
            std::env::consts::OS.to_string(),
            Arc::new(HostDesktopExecutor::new(workdir)),
            dims,
        )
    };

    let node_id = format!(
        "{}-{}",
        cli.name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    );

    let caps = DeviceCapabilities {
        node_id,
        name: cli.name.clone(),
        kind,
        os: os_name,
        arch: std::env::consts::ARCH.to_string(),
        tags,
        screen_width,
        screen_height,
        has_screen: true,
        has_shell: true,
    };

    let token = cli
        .token
        .or_else(|| std::env::var("MANTA_HUB_TOKEN").ok())
        .or_else(|| std::env::var("RUSTCODE_HUB_TOKEN").ok())
        .filter(|s| !s.trim().is_empty());
    let ws_url = manta_node::append_ws_token(&cli.hub, token.as_deref());

    println!(
        "[manta-node] '{}' ({:?}, {}x{}) connecting to {} ...",
        caps.name, caps.kind, caps.screen_width, caps.screen_height, cli.hub
    );
    run_node_client(ws_url, caps, executor).await
}

fn is_raspberry_pi() -> bool {
    if cfg!(target_os = "linux")
        && let Ok(model) = std::fs::read_to_string("/proc/device-tree/model")
    {
        return model.to_ascii_lowercase().contains("raspberry pi");
    }
    false
}
