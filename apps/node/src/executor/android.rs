use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use rustcode_protocol::{NodeCommand, NodeCommandResult};
use tokio::process::Command;

use super::{NodeExecutor, err_result};

const DEFAULT_ADB_TIMEOUT: Duration = Duration::from_secs(20);

/// Bridges an Android phone or tablet (USB or Wireless ADB) as a first-class rustcode device node.
pub struct AndroidAdbExecutor {
    pub serial: Option<String>,
}

impl AndroidAdbExecutor {
    pub fn new(serial: Option<String>) -> Self {
        Self { serial }
    }

    fn adb(&self) -> Command {
        let mut cmd = Command::new("adb");
        if let Some(s) = &self.serial {
            cmd.args(["-s", s]);
        }
        cmd.kill_on_drop(true);
        cmd
    }

    /// Detects real Android screen dimensions via `adb shell wm size` (falls back to 1080x2400).
    pub async fn detect_resolution(&self) -> (u32, u32) {
        let mut cmd = self.adb();
        cmd.args(["shell", "wm", "size"]);
        if let Ok(Ok(out)) = tokio::time::timeout(DEFAULT_ADB_TIMEOUT, cmd.output()).await
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            // Prefer "Override size: WxH" if present, otherwise "Physical size: WxH".
            let mut found = None;
            for line in text.lines() {
                if let Some(rhs) = line.split(':').nth(1)
                    && let Some((w_s, h_s)) = rhs.trim().split_once('x')
                    && let (Ok(w), Ok(h)) = (w_s.trim().parse::<u32>(), h_s.trim().parse::<u32>())
                {
                    found = Some((w, h));
                }
            }
            if let Some(dim) = found {
                return dim;
            }
        }
        (1080, 2400)
    }
}

fn quote_android_input_text(text: &str) -> String {
    let encoded_spaces = text.replace(' ', "%s");
    let escaped = encoded_spaces.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn normalize_android_key(raw: &str) -> Option<String> {
    let mapped = match raw.trim() {
        "Return" | "Enter" | "enter" => "KEYCODE_ENTER",
        "BackSpace" | "Backspace" => "KEYCODE_DEL",
        "Escape" | "Esc" => "KEYCODE_ESCAPE",
        "Tab" => "KEYCODE_TAB",
        other => other,
    };
    if !mapped.is_empty()
        && mapped
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        Some(mapped.to_string())
    } else {
        None
    }
}

#[async_trait]
impl NodeExecutor for AndroidAdbExecutor {
    async fn execute(&self, command: NodeCommand) -> NodeCommandResult {
        match command {
            NodeCommand::Screenshot => {
                let mut cmd = self.adb();
                cmd.args(["exec-out", "screencap", "-p"]);
                match tokio::time::timeout(DEFAULT_ADB_TIMEOUT, cmd.output()).await {
                    Ok(Ok(o)) if o.status.success() && !o.stdout.is_empty() => {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&o.stdout);
                        NodeCommandResult {
                            ok: true,
                            output: format!(
                                "Captured Android screen ({} bytes PNG)",
                                o.stdout.len()
                            ),
                            image_base64: Some(b64),
                            image_mime: Some("image/png".to_string()),
                        }
                    }
                    Ok(Ok(o)) => err_result(format!(
                        "adb screencap failed: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    )),
                    Ok(Err(e)) => err_result(format!("adb error: {e}")),
                    Err(_) => err_result("adb screencap timed out after 20s".into()),
                }
            }
            NodeCommand::Click { x, y, .. } => {
                run_adb_shell(
                    self.adb(),
                    &["input", "tap", &x.to_string(), &y.to_string()],
                )
                .await
            }
            NodeCommand::TypeText { text } => {
                if !text.is_ascii() {
                    // Android `input text` rejects Korean/UTF-8; use ADBKeyboard broadcast.
                    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
                    let bcast = run_adb_shell(
                        self.adb(),
                        &[
                            "am",
                            "broadcast",
                            "-a",
                            "ADB_INPUT_B64",
                            "--es",
                            "msg",
                            &b64,
                        ],
                    )
                    .await;
                    if bcast.ok && bcast.output.contains("result=0") {
                        return bcast;
                    }
                    return err_result(format!(
                        "Non-ASCII Android typing requires ADBKeyboard IME to be installed and active (broadcast output: {})",
                        bcast.output
                    ));
                }
                let quoted = quote_android_input_text(&text);
                run_adb_shell(self.adb(), &["input", "text", &quoted]).await
            }
            NodeCommand::KeyPress { key } => {
                let Some(safe_key) = normalize_android_key(&key) else {
                    return err_result(format!("Invalid Android keyevent '{key}'"));
                };
                run_adb_shell(self.adb(), &["input", "keyevent", &safe_key]).await
            }
            NodeCommand::Scroll { delta_y } => {
                let y2 = (900 - delta_y.clamp(-600, 600)).to_string();
                run_adb_shell(
                    self.adb(),
                    &["input", "swipe", "500", "900", "500", &y2, "250"],
                )
                .await
            }
            NodeCommand::Shell {
                command,
                timeout_secs,
            } => {
                let secs = timeout_secs.clamp(1, 120);
                let mut cmd = self.adb();
                cmd.args(["shell", &command]);
                match tokio::time::timeout(Duration::from_secs(secs), cmd.output()).await {
                    Ok(Ok(o)) => NodeCommandResult {
                        ok: o.status.success(),
                        output: format!(
                            "{}{}",
                            String::from_utf8_lossy(&o.stdout),
                            String::from_utf8_lossy(&o.stderr)
                        ),
                        image_base64: None,
                        image_mime: None,
                    },
                    Ok(Err(e)) => err_result(format!("adb shell failed: {e}")),
                    Err(_) => err_result(format!("adb shell timed out after {secs}s")),
                }
            }
        }
    }
}

async fn run_adb_shell(mut cmd: Command, args: &[&str]) -> NodeCommandResult {
    cmd.arg("shell").args(args);
    match tokio::time::timeout(DEFAULT_ADB_TIMEOUT, cmd.output()).await {
        Ok(Ok(o)) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
            NodeCommandResult {
                ok: true,
                output: if stdout.is_empty() {
                    format!("adb shell {}", args.join(" "))
                } else {
                    stdout
                },
                image_base64: None,
                image_mime: None,
            }
        }
        Ok(Ok(o)) => err_result(format!(
            "adb shell failed: {}{}",
            String::from_utf8_lossy(&o.stderr).trim(),
            if o.stdout.is_empty() {
                String::new()
            } else {
                format!(" ({})", String::from_utf8_lossy(&o.stdout).trim())
            }
        )),
        Ok(Err(e)) => err_result(format!("adb error: {e}")),
        Err(_) => err_result(format!("adb shell {} timed out after 20s", args.join(" "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_key_and_text_sanitization() {
        assert_eq!(
            normalize_android_key("Return").as_deref(),
            Some("KEYCODE_ENTER")
        );
        assert_eq!(
            normalize_android_key("KEYCODE_HOME").as_deref(),
            Some("KEYCODE_HOME")
        );
        assert!(normalize_android_key("4; rm -rf /").is_none());
        assert_eq!(quote_android_input_text("a b'c"), "'a%sb'\\''c'");
    }
}
