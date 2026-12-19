use anyhow::{Context, Result};
use async_trait::async_trait;
use rustcode_core::{Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::fs::resolve_safe_path;

const MAX_DIFF_BYTES: usize = 32_000;

pub struct GitStatusTool;

#[async_trait]
impl Tool for GitStatusTool {
    fn name(&self) -> &str {
        "git_status"
    }

    fn description(&self) -> &str {
        "Read-only git repository overview: current branch, working tree status, and recent 5 commits."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(&self, _input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let status_out = Command::new("git")
            .args(["status", "--short", "--branch"])
            .current_dir(&ctx.workspace_root)
            .output()
            .await
            .context("Failed to execute git status")?;

        if !status_out.status.success() {
            let err = String::from_utf8_lossy(&status_out.stderr);
            return Ok(ToolOutput::err(format!(
                "git status failed: {}",
                err.trim()
            )));
        }

        let log_out = Command::new("git")
            .args(["log", "-n", "5", "--oneline"])
            .current_dir(&ctx.workspace_root)
            .output()
            .await;

        let mut report = String::new();
        report.push_str("=== Status ===\n");
        report.push_str(&String::from_utf8_lossy(&status_out.stdout));

        if let Ok(log) = log_out
            && log.status.success()
        {
            report.push_str("\n=== Recent Commits ===\n");
            report.push_str(&String::from_utf8_lossy(&log.stdout));
        }

        Ok(ToolOutput::ok(report))
    }
}

pub struct GitDiffTool;

#[async_trait]
impl Tool for GitDiffTool {
    fn name(&self) -> &str {
        "git_diff"
    }

    fn description(&self) -> &str {
        "Read-only git diff for unstaged or staged changes, optionally scoped to a specific path."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "staged": {
                    "type": "boolean",
                    "description": "If true, inspect staged changes (`git diff --staged`). Default false."
                },
                "path": {
                    "type": "string",
                    "description": "Optional file or directory path to restrict the diff."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let staged = input
            .get("staged")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let path = input.get("path").and_then(|v| v.as_str());

        let mut cmd = Command::new("git");
        cmd.arg("diff");
        if staged {
            cmd.arg("--staged");
        }
        if let Some(p) = path {
            let safe = match resolve_safe_path(&ctx.workspace_root, p) {
                Ok(resolved) => resolved,
                Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
            };
            cmd.arg("--").arg(safe);
        }
        cmd.current_dir(&ctx.workspace_root);

        let out = cmd.output().await.context("Failed to execute git diff")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Ok(ToolOutput::err(format!("git diff failed: {}", err.trim())));
        }

        let mut diff = String::from_utf8_lossy(&out.stdout).to_string();
        if diff.trim().is_empty() {
            return Ok(ToolOutput::ok(if staged {
                "(no staged changes)".to_string()
            } else {
                "(no unstaged changes)".to_string()
            }));
        }

        if diff.len() > MAX_DIFF_BYTES {
            let cut = diff.floor_char_boundary(MAX_DIFF_BYTES);
            diff = format!(
                "{}\n... (diff truncated at {} bytes)",
                &diff[..cut],
                MAX_DIFF_BYTES
            );
        }

        Ok(ToolOutput::ok(diff))
    }
}

pub struct GitLogTool;

#[async_trait]
impl Tool for GitLogTool {
    fn name(&self) -> &str {
        "git_log"
    }

    fn description(&self) -> &str {
        "Read-only git commit history (`git log`), safe in PLAN mode. Supports limit, optional path filter, and --stat."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "Number of commits to show (1..50, default 10)."
                },
                "path": {
                    "type": "string",
                    "description": "Optional file or directory path to filter commits."
                },
                "stat": {
                    "type": "boolean",
                    "description": "Include changed-file stats (--stat). Default false."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let limit = input
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(10)
            .clamp(1, 50);
        let path = input.get("path").and_then(|v| v.as_str());
        let stat = input.get("stat").and_then(|v| v.as_bool()).unwrap_or(false);

        let mut cmd = Command::new("git");
        cmd.args(["log", "-n", &limit.to_string()]);
        if stat {
            cmd.args(["--stat", "--date=short", "--pretty=format:%h %ad %an | %s"]);
        } else {
            cmd.args(["--date=short", "--pretty=format:%h %ad %an | %s"]);
        }
        if let Some(p) = path {
            let safe = match resolve_safe_path(&ctx.workspace_root, p) {
                Ok(resolved) => resolved,
                Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
            };
            cmd.arg("--").arg(safe);
        }
        cmd.current_dir(&ctx.workspace_root);

        let out = cmd.output().await.context("Failed to execute git log")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Ok(ToolOutput::err(format!("git log failed: {}", err.trim())));
        }

        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        if text.trim().is_empty() {
            return Ok(ToolOutput::ok("(no commits found)"));
        }
        if text.len() > MAX_DIFF_BYTES {
            let cut = text.floor_char_boundary(MAX_DIFF_BYTES);
            text = format!(
                "{}\n... (git log truncated at {} bytes)",
                &text[..cut],
                MAX_DIFF_BYTES
            );
        }
        Ok(ToolOutput::ok(text))
    }
}
