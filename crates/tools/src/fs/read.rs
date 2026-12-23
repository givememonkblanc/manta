use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::Engine as _;
use rustcode_core::{ImageAttachment, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use tokio::fs;

use super::resolve_safe_path;

const MAX_READ_LINES: usize = 500;
const MAX_READ_BYTES: usize = 40_000;
const MAX_IMAGE_FILE_BYTES: u64 = 10 * 1024 * 1024;

pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a text file in the workspace with 1-based line numbers. Supports optional start_line and end_line."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file relative to the workspace root."
                },
                "start_line": {
                    "type": "integer",
                    "description": "Optional 1-based start line (inclusive)."
                },
                "end_line": {
                    "type": "integer",
                    "description": "Optional 1-based end line (inclusive)."
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let path = resolve_safe_path(&ctx.workspace_root, path_str)?;
        let content = fs::read_to_string(&path)
            .await
            .with_context(|| format!("Failed to read '{}'", path.display()))?;

        if let Some(expected) = input.get("expected_sha256") {
            let expected: [u8; 32] = serde_json::from_value(expected.clone())?;
            if content.len() > 4 * 1024 * 1024
                || rustcode_core::ExpectedFile::new(path, content.as_bytes()).sha256 != expected
            {
                return Ok(ToolOutput::err(
                    "Artifact changed since production. Replan affected descendants.",
                ));
            }
        }
        let lines: Vec<&str> = content.lines().collect();
        let total_lines = lines.len();
        let start = input
            .get("start_line")
            .and_then(|v| v.as_u64())
            .map(|n| n.max(1) as usize)
            .unwrap_or(1);
        let requested_end = input
            .get("end_line")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(total_lines);

        if total_lines == 0 {
            return Ok(ToolOutput::ok(format!("File '{}' is empty.", path_str)));
        }
        if start > total_lines {
            return Ok(ToolOutput::err(format!(
                "start_line {} exceeds total lines ({})",
                start, total_lines
            )));
        }
        if requested_end < start {
            return Ok(ToolOutput::err(format!(
                "end_line ({}) must be >= start_line ({})",
                requested_end, start
            )));
        }

        let end = requested_end
            .min(total_lines)
            .min(start.saturating_add(MAX_READ_LINES - 1));
        let mut out = String::new();
        let mut truncated_bytes = false;
        let mut last_printed = start.saturating_sub(1);

        for (idx, line) in lines[(start - 1)..end].iter().enumerate() {
            let line_no = start + idx;
            let formatted = format!("{:>4} | {}\n", line_no, line);
            if out.len() + formatted.len() > MAX_READ_BYTES {
                truncated_bytes = true;
                break;
            }
            out.push_str(&formatted);
            last_printed = line_no;
        }

        if truncated_bytes || last_printed < total_lines {
            out.push_str(&format!(
                "\n... (showing lines {}-{} of {}; use start_line/end_line to read more)",
                start, last_printed, total_lines
            ));
        }

        Ok(ToolOutput::ok(out))
    }
}

/// Reads a local image file (PNG/JPEG/WebP/GIF) and returns it natively as a multimodal tool attachment.
pub struct ReadImageTool;

#[async_trait]
impl Tool for ReadImageTool {
    fn name(&self) -> &str {
        "read_image"
    }

    fn description(&self) -> &str {
        "Inspect a local image file (png, jpg, jpeg, webp, gif) in the workspace visually."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Image file path relative to workspace root."
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let path = resolve_safe_path(&ctx.workspace_root, path_str)?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mime_type = match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            _ => {
                return Ok(ToolOutput::err(format!(
                    "Unsupported image format '.{ext}'"
                )));
            }
        };
        let meta = fs::metadata(&path)
            .await
            .with_context(|| format!("Failed to stat image '{}'", path.display()))?;
        if meta.len() > MAX_IMAGE_FILE_BYTES {
            return Ok(ToolOutput::err("Image exceeds 10 MiB limit."));
        }
        let bytes = fs::read(&path)
            .await
            .with_context(|| format!("Failed to read image '{}'", path.display()))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(ToolOutput::ok_with_images(
            format!(
                "Loaded image '{}' ({}, {} bytes).",
                path_str,
                mime_type,
                bytes.len()
            ),
            vec![ImageAttachment {
                label: path_str.to_string(),
                mime_type: mime_type.to_string(),
                base64_data: b64,
            }],
        ))
    }
}

pub struct ListDirTool;

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "List files and subdirectories in a directory (up to depth 2, skipping .git, target, node_modules)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory path relative to workspace root (defaults to '.')."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let rel = input
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(".")
            .to_string();
        let dir = resolve_safe_path(&ctx.workspace_root, &rel)?;
        let lines = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let mut out = Vec::new();
            collect_dir_entries(&dir, "", 0, 2, &mut out)?;
            Ok(out)
        })
        .await??;
        if lines.is_empty() {
            Ok(ToolOutput::ok(format!("Directory '{}' is empty.", rel)))
        } else {
            Ok(ToolOutput::ok(lines.join("\n")))
        }
    }
}

fn collect_dir_entries(
    dir: &Path,
    prefix: &str,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<String>,
) -> Result<()> {
    if depth >= max_depth || out.len() >= 200 {
        return Ok(());
    }

    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("Failed to list '{}'", dir.display()))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if out.len() >= 200 {
            out.push("... (truncated at 200 entries)".to_string());
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(name.as_str(), ".git" | "target" | "node_modules") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            out.push(format!("{prefix}{name}@ (symlink)"));
        } else if meta.is_dir() {
            out.push(format!("{prefix}{name}/"));
            let _ = collect_dir_entries(
                &entry.path(),
                &format!("{prefix}  "),
                depth + 1,
                max_depth,
                out,
            );
        } else {
            out.push(format!("{prefix}{name} ({} B)", meta.len()));
        }
    }
    Ok(())
}

/// Read-only tool strictly scoped to discovered skill `SKILL.md` files (global or project).
pub struct ReadSkillTool {
    skills: HashMap<String, PathBuf>,
}

impl ReadSkillTool {
    pub fn new(entries: Vec<(String, PathBuf)>) -> Self {
        Self {
            skills: entries.into_iter().collect(),
        }
    }
}

#[async_trait]
impl Tool for ReadSkillTool {
    fn name(&self) -> &str {
        "read_skill"
    }

    fn description(&self) -> &str {
        "Read the full SKILL.md instructions for an available skill by name (works for both global and project skills)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exact skill name listed under Available Skills."
                }
            },
            "required": ["name"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(name) = input.get("name").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: name"));
        };
        let Some(path) = self.skills.get(name) else {
            let mut names: Vec<&str> = self.skills.keys().map(String::as_str).collect();
            names.sort();
            return Ok(ToolOutput::err(format!(
                "Unknown skill '{name}'. Available skills: {}",
                names.join(", ")
            )));
        };
        let text = fs::read_to_string(path)
            .await
            .with_context(|| format!("Failed to read skill '{}'", path.display()))?;
        Ok(ToolOutput::ok(text))
    }
}
