use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{RiskLevel, SandboxMode, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

const MAX_OUTPUT_BYTES: usize = 32_000;
const MAX_STREAM_BUDGET: usize = 16_000;

pub struct RunCommandTool;

#[async_trait]
impl Tool for RunCommandTool {
    fn name(&self) -> &str {
        "run_command"
    }

    fn description(&self) -> &str {
        "Execute a shell command in the workspace root (e.g. cargo test, git status, npm test). Streams live output and returns exit code, stdout, and stderr."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command string to execute."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Optional timeout in seconds (default 60, max 300)."
                }
            },
            "required": ["command"]
        })
    }

    async fn preview(&self, input: &Value, _ctx: &ToolContext) -> Option<String> {
        let cmd = input.get("command")?.as_str()?;
        Some(format!("$ {cmd}"))
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(cmd_str) = input.get("command").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: command"));
        };
        if let Some(reason) = detect_catastrophic_command(cmd_str) {
            return Ok(ToolOutput::err(format!(
                "Blocked dangerous shell command ({reason}): {cmd_str}"
            )));
        }
        let timeout_secs = input
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(60)
            .clamp(1, 300);

        let mut cmd = match build_shell_command(cmd_str, ctx) {
            Ok(c) => c,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn command: {cmd_str}"))?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let ctx_out = ctx.clone();
        let stdout_task = tokio::spawn(async move {
            let mut acc = String::new();
            let mut truncated = false;
            if let Some(pipe) = stdout_pipe {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ctx_out.emit_output("run_command", format!("{line}\n"));
                    if acc.len() < MAX_STREAM_BUDGET {
                        acc.push_str(&line);
                        acc.push('\n');
                    } else {
                        truncated = true;
                    }
                }
            }
            if truncated {
                acc.push_str("... (stdout truncated)\n");
            }
            acc
        });

        let ctx_err = ctx.clone();
        let stderr_task = tokio::spawn(async move {
            let mut acc = String::new();
            let mut truncated = false;
            if let Some(pipe) = stderr_pipe {
                let mut lines = BufReader::new(pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ctx_err.emit_output("run_command", format!("[stderr] {line}\n"));
                    if acc.len() < MAX_STREAM_BUDGET {
                        acc.push_str(&line);
                        acc.push('\n');
                    } else {
                        truncated = true;
                    }
                }
            }
            if truncated {
                acc.push_str("... (stderr truncated)\n");
            }
            acc
        });

        let cancel = ctx.cancel_token();
        let wait_outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                kill_process_tree(&mut child).await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                return Ok(ToolOutput::err(format!(
                    "Command cancelled by user: {cmd_str}"
                )));
            }
            res = tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()) => res,
        };

        let status = match wait_outcome {
            Ok(Ok(status)) => status,
            Ok(Err(err)) => {
                return Err(err).with_context(|| format!("Failed waiting for command: {cmd_str}"));
            }
            Err(_) => {
                kill_process_tree(&mut child).await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                return Ok(ToolOutput::err(format!(
                    "Command timed out after {} seconds: {}",
                    timeout_secs, cmd_str
                )));
            }
        };

        let stdout = stdout_task.await.unwrap_or_default();
        let stderr = stderr_task.await.unwrap_or_default();
        let code = status.code().unwrap_or(-1);

        let mut combined = format!("exit_code: {code}\n");
        if !stdout.is_empty() {
            combined.push_str(&format!("--- stdout ---\n{stdout}"));
        }
        if !stderr.is_empty() {
            combined.push_str(&format!("--- stderr ---\n{stderr}"));
        }

        if combined.len() > MAX_OUTPUT_BYTES {
            let truncated = &combined[..combined.floor_char_boundary(MAX_OUTPUT_BYTES)];
            combined = format!(
                "{truncated}\n... (output truncated at {} bytes)",
                MAX_OUTPUT_BYTES
            );
        }

        Ok(ToolOutput {
            content: combined,
            is_error: !status.success(),
            images: Vec::new(),
        })
    }
}

