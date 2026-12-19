use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use base64::Engine as _;
use rustcode_protocol::{NodeCommand, NodeCommandResult};
use tokio::process::Command;

use super::{NodeExecutor, err_result, render_svg_screen, run_shell};

/// Executes commands on a Linux/macOS/Windows/RaspberryPi host using native OS tools.
pub struct HostDesktopExecutor {
    pub workdir: PathBuf,
}

impl HostDesktopExecutor {
    pub fn new(workdir: PathBuf) -> Self {
        Self { workdir }
    }

    /// Best-effort real screen resolution auto-detection via `wlr-randr` (Wayland), `xrandr`, or `xdpyinfo`.
    pub async fn detect_resolution() -> (u32, u32) {
        if is_wayland_session()
            && let Ok(out) = Command::new("wlr-randr").output().await
            && out.status.success()
            && let Some(dim) = parse_wlr_randr_resolution(&String::from_utf8_lossy(&out.stdout))
        {
            return dim;
        }
        if let Ok(out) = Command::new("xrandr").arg("--current").output().await
            && out.status.success()
            && let Some(dim) = parse_xrandr_resolution(&String::from_utf8_lossy(&out.stdout))
        {
            return dim;
        }
        if let Ok(out) = Command::new("xdpyinfo").output().await
            && out.status.success()
            && let Some(dim) = parse_xdpyinfo_resolution(&String::from_utf8_lossy(&out.stdout))
        {
            return dim;
        }
        if let Ok(out) = Command::new("wlr-randr").output().await
            && out.status.success()
            && let Some(dim) = parse_wlr_randr_resolution(&String::from_utf8_lossy(&out.stdout))
        {
            return dim;
        }
        (960, 540)
    }

    async fn capture_screen(&self) -> Result<(String, String)> {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_cap_{}.png",
            uuid::Uuid::new_v4().simple()
        ));
        let tmp_str = tmp.display().to_string();

        let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("screencapture", &["-x", &tmp_str])]
        } else {
            &[
                ("grim", &[&tmp_str]),
                ("scrot", &["-o", &tmp_str]),
                ("import", &["-window", "root", &tmp_str]),
            ]
        };

        for (bin, args) in candidates {
            let ok_bytes = if let Ok(status) = Command::new(bin).args(*args).status().await
                && status.success()
            {
                tokio::fs::read(&tmp).await.ok()
            } else {
                None
            };
            let _ = tokio::fs::remove_file(&tmp).await;
            if let Some(bytes) = ok_bytes
                && !bytes.is_empty()
            {
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                return Ok((b64, "image/png".to_string()));
            }
        }

        let svg = render_svg_screen("Host Desktop (Headless / No DISPLAY)", &[]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(svg.as_bytes());
        Ok((b64, "image/svg+xml".to_string()))
    }
}

#[async_trait]
impl NodeExecutor for HostDesktopExecutor {
    async fn execute(&self, command: NodeCommand) -> NodeCommandResult {
        match command {
            NodeCommand::Screenshot => match self.capture_screen().await {
                Ok((b64, mime)) => NodeCommandResult {
                    ok: true,
                    output: format!("Captured screenshot ({mime})"),
                    image_base64: Some(b64),
                    image_mime: Some(mime),
                },
                Err(e) => err_result(format!("Screenshot failed: {e:#}")),
            },
            NodeCommand::Click { x, y, button } => {
                if is_wayland_session() && binary_exists("ydotool") {
                    let btn_code = match button.as_str() {
                        "right" => "0xC1",
                        "middle" => "0xC2",
                        _ => "0xC0",
                    };
                    let move_res = run_input_cmd(
                        "ydotool",
                        &[
                            "mousemove",
                            "--absolute",
                            "-x",
                            &x.to_string(),
                            "-y",
                            &y.to_string(),
                        ],
                    )
                    .await;
                    if !move_res.ok {
                        return move_res;
                    }
                    return run_input_cmd("ydotool", &["click", btn_code]).await;
                }
                let btn_num = match button.as_str() {
                    "right" => "3",
                    "middle" => "2",
                    _ => "1",
                };
                run_input_cmd(
                    "xdotool",
                    &[
                        "mousemove",
                        &x.to_string(),
                        &y.to_string(),
                        "click",
                        btn_num,
                    ],
                )
                .await
            }
            NodeCommand::TypeText { text } => {
                // Non-ASCII (e.g. Korean/CJK/emoji) drops under raw xdotool/ydotool key synthesis:
                // route through native clipboard + Ctrl+V/Cmd+V paste for lossless Unicode input.
                if !text.is_ascii() {
                    return paste_unicode_text(&text).await;
                }
                if is_wayland_session() {
                    if binary_exists("wtype") {
                        return run_input_cmd("wtype", &["--", &text]).await;
                    }
                    if binary_exists("ydotool") {
                        return run_input_cmd("ydotool", &["type", "--", &text]).await;
                    }
                }
                run_input_cmd("xdotool", &["type", "--delay", "12", "--", &text]).await
            }
            NodeCommand::KeyPress { key } => {
                if is_wayland_session() && binary_exists("wtype") {
                    return run_input_cmd("wtype", &["-k", &key]).await;
                }
                run_input_cmd("xdotool", &["key", &key]).await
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
                if is_wayland_session() && binary_exists("ydotool") {
                    let wheel = (-delta_y.signum()).to_string();
                    return run_input_cmd("ydotool", &["mousemove", "-w", "--", "0", &wheel]).await;
                }
                let btn = if delta_y < 0 { "4" } else { "5" };
                run_input_cmd("xdotool", &["click", btn]).await
            }
            NodeCommand::Shell {
                command,
                timeout_secs,
            } => run_shell(&self.workdir, &command, timeout_secs).await,
        }
    }
}

