use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use rustcode_core::{RiskLevel, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;

use crate::shell::{build_shell_command, detect_catastrophic_command, kill_process_tree};

const MAX_LOG_LINES: usize = 200;

struct ManagedProcess {
    command: String,
    child: AsyncMutex<Child>,
    logs: Arc<Mutex<VecDeque<String>>>,
}

/// Manages long-running background commands (dev servers, watchers) with ring-buffered logs.
#[derive(Default, Clone)]
pub struct ProcessManager {
    next_id: Arc<AtomicUsize>,
    processes: Arc<AsyncMutex<HashMap<String, Arc<ManagedProcess>>>>,
}

impl ProcessManager {
    pub fn new() -> Self {
        Self::default()
    }
}

pub struct StartBackgroundTool {
    manager: ProcessManager,
}

impl StartBackgroundTool {
    pub fn new(manager: ProcessManager) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for StartBackgroundTool {
    fn name(&self) -> &str {
        "start_background"
    }

    fn description(&self) -> &str {
        "Start a long-running background shell command (e.g. dev server, watcher) and return its process id for log inspection or stopping."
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
                    "description": "Shell command to launch in the background."
                }
            },
            "required": ["command"]
        })
    }

    async fn preview(&self, input: &Value, _ctx: &ToolContext) -> Option<String> {
        let cmd = input.get("command")?.as_str()?;
        Some(format!("$ {cmd} &"))
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(cmd_str) = input.get("command").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: command"));
        };
        if let Some(reason) = detect_catastrophic_command(cmd_str) {
            return Ok(ToolOutput::err(format!(
                "Blocked dangerous background command ({reason}): {cmd_str}"
            )));
        }

        let mut cmd = match build_shell_command(cmd_str, ctx) {
            Ok(c) => c,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn background command: {cmd_str}"))?;

        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)));
        if let Some(stdout) = child.stdout.take() {
            let buf = Arc::clone(&logs);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    push_ring(&buf, line);
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let buf = Arc::clone(&logs);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    push_ring(&buf, format!("[stderr] {line}"));
                }
            });
        }

        let seq = self.manager.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("bg_{seq}");
        let entry = Arc::new(ManagedProcess {
            command: cmd_str.to_string(),
            child: AsyncMutex::new(child),
            logs,
        });

        self.manager
            .processes
            .lock()
            .await
            .insert(id.clone(), entry);

        Ok(ToolOutput::ok(format!(
            "Started background process `{id}`: {cmd_str}\nUse `read_background` to inspect logs or `stop_background` to terminate."
        )))
    }
}

pub struct ReadBackgroundTool {
    manager: ProcessManager,
}

impl ReadBackgroundTool {
    pub fn new(manager: ProcessManager) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for ReadBackgroundTool {
    fn name(&self) -> &str {
        "read_background"
    }

    fn description(&self) -> &str {
        "Check status and recent stdout/stderr logs of a background process (or list all background processes if id is omitted)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Background process id (e.g. 'bg_1'). Omit to list all."
                },
                "tail_lines": {
                    "type": "integer",
                    "description": "Number of recent log lines to return (default 50)."
                }
            }
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let map = self.manager.processes.lock().await;
        let Some(id) = input.get("id").and_then(|v| v.as_str()) else {
            if map.is_empty() {
                return Ok(ToolOutput::ok("No background processes running."));
            }
            let mut summary = Vec::new();
            for (pid, proc_entry) in map.iter() {
                let state = check_child_state(&proc_entry.child).await;
                summary.push(format!("- {pid} [{state}]: {}", proc_entry.command));
            }
            summary.sort();
            return Ok(ToolOutput::ok(summary.join("\n")));
        };

        let Some(entry) = map.get(id).cloned() else {
            return Ok(ToolOutput::err(format!(
                "Unknown background process '{id}'"
            )));
        };
        drop(map);

        let tail = input
            .get("tail_lines")
            .and_then(|v| v.as_u64())
            .unwrap_or(50)
            .clamp(1, MAX_LOG_LINES as u64) as usize;

        let state = check_child_state(&entry.child).await;
        let lines: Vec<String> = {
            let guard = entry.logs.lock().unwrap_or_else(|e| e.into_inner());
            let start = guard.len().saturating_sub(tail);
            guard.iter().skip(start).cloned().collect()
        };

        let body = if lines.is_empty() {
            "(no output yet)".to_string()
        } else {
            lines.join("\n")
        };

        Ok(ToolOutput::ok(format!(
            "Process `{id}` ({}) — status: {state}\n--- logs ---\n{body}",
            entry.command
        )))
    }
}

pub struct StopBackgroundTool {
    manager: ProcessManager,
}

impl StopBackgroundTool {
    pub fn new(manager: ProcessManager) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for StopBackgroundTool {
    fn name(&self) -> &str {
        "stop_background"
    }

    fn description(&self) -> &str {
        "Terminate and clean up a running background process by id."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Execute
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Background process id to stop (e.g. 'bg_1')."
                }
            },
            "required": ["id"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(id) = input.get("id").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: id"));
        };
        let entry = self.manager.processes.lock().await.remove(id);
        let Some(entry) = entry else {
            return Ok(ToolOutput::err(format!(
                "Unknown background process '{id}'"
            )));
        };

        let mut child = entry.child.lock().await;
        kill_process_tree(&mut child).await;
        Ok(ToolOutput::ok(format!(
            "Stopped background process `{id}` ({}).",
            entry.command
        )))
    }
}

fn push_ring(logs: &Mutex<VecDeque<String>>, line: String) {
    let mut guard = logs.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_LOG_LINES {
        guard.pop_front();
    }
    guard.push_back(line);
}

async fn check_child_state(child: &AsyncMutex<Child>) -> String {
    let mut guard = child.lock().await;
    match guard.try_wait() {
        Ok(Some(status)) => format!("exited ({})", status.code().unwrap_or(-1)),
        Ok(None) => "running".to_string(),
        Err(_) => "unknown".to_string(),
    }
}
