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
    cfg.default_base_url = None;
    cfg.default_api_key = None;
    cfg.mcp_servers.clear();
    cfg.lsp_servers.clear();
    cfg.hooks.clear();
    cfg.permissions
        .retain(|rule| rule.action != PermissionAction::Allow);
    cfg
}

/// Loads global (`~/.config/rustcode/config.toml`) and project (`<repo>/.rustcode/config.toml`)
/// configuration files, merging project overrides on top of global settings.
/// Security-sensitive project fields are stripped unless the workspace is explicitly trusted.
pub fn load_runtime_config(paths: &AppPaths, workspace_root: &Path) -> Result<RuntimeConfig> {
    let mut cfg = RuntimeConfig::default();

    let global_file = paths.config_file();
    if global_file.is_file() {
        let raw = std::fs::read_to_string(&global_file)
            .with_context(|| format!("Failed to read '{}'", global_file.display()))?;
        let global_cfg: RuntimeConfig = toml::from_str(&raw)
            .with_context(|| format!("Failed to parse TOML in '{}'", global_file.display()))?;
        cfg = cfg.merge(global_cfg);
    }

    let project_file = workspace_root.join(".rustcode").join("config.toml");
    if project_file.is_file() {
        let raw = std::fs::read_to_string(&project_file)
            .with_context(|| format!("Failed to read '{}'", project_file.display()))?;
        let mut project_cfg: RuntimeConfig = toml::from_str(&raw)
            .with_context(|| format!("Failed to parse TOML in '{}'", project_file.display()))?;
        if !is_workspace_trusted(paths, workspace_root) {
            project_cfg = sanitize_untrusted_project_config(project_cfg);
        }
        cfg = cfg.merge(project_cfg);
    }

    Ok(cfg)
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
