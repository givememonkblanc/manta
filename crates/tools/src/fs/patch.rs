use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{RiskLevel, Tool, ToolContext, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::fs;

use super::{make_unified_diff, resolve_safe_path};

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum PatchOp {
    Create {
        path: String,
        content: String,
    },
    Replace {
        path: String,
        old_text: String,
        #[serde(default)]
        new_text: String,
        #[serde(default)]
        replace_all: bool,
    },
    Delete {
        path: String,
    },
}

struct PlannedChange {
    rel_path: String,
    abs_path: PathBuf,
    original_content: Option<String>,
    new_content: Option<String>,
}

/// Codex CLI-inspired multi-file atomic patch tool: validates all operations before writing anything.
pub struct ApplyPatchTool;

impl ApplyPatchTool {
    async fn plan(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<PlannedChange>> {
        let Some(ops_val) = input.get("operations") else {
            bail!("Missing required parameter: operations");
        };
        let ops: Vec<PatchOp> = serde_json::from_value(ops_val.clone()).with_context(|| {
            "Invalid operations array. Expected items like \
             {\"op\":\"replace\",\"path\":\"...\",\"old_text\":\"...\",\"new_text\":\"...\"}, \
             {\"op\":\"create\",\"path\":\"...\",\"content\":\"...\"}, or \
             {\"op\":\"delete\",\"path\":\"...\"}"
        })?;
        if ops.is_empty() {
            bail!("operations list cannot be empty");
        }

        // In-memory virtual filesystem overlay so multiple ops on the same file compose cleanly.
        let mut order: Vec<PathBuf> = Vec::new();
        let mut rel_names: HashMap<PathBuf, String> = HashMap::new();
        let mut originals: HashMap<PathBuf, Option<String>> = HashMap::new();
        let mut current_state: HashMap<PathBuf, Option<String>> = HashMap::new();

        for op in ops {
            match op {
                PatchOp::Create { path, content } => {
                    let abs_path = resolve_safe_path(&ctx.workspace_root, &path)?;
                    if !originals.contains_key(&abs_path) {
                        let existing = read_optional_regular_file(&abs_path, &path).await?;
                        order.push(abs_path.clone());
                        rel_names.insert(abs_path.clone(), path.clone());
                        originals.insert(abs_path.clone(), existing.clone());
                        current_state.insert(abs_path.clone(), existing);
                    }
                    current_state.insert(abs_path, Some(content));
                }
                PatchOp::Replace {
                    path,
                    old_text,
                    new_text,
                    replace_all,
                } => {
                    if old_text.is_empty() {
                        bail!("old_text cannot be empty for '{path}'");
                    }
                    let abs_path = resolve_safe_path(&ctx.workspace_root, &path)?;
                    if !originals.contains_key(&abs_path) {
                        let existing = read_optional_regular_file(&abs_path, &path).await?;
                        order.push(abs_path.clone());
                        rel_names.insert(abs_path.clone(), path.clone());
                        originals.insert(abs_path.clone(), existing.clone());
                        current_state.insert(abs_path.clone(), existing);
                    }
                    let Some(current) = current_state.get(&abs_path).and_then(|v| v.as_ref())
                    else {
                        bail!("Failed to read '{path}': file does not exist");
                    };
                    let matches = current.matches(&old_text).count();
                    if matches == 0 {
                        bail!("old_text not found in '{path}'");
                    }
                    if matches > 1 && !replace_all {
                        bail!(
                            "old_text matched {matches} times in '{path}'; add context or set replace_all=true"
                        );
                    }
                    let updated = if replace_all {
                        current.replace(&old_text, &new_text)
                    } else {
                        current.replacen(&old_text, &new_text, 1)
                    };
                    current_state.insert(abs_path, Some(updated));
                }
                PatchOp::Delete { path } => {
                    let abs_path = resolve_safe_path(&ctx.workspace_root, &path)?;
                    if !originals.contains_key(&abs_path) {
                        let existing = read_optional_regular_file(&abs_path, &path).await?;
                        order.push(abs_path.clone());
                        rel_names.insert(abs_path.clone(), path.clone());
                        originals.insert(abs_path.clone(), existing.clone());
                        current_state.insert(abs_path.clone(), existing);
                    }
                    if current_state
                        .get(&abs_path)
                        .and_then(|v| v.as_ref())
                        .is_none()
                    {
                        bail!("Cannot delete '{path}': file does not exist");
                    }
                    current_state.insert(abs_path, None);
                }
            }
        }

        let mut planned = Vec::with_capacity(order.len());
        for abs_path in order {
            let rel_path = rel_names.remove(&abs_path).unwrap_or_default();
            let original_content = originals.remove(&abs_path).unwrap_or(None);
            let new_content = current_state.remove(&abs_path).unwrap_or(None);
            planned.push(PlannedChange {
                rel_path,
                abs_path,
                original_content,
                new_content,
            });
        }
        Ok(planned)
    }
}

async fn read_optional_regular_file(abs_path: &PathBuf, rel_path: &str) -> Result<Option<String>> {
    match fs::symlink_metadata(abs_path).await {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                bail!("'{rel_path}' is not a regular file");
            }
            let text = fs::read_to_string(abs_path)
                .await
                .with_context(|| format!("Failed to read '{rel_path}'"))?;
            Ok(Some(text))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("Failed to stat '{rel_path}'")),
    }
}

