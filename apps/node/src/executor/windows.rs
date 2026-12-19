use std::path::PathBuf;

use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::Engine as _;
use rustcode_protocol::{NodeCommand, NodeCommandResult};
use tokio::process::Command;

use super::{NodeExecutor, err_result, render_svg_screen, run_shell};

/// Native Windows desktop executor powered strictly by built-in `powershell.exe`,
/// .NET (`System.Drawing`, `System.Windows.Forms`), and Win32 `user32.dll` P/Invoke.
/// Requires zero external Cargo crates or third-party binaries.
pub struct WindowsDesktopExecutor {
    pub workdir: PathBuf,
}

impl WindowsDesktopExecutor {
    pub fn new(workdir: PathBuf) -> Self {
        Self { workdir }
    }

    /// Detects primary monitor resolution using built-in .NET `System.Windows.Forms.Screen`.
    pub async fn detect_resolution() -> (u32, u32) {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
            $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds; \
            Write-Output \"$($b.Width)x$($b.Height)\"";
        if let Ok(out) = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .await
            && out.status.success()
            && let Some(dim) = parse_windows_resolution(&String::from_utf8_lossy(&out.stdout))
        {
            return dim;
        }
        (1920, 1080)
    }

    async fn capture_screen(&self) -> Result<(String, String)> {
        let tmp =
            std::env::temp_dir().join(format!("manta_cap_{}.png", uuid::Uuid::new_v4().simple()));
        let script = "\
            Add-Type -AssemblyName System.Windows.Forms; \
            Add-Type -AssemblyName System.Drawing; \
            $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds; \
            $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height; \
            $g = [System.Drawing.Graphics]::FromImage($bmp); \
            $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size); \
            $bmp.Save($env:MANTA_CAP_PATH, [System.Drawing.Imaging.ImageFormat]::Png); \
            $g.Dispose(); $bmp.Dispose()";

        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("MANTA_CAP_PATH", &tmp)
            .status()
            .await
            .context("Failed to launch powershell.exe for screenshot")?;

        let bytes = if status.success() {
            tokio::fs::read(&tmp).await.ok()
        } else {
            None
        };
        let _ = tokio::fs::remove_file(&tmp).await;

        if let Some(raw) = bytes
            && !raw.is_empty()
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
            return Ok((b64, "image/png".to_string()));
        }

        let svg = render_svg_screen("Windows Desktop (Headless / No Interactive Session)", &[]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(svg.as_bytes());
        Ok((b64, "image/svg+xml".to_string()))
    }
}

#[async_trait]
impl NodeExecutor for WindowsDesktopExecutor {
    async fn execute(&self, command: NodeCommand) -> NodeCommandResult {
        match command {
            NodeCommand::Screenshot => match self.capture_screen().await {
                Ok((b64, mime)) => NodeCommandResult {
                    ok: true,
                    output: format!("Captured Windows screenshot ({mime})"),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                },
                Err(e) => err_result(format!("Windows screenshot failed: {e:#}")),
            },
            NodeCommand::Click { x, y, button } => {
                let script = build_click_script(x, y, &button);
                run_powershell(&script, &[], &format!("Clicked ({x}, {y}) [{button}]")).await
            }
            NodeCommand::TypeText { text } => {
                // Pass UTF-8 text as Base64 via env var -> Clipboard -> Ctrl+V so Unicode/Korean
                // and special characters never break PowerShell quoting or SendKeys syntax.
                let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
                let script = "\
                    Add-Type -AssemblyName System.Windows.Forms; \
                    $bytes = [Convert]::FromBase64String($env:MANTA_TYPE_B64); \
                    $text = [System.Text.Encoding]::UTF8.GetString($bytes); \
                    Set-Clipboard -Value $text; \
                    Start-Sleep -Milliseconds 30; \
                    [System.Windows.Forms.SendKeys]::SendWait('^v')";
                run_powershell(
                    script,
                    &[("MANTA_TYPE_B64", &b64)],
                    &format!("Typed {} chars", text.chars().count()),
                )
                .await
            }
            NodeCommand::KeyPress { key } => {
                let mapped = map_windows_sendkeys(&key);
                let script = "\
                    Add-Type -AssemblyName System.Windows.Forms; \
                    [System.Windows.Forms.SendKeys]::SendWait($env:MANTA_SENDKEYS)";
                run_powershell(
                    script,
                    &[("MANTA_SENDKEYS", &mapped)],
                    &format!("Pressed key '{key}'"),
                )
                .await
            }
            NodeCommand::Scroll { delta_y } => {
                if delta_y == 0 {
                    return NodeCommandResult {
                        ok: true,
                        output: "No scroll needed (delta_y=0)".into(),
                        image_base64: None,
                        image_mime: None,
                    };
                }
                let script = build_scroll_script(delta_y);
                run_powershell(&script, &[], &format!("Scrolled delta_y={delta_y}")).await
            }
            NodeCommand::Shell {
                command,
                timeout_secs,
            } => run_shell(&self.workdir, &command, timeout_secs).await,
        }
    }
}

