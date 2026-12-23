use std::path::PathBuf;

use anyhow::{Context, Result};
use async_trait::async_trait;
use rustcode_core::{RiskLevel, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use tokio::fs;

use crate::fs::resolve_safe_path;

fn memory_file_path(ctx: &ToolContext) -> Result<PathBuf> {
    let manta = resolve_safe_path(&ctx.workspace_root, ".manta/memory.md")?;
    let legacy = resolve_safe_path(&ctx.workspace_root, ".rustcode/memory.md")?;
    if !manta.is_file() && legacy.is_file() {
        Ok(legacy)
    } else {
        Ok(manta)
    }
}

pub struct MemoryReadTool;

#[async_trait]
impl Tool for MemoryReadTool {
    fn name(&self) -> &str {
        "memory_read"
    }

    fn description(&self) -> &str {
        "Read durable project memory stored in `.manta/memory.md` (conventions, ports, user preferences, architectural decisions)."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path = match memory_file_path(ctx) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };
        match fs::read_to_string(&path).await {
            Ok(text) if !text.trim().is_empty() => Ok(ToolOutput::ok(text)),
            Ok(_) => Ok(ToolOutput::ok(
                "(no project memory recorded yet in .manta/memory.md)",
            )),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ToolOutput::ok(
                "(no project memory recorded yet in .manta/memory.md)",
            )),
            Err(err) => Ok(ToolOutput::err(format!(
                "Failed to read '{}': {err}",
                path.display()
            ))),
        }
    }
}

pub struct MemoryWriteTool;

#[async_trait]
impl Tool for MemoryWriteTool {
    fn name(&self) -> &str {
        "memory_write"
    }

    fn description(&self) -> &str {
        "Save durable project knowledge (build quirks, user corrections, key paths/decisions) to `.manta/memory.md` so future sessions remember it."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Write
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "content": {
                    "type": "string",
                    "description": "Concise markdown bullet(s) or full document content to save."
                },
                "mode": {
                    "type": "string",
                    "enum": ["append", "replace"],
                    "description": "Whether to append a new entry (default) or replace the whole memory file."
                }
            },
            "required": ["content"]
        })
    }

    fn target_paths(&self, _input: &Value, ctx: &ToolContext) -> Vec<PathBuf> {
        memory_file_path(ctx).into_iter().collect()
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(content) = input.get("content").and_then(|v| v.as_str()).map(str::trim) else {
            return Ok(ToolOutput::err("Missing required parameter: content"));
        };
        if content.is_empty() {
            return Ok(ToolOutput::err("content cannot be empty"));
        }
        let mode = input
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("append");
        if mode != "append" && mode != "replace" {
            return Ok(ToolOutput::err(format!(
                "Invalid mode '{mode}': expected 'append' or 'replace'"
            )));
        }

        let path = match memory_file_path(ctx) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .with_context(|| format!("Failed to create '{}'", parent.display()))?;
        }

        let next = if mode == "replace" {
            format!("{content}\n")
        } else {
            let existing = match fs::read_to_string(&path).await {
                Ok(text) => text,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(err) => {
                    return Ok(ToolOutput::err(format!(
                        "Failed to read existing '{}': {err}",
                        path.display()
                    )));
                }
            };
            let entry = if content.starts_with('-') || content.starts_with('#') {
                content.to_string()
            } else {
                format!("- {content}")
            };
            if existing.trim().is_empty() {
                format!("# Project Memory\n\n{entry}\n")
            } else {
                format!("{}\n{entry}\n", existing.trim_end())
            }
        };

        fs::write(&path, &next)
            .await
            .with_context(|| format!("Failed to write '{}'", path.display()))?;

        Ok(ToolOutput::ok(format!(
            "Updated .rustcode/memory.md ({mode}, {} bytes).",
            next.len()
        )))
    }
}