async fn run_input_cmd(bin: &str, args: &[&str]) -> NodeCommandResult {
    match Command::new(bin).args(args).output().await {
        Ok(o) if o.status.success() => NodeCommandResult {
            ok: true,
            output: format!("Executed {bin} {}", args.join(" ")),
            image_base64: None,
            image_mime: None,
        },
        Ok(o) => err_result(format!(
            "{bin} failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => err_result(format!(
            "Failed to run '{bin}' (install xdotool for X11 or wtype/ydotool for Wayland): {e}"
        )),
    }
}

fn is_wayland_session() -> bool {
    std::env::var("WAYLAND_DISPLAY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

fn binary_exists(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

async fn write_clipboard(bin: &str, args: &[&str], text: &str) -> bool {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes()).await;
    }
    child.wait().await.map(|s| s.success()).unwrap_or(false)
}

async fn paste_unicode_text(text: &str) -> NodeCommandResult {
    if cfg!(target_os = "macos") {
        if write_clipboard("pbcopy", &[], text).await {
            return run_input_cmd(
                "osascript",
                &[
                    "-e",
                    "tell application \"System Events\" to keystroke \"v\" using command down",
                ],
            )
            .await;
        }
    } else if is_wayland_session() {
        if binary_exists("wtype") {
            return run_input_cmd("wtype", &["--", text]).await;
        }
        if binary_exists("wl-copy") && write_clipboard("wl-copy", &[], text).await {
            if binary_exists("ydotool") {
                return run_input_cmd("ydotool", &["key", "29:1", "47:1", "47:0", "29:0"]).await;
            }
            return err_result(
                "Copied Unicode text to Wayland clipboard, but could not paste (install wtype or ydotool)"
                    .into(),
            );
        }
    } else {
        let copied = (binary_exists("xclip")
            && write_clipboard("xclip", &["-selection", "clipboard"], text).await)
            || (binary_exists("xsel")
                && write_clipboard("xsel", &["--clipboard", "--input"], text).await);
        if copied {
            return run_input_cmd("xdotool", &["key", "--clearmodifiers", "ctrl+v"]).await;
        }
    }
    // Fallback to xdotool if clipboard helpers are unavailable
    run_input_cmd("xdotool", &["type", "--delay", "12", "--", text]).await
}

pub(crate) fn parse_wlr_randr_resolution(output: &str) -> Option<(u32, u32)> {
    for line in output.lines() {
        if line.contains("current")
            && let Some(dim) = extract_wxh(line)
        {
            return Some(dim);
        }
    }
    None
}

pub(crate) fn parse_xrandr_resolution(output: &str) -> Option<(u32, u32)> {
    // Prefer active mode marked with `*` (e.g. "   1920x1080     60.00*+")
    for line in output.lines() {
        if line.contains('*')
            && let Some(dim) = extract_wxh(line)
        {
            return Some(dim);
        }
    }
    // Fallback: "current 1920 x 1080"
    for line in output.lines() {
        if let Some(pos) = line.find("current ") {
            let parts: Vec<&str> = line[pos + 8..].split_whitespace().take(3).collect();
            if parts.len() == 3
                && parts[1] == "x"
                && let (Ok(w), Ok(h)) = (
                    parts[0].trim_end_matches(',').parse::<u32>(),
                    parts[2].trim_end_matches(',').parse::<u32>(),
                )
            {
                return Some((w, h));
            }
        }
    }
    None
}

pub(crate) fn parse_xdpyinfo_resolution(output: &str) -> Option<(u32, u32)> {
    for line in output.lines() {
        if line.contains("dimensions:")
            && let Some(dim) = extract_wxh(line)
        {
            return Some(dim);
        }
    }
    None
}

fn extract_wxh(line: &str) -> Option<(u32, u32)> {
    for token in line.split_whitespace() {
        let clean = token.trim_matches(|c: char| !c.is_ascii_digit() && c != 'x');
        if let Some((w_str, h_str)) = clean.split_once('x')
            && let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>())
            && (200..=16_384).contains(&w)
            && (200..=16_384).contains(&h)
        {
            return Some((w, h));
        }
    }
    None
}