async fn run_powershell(script: &str, envs: &[(&str, &str)], ok_msg: &str) -> NodeCommandResult {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    match cmd.output().await {
        Ok(o) if o.status.success() => NodeCommandResult {
            ok: true,
            output: ok_msg.to_string(),
            image_base64: None,
            image_mime: None,
        },
        Ok(o) => err_result(format!(
            "powershell.exe failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => err_result(format!("Failed to run powershell.exe: {e}")),
    }
}

pub(crate) fn parse_windows_resolution(output: &str) -> Option<(u32, u32)> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((w_str, h_str)) = trimmed.split_once('x')
            && let (Ok(w), Ok(h)) = (w_str.trim().parse::<u32>(), h_str.trim().parse::<u32>())
            && (200..=16_384).contains(&w)
            && (200..=16_384).contains(&h)
        {
            return Some((w, h));
        }
    }
    None
}

pub(crate) fn build_click_script(x: i32, y: i32, button: &str) -> String {
    let (down_flag, up_flag) = match button {
        "right" => (0x0008u32, 0x0010u32),
        "middle" => (0x0020u32, 0x0040u32),
        _ => (0x0002u32, 0x0004u32),
    };
    format!(
        "Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; \
         public static class MantaWinInput {{ \
           [DllImport(\"user32.dll\")] public static extern bool SetCursorPos(int X, int Y); \
           [DllImport(\"user32.dll\")] public static extern void mouse_event(uint f, uint dx, uint dy, int d, UIntPtr e); \
         }}'; \
         [MantaWinInput]::SetCursorPos({x}, {y}) | Out-Null; \
         [MantaWinInput]::mouse_event({down_flag}, 0, 0, 0, [UIntPtr]::Zero); \
         Start-Sleep -Milliseconds 15; \
         [MantaWinInput]::mouse_event({up_flag}, 0, 0, 0, [UIntPtr]::Zero)"
    )
}

pub(crate) fn build_scroll_script(delta_y: i32) -> String {
    // Protocol convention: delta_y < 0 scrolls UP, delta_y > 0 scrolls DOWN.
    // Win32 MOUSEEVENTF_WHEEL (0x0800): positive dwData = wheel UP (+120 per notch).
    let notches = delta_y.unsigned_abs().clamp(1, 20) as i32;
    let wheel_delta = if delta_y < 0 {
        120 * notches
    } else {
        -120 * notches
    };
    format!(
        "Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; \
         public static class MantaWinScroll {{ \
           [DllImport(\"user32.dll\")] public static extern void mouse_event(uint f, uint dx, uint dy, int d, UIntPtr e); \
         }}'; \
         [MantaWinScroll]::mouse_event(0x0800, 0, 0, {wheel_delta}, [UIntPtr]::Zero)"
    )
}