/// Constructs a workspace-scoped shell `Command` honoring `ctx.sandbox_mode()` and Unix process groups.
pub(crate) fn build_shell_command(cmd_str: &str, ctx: &ToolContext) -> Result<Command> {
    let mode = ctx.sandbox_mode();
    let use_bwrap = match mode {
        SandboxMode::Bwrap | SandboxMode::Strict => true,
        SandboxMode::Auto => bwrap_available(),
        SandboxMode::Off => false,
    };

    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd_str]);
        c
    } else if use_bwrap {
        if !bwrap_available() {
            bail!(
                "Sandbox mode ({mode:?}) requested, but `bwrap` (bubblewrap) is not installed on PATH."
            );
        }
        let ws = ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_root.clone());
        let ws_str = ws.display().to_string();
        let mut c = Command::new("bwrap");
        c.args([
            "--ro-bind",
            "/",
            "/",
            "--bind",
            &ws_str,
            &ws_str,
            "--tmpfs",
            "/tmp",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--unshare-pid",
            "--unshare-ipc",
            "--chdir",
            &ws_str,
            "--die-with-parent",
        ]);
        if mode == SandboxMode::Strict {
            c.arg("--unshare-net");
        }
        c.args(["--", "bash", "-c", cmd_str]);
        c
    } else {
        let mut c = Command::new("bash");
        c.args(["-c", cmd_str]);
        c
    };

    cmd.current_dir(&ctx.workspace_root).kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    Ok(cmd)
}

/// Terminates the spawned child and its entire process tree so background sub-processes
/// cannot outlive a cancelled or timed-out command (PGID kill on Unix, `taskkill /T /F` on Windows).
pub(crate) async fn kill_process_tree(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(unix)]
    if let Some(pid) = child.id()
        && pid > 1
    {
        // `--` is mandatory for util-linux `kill` so `-<pgid>` is parsed as a negative PGID
        // rather than a flag option!
        let _ = Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    #[cfg(windows)]
    if let Some(pid) = child.id()
        && pid > 0
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Blocks catastrophic host-destroying shell patterns even when running in `--auto` mode.
pub fn detect_catastrophic_command(cmd: &str) -> Option<&'static str> {
    let lower = cmd.to_ascii_lowercase();
    let collapsed: String = lower.split_whitespace().collect::<Vec<_>>().join(" ");

    if collapsed.contains(":(){ :|:& };:") || collapsed.contains(":(){:|:&};:") {
        return Some("fork bomb");
    }

    // Split on shell command separators (`&&`, `||`, `;`, `|`, `\n`) and inspect each sub-command.
    for segment in lower.split([';', '|', '&', '\n']) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let mut idx = 0;
        while idx < tokens.len()
            && (tokens[idx] == "sudo" || tokens[idx] == "env" || tokens[idx].contains('='))
        {
            idx += 1;
        }
        if idx >= tokens.len() {
            continue;
        }
        let prog = tokens[idx];
        let args = &tokens[idx + 1..];

        if prog == "mkfs" || prog.starts_with("mkfs.") {
            return Some("filesystem format");
        }

        if prog == "dd" {
            for arg in args {
                if let Some(target) = arg.strip_prefix("of=")
                    && target.starts_with("/dev/")
                    && !matches!(
                        target,
                        "/dev/null" | "/dev/zero" | "/dev/stdout" | "/dev/stderr"
                    )
                {
                    return Some("raw block device write");
                }
            }
        }

        if prog == "rm" {
            let mut has_recursive = false;
            let mut has_force = false;
            let mut targets = Vec::new();
            for &arg in args {
                if arg == "--recursive" {
                    has_recursive = true;
                } else if arg == "--force" {
                    has_force = true;
                } else if arg == "--no-preserve-root" {
                    return Some("root filesystem wipe");
                } else if arg.starts_with('-') && !arg.starts_with("--") {
                    if arg.contains('r') {
                        has_recursive = true;
                    }
                    if arg.contains('f') {
                        has_force = true;
                    }
                } else if arg != "--" {
                    targets.push(arg.trim_matches(['"', '\'']));
                }
            }
            if has_recursive && has_force {
                for target in targets {
                    if matches!(
                        target,
                        "/" | "/*"
                            | "/etc"
                            | "/etc/*"
                            | "/usr"
                            | "/usr/*"
                            | "/bin"
                            | "/sbin"
                            | "/lib"
                            | "/var"
                            | "/boot"
                            | "/home"
                            | "/home/*"
                            | "~"
                            | "~/*"
                    ) {
                        return Some("root/system filesystem wipe");
                    }
                }
            }
        }
    }
    None
}

pub fn bwrap_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let Some(path_var) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&path_var).any(|dir| dir.join("bwrap").is_file())
    })
}
