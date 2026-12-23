use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rustcode_core::{PermissionAction, RuntimeConfig};

use crate::paths::AppPaths;

/// Checks whether the user has explicitly trusted project-level executable config
/// (hooks, MCP/LSP servers, sandbox, base URL, API key, allow rules) for `workspace_root`.
pub fn is_workspace_trusted(paths: &AppPaths, workspace_root: &Path) -> bool {
    if std::env::var("RUSTCODE_TRUST_PROJECT_CONFIG")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
    {
        return true;
    }

    let trust_file = paths.data_dir.join("trusted_workspaces.json");
    let Ok(raw) = std::fs::read_to_string(&trust_file) else {
        return false;
    };
    let Ok(entries) = serde_json::from_str::<Vec<PathBuf>>(&raw) else {
        return false;
    };
    let canonical_ws = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    entries.into_iter().any(|entry| {
        let canonical_entry = entry.canonicalize().unwrap_or(entry);
        canonical_ws == canonical_entry
    })
}

fn sanitize_untrusted_project_config(mut cfg: RuntimeConfig) -> RuntimeConfig {
    cfg.default_backend = None;
    cfg.sandbox = None;
    cfg.budget = None;
    cfg.default_base_url = None;
    cfg.default_api_key = None;
    cfg.mcp_servers.clear();
    cfg.lsp_servers.clear();
    cfg.hooks.clear();
    cfg.permissions
        .retain(|rule| rule.action != PermissionAction::Allow);
    cfg
}

/// Loads global (`~/.config/manta/config.toml`) and project (`<repo>/.manta/config.toml`,
/// with fallback to legacy `.rustcode/config.toml`) configuration files, merging project overrides
/// on top of global settings.
/// Security-sensitive project fields are stripped unless the workspace is explicitly trusted.
pub fn load_runtime_config(paths: &AppPaths, workspace_root: &Path) -> Result<RuntimeConfig> {
    let global = read_config(&paths.config_file())?.unwrap_or_default();
    let project = match read_config(&workspace_root.join(".manta/config.toml"))? {
        Some(cfg) => Some(cfg),
        None => read_config(&workspace_root.join(".rustcode/config.toml"))?,
    };
    let Some(project) = project else {
        return Ok(global);
    };
    Ok(
        global.merge(if is_workspace_trusted(paths, workspace_root) {
            project
        } else {
            sanitize_untrusted_project_config(project)
        }),
    )
}

fn read_config(path: &Path) -> Result<Option<RuntimeConfig>> {
    let raw = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("Failed to read '{}'", path.display()))?,
    };
    Ok(Some(toml::from_str(&raw).with_context(|| {
        format!("Failed to parse TOML in '{}'", path.display())
    })?))
}

/// Appends a permanent `allow` rule for `tool_name` to `~/.config/rustcode/config.toml`
/// unless an identical unconditional allow rule is already present.
pub fn save_global_allow_rule(paths: &AppPaths, tool_name: &str) -> Result<bool> {
    let tool = tool_name.trim();
    anyhow::ensure!(!tool.is_empty(), "Tool name cannot be empty");
    let path = paths.config_file();
    if let Some(existing) = read_config(&path)?
        && existing.permissions.iter().any(|r| {
            r.tool == tool && r.pattern.is_none() && r.action == PermissionAction::Allow
        })
    {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create '{}'", parent.display()))?;
    }
    let mut content = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("Failed to read '{}'", path.display())),
    };
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    let escaped = tool.replace('\\', "\\\\").replace('"', "\\\"");
    content.push_str(&format!(
        "\n[[permissions]]\ntool = \"{escaped}\"\naction = \"allow\"\n"
    ));
    std::fs::write(&path, content)
        .with_context(|| format!("Failed to write '{}'", path.display()))?;
    Ok(true)
}

/// Loads optional global user instructions from `~/.config/rustcode/RUSTCODE.md`.
pub fn load_global_instructions(paths: &AppPaths) -> String {
    let file = paths.global_instructions_file();
    if !file.is_file() {
        return String::new();
    }
    match std::fs::read_to_string(&file) {
        Ok(text) if !text.trim().is_empty() => format!(
            "# Global User Instructions ({})\n{}",
            file.display(),
            text.trim()
        ),
        _ => String::new(),
    }
}