/// Converts xdotool-style key names (e.g. `Return`, `ctrl+c`, `alt+F4`, `BackSpace`)
/// into .NET `System.Windows.Forms.SendKeys` syntax.
pub(crate) fn map_windows_sendkeys(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() > 1 {
        let mut prefix = String::new();
        for &modifier in &parts[..parts.len() - 1] {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => prefix.push('^'),
                "alt" => prefix.push('%'),
                "shift" => prefix.push('+'),
                _ => {}
            }
        }
        let main_key = map_single_key(parts[parts.len() - 1]);
        return format!("{prefix}{main_key}");
    }

    map_single_key(trimmed)
}

fn map_single_key(k: &str) -> String {
    match k.to_ascii_lowercase().as_str() {
        "return" | "enter" => "{ENTER}".to_string(),
        "tab" => "{TAB}".to_string(),
        "escape" | "esc" => "{ESC}".to_string(),
        "backspace" | "bs" => "{BS}".to_string(),
        "delete" | "del" => "{DEL}".to_string(),
        "insert" | "ins" => "{INS}".to_string(),
        "up" => "{UP}".to_string(),
        "down" => "{DOWN}".to_string(),
        "left" => "{LEFT}".to_string(),
        "right" => "{RIGHT}".to_string(),
        "home" => "{HOME}".to_string(),
        "end" => "{END}".to_string(),
        "page_up" | "pageup" | "pgup" => "{PGUP}".to_string(),
        "page_down" | "pagedown" | "pgdn" => "{PGDN}".to_string(),
        "space" => " ".to_string(),
        "f1" => "{F1}".to_string(),
        "f2" => "{F2}".to_string(),
        "f3" => "{F3}".to_string(),
        "f4" => "{F4}".to_string(),
        "f5" => "{F5}".to_string(),
        "f6" => "{F6}".to_string(),
        "f7" => "{F7}".to_string(),
        "f8" => "{F8}".to_string(),
        "f9" => "{F9}".to_string(),
        "f10" => "{F10}".to_string(),
        "f11" => "{F11}".to_string(),
        "f12" => "{F12}".to_string(),
        _ => escape_sendkeys_literal(k),
    }
}

fn escape_sendkeys_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '+' | '^' | '%' | '~' | '(' | ')' | '{' | '}' | '[' | ']'
        ) {
            out.push('{');
            out.push(ch);
            out.push('}');
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_screen_resolution() {
        assert_eq!(
            parse_windows_resolution("2560x1440\r\n"),
            Some((2560, 1440))
        );
        assert_eq!(parse_windows_resolution("invalid"), None);
        assert_eq!(parse_windows_resolution("50x50"), None);
    }

    #[test]
    fn maps_common_keys_and_combos_for_sendkeys() {
        assert_eq!(map_windows_sendkeys("Return"), "{ENTER}");
        assert_eq!(map_windows_sendkeys("Escape"), "{ESC}");
        assert_eq!(map_windows_sendkeys("BackSpace"), "{BS}");
        assert_eq!(map_windows_sendkeys("ctrl+c"), "^c");
        assert_eq!(map_windows_sendkeys("alt+F4"), "%{F4}");
        assert_eq!(map_windows_sendkeys("ctrl+shift+v"), "^+v");
        assert_eq!(map_windows_sendkeys("a"), "a");
        assert_eq!(map_windows_sendkeys("+"), "{+}");
    }

    #[test]
    fn builds_click_and_scroll_scripts() {
        let click = build_click_script(420, 310, "right");
        assert!(click.contains("SetCursorPos(420, 310)"));
        assert!(click.contains("mouse_event(8,"));
        assert!(click.contains("mouse_event(16,"));

        let scroll_up = build_scroll_script(-3);
        assert!(scroll_up.contains("360"));
        let scroll_down = build_scroll_script(2);
        assert!(scroll_down.contains("-240"));
    }
}
