mod android;
mod desktop;
mod virtual_screen;
mod windows;

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use rustcode_protocol::{NodeCommand, NodeCommandResult};
use tokio::process::Command;

pub use android::AndroidAdbExecutor;
pub use desktop::HostDesktopExecutor;
pub use virtual_screen::VirtualScreenExecutor;
pub use windows::WindowsDesktopExecutor;

/// Device-specific executor implementing screen capture, input injection, and shell commands.
#[async_trait]
pub trait NodeExecutor: Send + Sync {
    async fn execute(&self, command: NodeCommand) -> NodeCommandResult;
}

pub(super) async fn run_shell(
    workdir: &Path,
    cmd_str: &str,
    timeout_secs: u64,
) -> NodeCommandResult {
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd_str]);
        c
    } else {
        let mut c = Command::new("bash");
        c.args(["-c", cmd_str]);
        c
    };
    cmd.current_dir(workdir).kill_on_drop(true);

    let secs = timeout_secs.clamp(1, 180);
    match tokio::time::timeout(Duration::from_secs(secs), cmd.output()).await {
        Ok(Ok(o)) => NodeCommandResult {
            ok: o.status.success(),
            output: format!(
                "exit_code: {}\n{}{}",
                o.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
            image_base64: None,
            image_mime: None,
        },
        Ok(Err(e)) => err_result(format!("Shell spawn error: {e}")),
        Err(_) => err_result(format!("Command timed out after {secs}s")),
    }
}

pub(super) fn err_result(msg: String) -> NodeCommandResult {
    NodeCommandResult {
        ok: false,
        output: msg,
        image_base64: None,
        image_mime: None,
    }
}

pub(super) fn render_svg_screen(title: &str, events: &[String]) -> String {
    let mut rows = String::new();
    for (idx, line) in events.iter().enumerate() {
        let y = 110 + idx * 34;
        rows.push_str(&format!(
            r##"<text x="48" y="{y}" fill="#cbd5e1" font-family="monospace" font-size="18">{}</text>"##,
            escape_xml(line)
        ));
    }
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="960" height="540" viewBox="0 0 960 540">
<rect width="960" height="540" fill="#0f172a"/>
<rect x="20" y="20" width="920" height="500" rx="14" fill="#1e293b" stroke="#334155" stroke-width="2"/>
<rect x="20" y="20" width="920" height="48" rx="14" fill="#0ea5e9" fill-opacity="0.18"/>
<circle cx="46" cy="44" r="7" fill="#ef4444"/><circle cx="68" cy="44" r="7" fill="#f59e0b"/><circle cx="90" cy="44" r="7" fill="#22c55e"/>
<text x="118" y="50" fill="#38bdf8" font-family="sans-serif" font-weight="bold" font-size="20">{}</text>
{rows}
</svg>"##,
        escape_xml(title)
    )
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