#[async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str {
        "apply_patch"
    }

    fn description(&self) -> &str {
        "Atomically apply multiple file operations (create, replace, delete) in a single turn. All operations are validated before any file is written."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::Write
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "operations": {
                    "type": "array",
                    "description": "Ordered list of file patch operations.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": { "type": "string", "enum": ["create", "replace", "delete"] },
                            "path": { "type": "string" },
                            "content": { "type": "string" },
                            "old_text": { "type": "string" },
                            "new_text": { "type": "string" },
                            "replace_all": { "type": "boolean" }
                        },
                        "required": ["op", "path"]
                    }
                }
            },
            "required": ["operations"]
        })
    }

    async fn preview(&self, input: &Value, ctx: &ToolContext) -> Option<String> {
        let planned = self.plan(input, ctx).await.ok()?;
        let diffs: Vec<String> = planned
            .iter()
            .map(|c| {
                let old_text = c.original_content.as_deref().unwrap_or("");
                let new_text = c.new_content.as_deref().unwrap_or("");
                make_unified_diff(&c.rel_path, old_text, new_text)
            })
            .collect();
        Some(diffs.join("\n"))
    }

    fn target_paths(&self, input: &Value, ctx: &ToolContext) -> Vec<PathBuf> {
        let Some(arr) = input.get("operations").and_then(|v| v.as_array()) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for item in arr {
            if let Some(p) = item.get("path").and_then(|v| v.as_str())
                && let Ok(abs) = resolve_safe_path(&ctx.workspace_root, p)
                && seen.insert(abs.clone())
            {
                out.push(abs);
            }
        }
        out
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let planned = match self.plan(&input, ctx).await {
            Ok(p) => p,
            Err(err) => return Ok(ToolOutput::err(format!("Patch validation failed: {err:#}"))),
        };

        let mut committed: Vec<&PlannedChange> = Vec::with_capacity(planned.len());
        let mut summary = Vec::with_capacity(planned.len());

        for change in &planned {
            let apply_res: Result<()> = async {
                if let Some(content) = &change.new_content {
                    if let Some(parent) = change.abs_path.parent() {
                        fs::create_dir_all(parent).await?;
                    }
                    fs::write(&change.abs_path, content).await?;
                    let verb = if change.original_content.is_some() {
                        "updated"
                    } else {
                        "created"
                    };
                    summary.push(format!("{verb} {}", change.rel_path));
                } else {
                    fs::remove_file(&change.abs_path).await?;
                    summary.push(format!("deleted {}", change.rel_path));
                }
                Ok(())
            }
            .await;

            if let Err(err) = apply_res {
                // Roll back previously committed files in reverse order on partial I/O failure.
                for prev in committed.into_iter().rev() {
                    match &prev.original_content {
                        Some(old) => {
                            let _ = fs::write(&prev.abs_path, old).await;
                        }
                        None => {
                            let _ = fs::remove_file(&prev.abs_path).await;
                        }
                    }
                }
                return Ok(ToolOutput::err(format!(
                    "Patch commit failed on '{}' (rolled back prior writes): {err:#}",
                    change.rel_path
                )));
            }
            committed.push(change);
        }

        Ok(ToolOutput::ok(format!(
            "Applied atomic patch ({} file(s)):\n- {}",
            summary.len(),
            summary.join("\n- ")
        )))
    }
}
