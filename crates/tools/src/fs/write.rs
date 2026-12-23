use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{ExpectedFile, RiskLevel, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use tokio::fs;

use super::{make_unified_diff, resolve_safe_path};

pub struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Create a new file or overwrite an existing file with the full content. Creates parent directories automatically."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Write
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to write relative to workspace root."
                },
                "content": {
                    "type": "string",
                    "description": "Full text content to write."
                }
            },
            "required": ["path", "content"]
        })
    }

    async fn preview(&self, input: &Value, ctx: &ToolContext) -> Option<String> {
        let path_str = input.get("path")?.as_str()?;
        let new_content = input.get("content")?.as_str()?;
        let path = resolve_safe_path(&ctx.workspace_root, path_str).ok()?;
        let old_content = fs::read_to_string(&path).await.unwrap_or_default();
        Some(make_unified_diff(path_str, &old_content, new_content))
    }

    fn target_paths(&self, input: &Value, ctx: &ToolContext) -> Vec<PathBuf> {
        input
            .get("path")
            .and_then(|v| v.as_str())
            .and_then(|p| resolve_safe_path(&ctx.workspace_root, p).ok())
            .into_iter()
            .collect()
    }

    async fn expected_file(&self, input: &Value, ctx: &ToolContext) -> Option<ExpectedFile> {
        let path = resolve_safe_path(&ctx.workspace_root, input.get("path")?.as_str()?).ok()?;
        Some(ExpectedFile::new(
            path,
            input.get("content")?.as_str()?.as_bytes(),
        ))
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let Some(content) = input.get("content").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: content"));
        };

        let path = resolve_safe_path(&ctx.workspace_root, path_str)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        fs::write(&path, content)
            .await
            .with_context(|| format!("Failed to write '{}'", path.display()))?;

        let line_count = content.lines().count();
        Ok(ToolOutput::ok(format!(
            "Wrote {} bytes ({} lines) to {}",
            content.len(),
            line_count,
            path_str
        )))
    }
}

pub struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn description(&self) -> &str {
        "Surgically replace an exact substring in an existing file. Fails if old_text is not found or matches multiple times (unless replace_all is true)."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Write
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to edit."
                },
                "old_text": {
                    "type": "string",
                    "description": "Exact existing text to replace."
                },
                "new_text": {
                    "type": "string",
                    "description": "Replacement text."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "If true, replace all occurrences. Default false."
                }
            },
            "required": ["path", "old_text", "new_text"]
        })
    }

    async fn preview(&self, input: &Value, ctx: &ToolContext) -> Option<String> {
        let path_str = input.get("path")?.as_str()?;
        let old_text = input.get("old_text")?.as_str()?;
        let new_text = input.get("new_text")?.as_str()?;
        let replace_all = input
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let path = resolve_safe_path(&ctx.workspace_root, path_str).ok()?;
        let current = fs::read_to_string(&path).await.ok()?;
        let updated = apply_edit(&current, old_text, new_text, replace_all).ok()?;
        Some(make_unified_diff(path_str, &current, &updated))
    }

    fn target_paths(&self, input: &Value, ctx: &ToolContext) -> Vec<PathBuf> {
        input
            .get("path")
            .and_then(|v| v.as_str())
            .and_then(|p| resolve_safe_path(&ctx.workspace_root, p).ok())
            .into_iter()
            .collect()
    }

    async fn expected_file(&self, input: &Value, ctx: &ToolContext) -> Option<ExpectedFile> {
        let path = resolve_safe_path(&ctx.workspace_root, input.get("path")?.as_str()?).ok()?;
        if !fs::metadata(&path).await.ok()?.is_file() {
            return None;
        }
        let current = fs::read_to_string(&path).await.ok()?;
        let updated = apply_edit(
            &current,
            input.get("old_text")?.as_str()?,
            input.get("new_text")?.as_str()?,
            input
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        )
        .ok()?;
        Some(ExpectedFile::new(path, updated.as_bytes()))
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let Some(old_text) = input.get("old_text").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: old_text"));
        };
        let Some(new_text) = input.get("new_text").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: new_text"));
        };
        let replace_all = input
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let path = resolve_safe_path(&ctx.workspace_root, path_str)?;
        let current = fs::read_to_string(&path)
            .await
            .with_context(|| format!("Failed to read '{}'", path.display()))?;

        let updated = match apply_edit(&current, old_text, new_text, replace_all) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };

        fs::write(&path, &updated)
            .await
            .with_context(|| format!("Failed to write '{}'", path.display()))?;

        let diff = make_unified_diff(path_str, &current, &updated);
        Ok(ToolOutput::ok(format!("Edited {path_str}:\n{diff}")))
    }
}

fn apply_edit(current: &str, old_text: &str, new_text: &str, replace_all: bool) -> Result<String> {
    if old_text.is_empty() {
        bail!("old_text cannot be empty");
    }
    let count = current.matches(old_text).count();
    if count == 0 {
        bail!("old_text was not found in the file. Read the file again to verify exact text.");
    }
    if count > 1 && !replace_all {
        bail!(
            "old_text matched {} times. Include more surrounding lines to make it unique, or set replace_all=true.",
            count
        );
    }
    if replace_all {
        Ok(current.replace(old_text, new_text))
    } else {
        Ok(current.replacen(old_text, new_text, 1))
    }
}
