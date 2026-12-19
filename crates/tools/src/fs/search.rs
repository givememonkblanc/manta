use anyhow::Result;
use async_trait::async_trait;
use globset::Glob;
use ignore::WalkBuilder;
use regex::Regex;
use rustcode_core::{Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};

use crate::fs::resolve_safe_path;

const MAX_GLOB_RESULTS: usize = 200;
const MAX_GREP_FILE_BYTES: u64 = 4 * 1024 * 1024;

pub struct GlobFilesTool;

#[async_trait]
impl Tool for GlobFilesTool {
    fn name(&self) -> &str {
        "glob_files"
    }

    fn description(&self) -> &str {
        "Find files matching a glob pattern (e.g. '**/*.rs', 'src/*.ts'), respecting .gitignore."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern such as '**/*.rs' or 'Cargo.toml'."
                },
                "path": {
                    "type": "string",
                    "description": "Optional base directory relative to workspace root (defaults to '.')."
                }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(pattern) = input.get("pattern").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: pattern"));
        };
        let base_rel = input.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let base_dir = match resolve_safe_path(&ctx.workspace_root, base_rel) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };
        let matcher = match Glob::new(pattern) {
            Ok(g) => g.compile_matcher(),
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "Invalid glob pattern '{pattern}': {e}"
                )));
            }
        };

        let (matches, truncated) = tokio::task::spawn_blocking(move || -> (Vec<String>, bool) {
            let mut results = Vec::new();
            let mut hit_cap = false;
            let walker = WalkBuilder::new(&base_dir)
                .hidden(false)
                .filter_entry(|e| e.file_name() != ".git" && e.file_name() != "target")
                .build();

            for entry in walker.flatten() {
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                let rel = entry.path().strip_prefix(&base_dir).unwrap_or(entry.path());
                if matcher.is_match(rel) {
                    if results.len() >= MAX_GLOB_RESULTS {
                        hit_cap = true;
                        break;
                    }
                    results.push(rel.display().to_string());
                }
            }
            results.sort();
            (results, hit_cap)
        })
        .await?;

        if matches.is_empty() {
            Ok(ToolOutput::ok(format!(
                "No files matched pattern '{pattern}'."
            )))
        } else {
            let mut out = matches.join("\n");
            if truncated {
                out.push_str(&format!("\n... (truncated at {MAX_GLOB_RESULTS} files)"));
            }
            Ok(ToolOutput::ok(out))
        }
    }
}

pub struct GrepSearchTool;

#[async_trait]
impl Tool for GrepSearchTool {
    fn name(&self) -> &str {
        "grep_search"
    }

    fn description(&self) -> &str {
        "Search text/regex across files in the workspace (respecting .gitignore). Returns matching file:line: content."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Regex or plain text pattern to search for."
                },
                "path": {
                    "type": "string",
                    "description": "Optional directory or file path relative to workspace root (defaults to '.')."
                },
                "file_glob": {
                    "type": "string",
                    "description": "Optional glob to filter filenames (e.g. '*.rs')."
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(query) = input.get("query").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: query"));
        };
        let base_rel = input.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let base_dir = match resolve_safe_path(&ctx.workspace_root, base_rel) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };
        let regex = match Regex::new(query) {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("Invalid regex '{query}': {e}"))),
        };
        let file_matcher = match input.get("file_glob").and_then(|v| v.as_str()) {
            Some(g) => match Glob::new(g) {
                Ok(glob) => Some(glob.compile_matcher()),
                Err(e) => return Ok(ToolOutput::err(format!("Invalid file_glob '{g}': {e}"))),
            },
            None => None,
        };

        let root_for_strip = ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_root.clone());

        let results = tokio::task::spawn_blocking(move || -> Vec<String> {
            let mut hits = Vec::new();
            let walker = WalkBuilder::new(&base_dir)
                .hidden(false)
                .filter_entry(|e| e.file_name() != ".git" && e.file_name() != "target")
                .build();

            for entry in walker.flatten() {
                if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                let rel_path = entry
                    .path()
                    .strip_prefix(&root_for_strip)
                    .unwrap_or(entry.path());
                if let Some(m) = &file_matcher {
                    let name = entry.file_name();
                    if !m.is_match(name) && !m.is_match(rel_path) {
                        continue;
                    }
                }
                if entry
                    .metadata()
                    .map(|meta| meta.len() > MAX_GREP_FILE_BYTES)
                    .unwrap_or(true)
                {
                    continue;
                }

                let Ok(content) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                let display_path = rel_path.display().to_string();

                for (idx, line) in content.lines().enumerate() {
                    if regex.is_match(line) {
                        hits.push(format!("{}:{}: {}", display_path, idx + 1, line.trim()));
                        if hits.len() >= 100 {
                            hits.push("... (truncated at 100 matches)".to_string());
                            return hits;
                        }
                    }
                }
            }
            hits
        })
        .await?;

        if results.is_empty() {
            Ok(ToolOutput::ok(format!("No matches for '{query}'.")))
        } else {
            Ok(ToolOutput::ok(results.join("\n")))
        }
    }
}
