use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use crate::fs::resolve_safe_path;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{ExpectedFile, RiskLevel, SandboxMode, Tool, ToolContext, ToolOutput};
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
                "commit_receipt": {
                    "type": "string",
                    "description": "Optional unused workspace path for a cooperating command. The application must commit exactly MANTA_COMMIT_TOKEN (no newline) here only when its entire operation has committed. Resuming verifies the receipt without rerunning the command."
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

    fn target_paths(&self, input: &Value, ctx: &ToolContext) -> Vec<std::path::PathBuf> {
        input
            .get("commit_receipt")
            .and_then(Value::as_str)
            .and_then(|p| resolve_safe_path(&ctx.workspace_root, p).ok())
            .into_iter()
            .collect()
    }

    fn handles_cancellation(&self) -> bool {
        true
    }

    async fn expected_file(&self, input: &Value, ctx: &ToolContext) -> Option<ExpectedFile> {
        let path = self.target_paths(input, ctx).pop()?;
        let err = tokio::fs::symlink_metadata(&path).await.err()?;
        (err.kind() == std::io::ErrorKind::NotFound).then(|| ExpectedFile::commit_receipt(path))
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
        cmd.env_remove("MANTA_COMMIT_TOKEN");
        if input.get("commit_receipt").is_some() {
            let Some(token) = ctx.commit_token() else {
                return Ok(ToolOutput::err(
                    "A commit receipt requires a new workspace file, permitted reads and a durable session.",
                ));
            };
            cmd.env("MANTA_COMMIT_TOKEN", token);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn command: {cmd_str}"))?;

        #[cfg(windows)]
        let job = super::shell_job::ShellJob::attach_and_resume(&child)?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let ctx_out = ctx.clone();
        let read_stdout = async move {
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
        };

        let ctx_err = ctx.clone();
        let read_stderr = async move {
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
        };

        let cancel = ctx.cancel_token();
        #[cfg(not(windows))]
        let group = child.id();
        let completed = async {
            let (status, stdout, stderr) = tokio::join!(child.wait(), read_stdout, read_stderr);
            Ok::<_, std::io::Error>((status?, stdout, stderr))
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(format!("Command cancelled by user: {cmd_str}")),
            result = tokio::time::timeout(Duration::from_secs(timeout_secs), completed) => {
                match result {
                    Ok(result) => Ok(result.context("Failed waiting for shell")?),
                    Err(_) => Err(format!("Command timed out after {timeout_secs} seconds: {cmd_str}")),
                }
            }
        };
        let (status, stdout, stderr) = match outcome {
            Ok(done) => done,
            Err(message) => {
                #[cfg(windows)]
                {
                    job.terminate()?;
                    let _ = child.wait().await;
                }
                #[cfg(not(windows))]
                terminate_shell_group(&mut child, group).await;
                return Ok(ToolOutput::uncertain(message));
            }
        };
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
            unknown_effect: status.code().is_none(),
            content: combined,
            is_error: !status.success(),
            exit_code: status.code(),
            images: Vec::new(),
        })
    }
}

/// Default container image used when `SandboxMode::Docker` is active.
const DEFAULT_DOCKER_SANDBOX_IMAGE: &str = "alpine:3.20";

fn build_docker_args(
    ws_str: &str,
    cmd_str: &str,
    image: &str,
    allow_network: bool,
) -> Result<Vec<String>> {
    let trimmed = image.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("Invalid MANTA_SANDBOX_IMAGE value: `{image}`");
    }
    if ws_str.contains(':') {
        bail!("Workspace path cannot contain `:` when using Docker sandbox: `{ws_str}`");
    }
    let mut args = vec![
        "run".to_string(),
        "--rm".to_string(),
        "--read-only".to_string(),
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges:true".to_string(),
        "--tmpfs".to_string(),
        "/tmp:rw,nosuid".to_string(),
        "--pids-limit=256".to_string(),
        "--memory=1g".to_string(),
    ];
    if !allow_network {
        args.push("--network=none".to_string());
    }
    if std::env::var_os("MANTA_COMMIT_TOKEN").is_some() {
        args.push("-e".to_string());
        args.push("MANTA_COMMIT_TOKEN".to_string());
    }
    args.extend([
        "-v".to_string(),
        format!("{ws_str}:/workspace"),
        "--workdir".to_string(),
        "/workspace".to_string(),
        trimmed.to_string(),
        "sh".to_string(),
        "-c".to_string(),
        cmd_str.to_string(),
    ]);
    Ok(args)
}

