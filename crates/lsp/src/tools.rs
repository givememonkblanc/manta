use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use rustcode_core::{RiskLevel, Tool, ToolContext, ToolOutput, ToolRegistry};
use serde_json::{Value, json};

use crate::manager::LspManager;

/// Registers read-only LSP code intelligence tools (`lsp_definition`, `lsp_references`, `lsp_symbols`).
pub fn register_lsp_tools(registry: &mut ToolRegistry, manager: Arc<LspManager>) {
    registry.register(LspDefinitionTool(Arc::clone(&manager)));
    registry.register(LspReferencesTool(Arc::clone(&manager)));
    registry.register(LspSymbolsTool(manager));
}

fn resolve_file(ctx: &ToolContext, raw: &str) -> Result<PathBuf> {
    let canonical_root = ctx.workspace_root.canonicalize().with_context(|| {
        format!(
            "Workspace root '{}' cannot be resolved",
            ctx.workspace_root.display()
        )
    })?;
    let p = Path::new(raw);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        canonical_root.join(p)
    };
    let canonical = candidate
        .canonicalize()
        .with_context(|| format!("File '{raw}' does not exist or cannot be resolved"))?;
    if !canonical.starts_with(&canonical_root) {
        bail!(
            "Access denied: path '{}' escapes workspace root '{}'",
            raw,
            canonical_root.display()
        );
    }
    Ok(canonical)
}

fn parse_pos_u32(input: &Value, field: &str) -> std::result::Result<u32, String> {
    let Some(val) = input.get(field).and_then(|v| v.as_u64()) else {
        return Err(format!("Missing required integer parameter: {field}"));
    };
    if val == 0 || val > u32::MAX as u64 {
        return Err(format!(
            "Parameter '{field}' must be a 1-based positive integer"
        ));
    }
    Ok(val as u32)
}

struct LspDefinitionTool(Arc<LspManager>);

#[async_trait]
impl Tool for LspDefinitionTool {
    fn name(&self) -> &str {
        "lsp_definition"
    }

    fn description(&self) -> &str {
        "Jump to the exact symbol definition using the configured LSP server (1-based line and column)."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path." },
                "line": { "type": "integer", "description": "1-based line number." },
                "column": { "type": "integer", "description": "1-based column number." }
            },
            "required": ["path", "line", "column"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let line = match parse_pos_u32(&input, "line") {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let column = match parse_pos_u32(&input, "column") {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let abs = match resolve_file(ctx, path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };

        match self
            .0
            .goto_definition(&abs, &ctx.workspace_root, line, column)
            .await
        {
            Ok(locs) if locs.is_empty() => Ok(ToolOutput::ok("(no definition found)")),
            Ok(locs) => {
                let lines: Vec<String> = locs
                    .iter()
                    .map(|l| {
                        let rel = l.path.strip_prefix(&ctx.workspace_root).unwrap_or(&l.path);
                        format!("{}:{}:{}", rel.display(), l.line, l.column)
                    })
                    .collect();
                Ok(ToolOutput::ok(lines.join("\n")))
            }
            Err(e) => Ok(ToolOutput::err(format!("lsp_definition failed: {e:#}"))),
        }
    }
}

struct LspReferencesTool(Arc<LspManager>);

#[async_trait]
impl Tool for LspReferencesTool {
    fn name(&self) -> &str {
        "lsp_references"
    }

    fn description(&self) -> &str {
        "Find all semantic references to the symbol at (path, line, column) via the configured LSP server."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path." },
                "line": { "type": "integer", "description": "1-based line number." },
                "column": { "type": "integer", "description": "1-based column number." }
            },
            "required": ["path", "line", "column"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let line = match parse_pos_u32(&input, "line") {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let column = match parse_pos_u32(&input, "column") {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let abs = match resolve_file(ctx, path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };

        match self
            .0
            .find_references(&abs, &ctx.workspace_root, line, column)
            .await
        {
            Ok(locs) if locs.is_empty() => Ok(ToolOutput::ok("(no references found)")),
            Ok(locs) => {
                let total = locs.len();
                let mut lines: Vec<String> = locs
                    .iter()
                    .take(60)
                    .map(|l| {
                        let rel = l.path.strip_prefix(&ctx.workspace_root).unwrap_or(&l.path);
                        format!("{}:{}:{}", rel.display(), l.line, l.column)
                    })
                    .collect();
                if total > 60 {
                    lines.push(format!("... ({} more references)", total - 60));
                }
                Ok(ToolOutput::ok(lines.join("\n")))
            }
            Err(e) => Ok(ToolOutput::err(format!("lsp_references failed: {e:#}"))),
        }
    }
}

struct LspSymbolsTool(Arc<LspManager>);

#[async_trait]
impl Tool for LspSymbolsTool {
    fn name(&self) -> &str {
        "lsp_symbols"
    }

    fn description(&self) -> &str {
        "List top-level and nested symbols (structs, functions, methods, enums) in a file via the configured LSP server."
    }

    fn risk_level(&self) -> RiskLevel {
        RiskLevel::ReadOnly
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative file path." }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let Some(path_str) = input.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::err("Missing required parameter: path"));
        };
        let abs = match resolve_file(ctx, path_str) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e}"))),
        };

        match self.0.document_symbols(&abs, &ctx.workspace_root).await {
            Ok(syms) if syms.is_empty() => Ok(ToolOutput::ok("(no symbols found)")),
            Ok(syms) => {
                let lines: Vec<String> = syms
                    .iter()
                    .take(100)
                    .map(|s| match &s.container {
                        Some(c) => format!("L{:<4} [{}] {}::{}", s.line, s.kind, c, s.name),
                        None => format!("L{:<4} [{}] {}", s.line, s.kind, s.name),
                    })
                    .collect();
                Ok(ToolOutput::ok(lines.join("\n")))
            }
            Err(e) => Ok(ToolOutput::err(format!("lsp_symbols failed: {e:#}"))),
        }
    }
}
