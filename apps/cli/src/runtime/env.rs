use std::path::Path;
use std::str::FromStr;

use anyhow::{Result, bail};
use rustcode_core::{Agent, ProviderConfig, ProviderKind, SessionStore};

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn resolve_api_key(kind: ProviderKind, override_key: Option<&str>) -> String {
    if let Some(k) = override_key.map(str::trim).filter(|s| !s.is_empty()) {
        return k.to_string();
    }
    match kind {
        ProviderKind::Anthropic => non_empty_env("ANTHROPIC_API_KEY").unwrap_or_default(),
        ProviderKind::Gemini => non_empty_env("GEMINI_API_KEY")
            .or_else(|| non_empty_env("GOOGLE_API_KEY"))
            .unwrap_or_default(),
        ProviderKind::OpenAi => non_empty_env("OPENAI_API_KEY")
            .or_else(|| non_empty_env("OPENROUTER_API_KEY"))
            .unwrap_or_default(),
        ProviderKind::Ollama => non_empty_env("OLLAMA_API_KEY").unwrap_or_default(),
    }
}

pub fn resolve_base_url(kind: ProviderKind, override_url: Option<&str>) -> String {
    if let Some(u) = override_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    match kind {
        ProviderKind::OpenAi => {
            if let Some(url) = non_empty_env("OPENAI_BASE_URL") {
                return url;
            }
            if non_empty_env("OPENAI_API_KEY").is_none()
                && non_empty_env("OPENROUTER_API_KEY").is_some()
            {
                return "https://openrouter.ai/api/v1".to_string();
            }
            kind.default_base_url().to_string()
        }
        ProviderKind::Anthropic => non_empty_env("ANTHROPIC_BASE_URL")
            .unwrap_or_else(|| kind.default_base_url().to_string()),
        ProviderKind::Gemini => {
            non_empty_env("GEMINI_BASE_URL").unwrap_or_else(|| kind.default_base_url().to_string())
        }
        ProviderKind::Ollama => {
            non_empty_env("OLLAMA_BASE_URL").unwrap_or_else(|| kind.default_base_url().to_string())
        }
    }
}

pub fn detect_provider_kind(explicit: Option<&str>) -> Result<ProviderKind> {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return ProviderKind::from_str(p);
    }
    if non_empty_env("ANTHROPIC_API_KEY").is_some() {
        Ok(ProviderKind::Anthropic)
    } else if non_empty_env("GEMINI_API_KEY").is_some() || non_empty_env("GOOGLE_API_KEY").is_some()
    {
        Ok(ProviderKind::Gemini)
    } else if non_empty_env("OPENAI_API_KEY").is_some()
        || non_empty_env("OPENROUTER_API_KEY").is_some()
    {
        Ok(ProviderKind::OpenAi)
    } else {
        Ok(ProviderKind::Ollama)
    }
}

pub fn build_provider_config(
    kind: ProviderKind,
    model_override: Option<&str>,
    api_key_override: Option<&str>,
    base_url_override: Option<&str>,
    prompt_caching: bool,
) -> ProviderConfig {
    let mut cfg = ProviderConfig::new(kind, resolve_api_key(kind, api_key_override));
    cfg.base_url = resolve_base_url(kind, base_url_override);
    cfg.prompt_caching = prompt_caching;
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        cfg.model = m.to_string();
    }
    cfg
}

pub fn detect_git_branch(workspace: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(workspace)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if branch.is_empty() {
        None
    } else {
        Some(branch)
    }
}

pub async fn resume_session_by_prefix(
    agent: &mut Agent,
    store: &dyn SessionStore,
    workspace: &str,
    prefix: &str,
) -> Result<Option<String>> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Ok(None);
    }
    let sessions = store.list_sessions(Some(workspace)).await?;
    let exact = sessions.iter().find(|s| s.id == prefix).cloned();
    let summary = if let Some(s) = exact {
        s
    } else {
        let matches: Vec<_> = sessions
            .into_iter()
            .filter(|s| s.id.starts_with(prefix))
            .collect();
        match matches.len() {
            0 => return Ok(None),
            1 => matches.into_iter().next().unwrap(),
            n => {
                let ids: Vec<String> = matches.into_iter().take(5).map(|s| s.id).collect();
                bail!(
                    "Ambiguous session prefix '{prefix}' matched {n} sessions ({}). Specify a longer prefix.",
                    ids.join(", ")
                );
            }
        }
    };

    if let Some(messages) = store.load_session(&summary.id).await? {
        agent.set_session_id(summary.id.clone());
        agent.set_history(messages);
        return Ok(Some(format!(
            "Resumed session {} ({} messages): {}",
            summary.id, summary.message_count, summary.title
        )));
    }
    Ok(None)
}