/// Constructs a workspace-scoped shell `Command` honoring `ctx.sandbox_mode()` and Unix process groups.
pub(crate) fn build_shell_command(cmd_str: &str, ctx: &ToolContext) -> Result<Command> {
    let mode = ctx.sandbox_mode();
    let env_docker_image = std::env::var("MANTA_SANDBOX_IMAGE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let use_docker = match mode {
        SandboxMode::Docker => true,
        SandboxMode::Auto => {
            !bwrap_usable() && env_docker_image.is_some() && docker_available()
        }
        _ => false,
    };

    let use_bwrap = match mode {
        SandboxMode::Bwrap | SandboxMode::Strict => true,
        SandboxMode::Auto => !use_docker && bwrap_usable(),
        SandboxMode::Docker | SandboxMode::Off => false,
    };

    let mut cmd = if use_docker {
        if !docker_available() {
            bail!(
                "Sandbox mode ({mode:?}) requested, but `docker` is not installed on PATH."
            );
        }
        let ws = ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_root.clone());
        let ws_str = ws.display().to_string();
        let image = env_docker_image
            .as_deref()
            .unwrap_or(DEFAULT_DOCKER_SANDBOX_IMAGE);
        let allow_network = matches!(
            std::env::var("MANTA_SANDBOX_ALLOW_NET")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "true" | "yes")
        );
        let args = build_docker_args(&ws_str, cmd_str, image, allow_network)?;
        let mut c = Command::new("docker");
        c.args(args);
        c
    } else if use_bwrap {
        if cfg!(target_os = "windows") {
            bail!(
                "Sandbox mode ({mode:?}) requires Linux bubblewrap (`bwrap`); use `--sandbox docker` on Windows."
            );
        }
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
            "--tmpfs",
            "/run",
            "--tmpfs",
            "/tmp",
            "--bind",
            &ws_str,
            &ws_str,
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--unshare-pid",
            "--unshare-ipc",
            "--cap-drop",
            "ALL",
            "--new-session",
            "--clearenv",
            "--chdir",
            &ws_str,
            "--die-with-parent",
        ]);
        // Forward only safe non-secret toolchain/locale variables into the sandbox.
        for key in [
            "PATH",
            "HOME",
            "USER",
            "LANG",
            "LC_ALL",
            "TERM",
            "TMPDIR",
            "PYTHONPATH",
            "PYTHONDONTWRITEBYTECODE",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "MANTA_COMMIT_TOKEN",
        ] {
            if let Ok(val) = std::env::var(key) {
                c.args(["--setenv", key, &val]);
            }
        }
        if mode == SandboxMode::Strict {
            c.arg("--unshare-net");
        }
        c.args(["--", "bash", "-c", cmd_str]);
        c.stdin(Stdio::null());
        c
    } else if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd_str]);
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
    let group = child.id();
    terminate_shell_group(child, group).await;
}

async fn terminate_shell_group(child: &mut Child, group: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = group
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
    if let Some(pid) = group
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

/// Checks whether `bwrap` is both installed and permitted to create namespaces in this environment.
pub fn bwrap_usable() -> bool {
    static USABLE: OnceLock<bool> = OnceLock::new();
    *USABLE.get_or_init(|| {
        if cfg!(target_os = "windows") || !bwrap_available() {
            return false;
        }
        std::process::Command::new("bwrap")
            .args(["--ro-bind", "/", "/", "--", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

pub fn docker_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let Some(path_var) = std::env::var_os("PATH") else {
            return false;
        };
        let bin = if cfg!(target_os = "windows") {
            "docker.exe"
        } else {
            "docker"
        };
        std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_mode_parses_docker_aliases() {
        assert_eq!(SandboxMode::from_str_lossy("docker"), SandboxMode::Docker);
        assert_eq!(
            SandboxMode::from_str_lossy("container"),
            SandboxMode::Docker
        );
        assert_eq!(SandboxMode::from_str_lossy("strict"), SandboxMode::Strict);
        assert_eq!(SandboxMode::from_str_lossy("auto"), SandboxMode::Auto);
        assert_eq!(SandboxMode::from_str_lossy("off"), SandboxMode::Off);
    }

    #[test]
    fn docker_sandbox_args_lock_down_network_fs_and_workspace() {
        let args = build_docker_args("/tmp/ws", "echo hi", "alpine:3.20", false).unwrap();
        assert!(args.contains(&"--rm".to_string()));
        assert!(args.contains(&"--read-only".to_string()));
        assert!(args.contains(&"--network=none".to_string()));
        assert!(args.contains(&"--pids-limit=256".to_string()));
        assert!(args.contains(&"--memory=1g".to_string()));
        assert!(args.contains(&"/tmp/ws:/workspace".to_string()));
        assert_eq!(args[args.len() - 4..], ["alpine:3.20", "sh", "-c", "echo hi"]);
    }

    #[test]
    fn docker_sandbox_args_allow_network_opt_in_and_reject_bad_image() {
        let args = build_docker_args("/tmp/ws", "cargo test", "rust:1.85-slim", true).unwrap();
        assert!(!args.contains(&"--network=none".to_string()));
        assert!(build_docker_args("/tmp/ws", "ls", "--privileged", false).is_err());
        assert!(build_docker_args("/tmp/ws", "ls", "alpine:3.20; rm -rf /", false).is_err());
    }
}
