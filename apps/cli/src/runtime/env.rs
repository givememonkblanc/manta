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
        ProviderKind::ChatGpt => String::new(),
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
        ProviderKind::ChatGpt => non_empty_env("CHATGPT_BASE_URL")
            .unwrap_or_else(|| kind.default_base_url().to_string()),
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

pub async fn resume_latest_session(
    agent: &mut Agent,
    store: &dyn SessionStore,
    workspace: &str,
) -> Result<Option<String>> {
    let sessions = store.list_sessions(Some(workspace)).await?;
    let Some(latest) = sessions.first() else {
        return Ok(None);
    };
    resume_session_by_prefix(agent, store, workspace, &latest.id).await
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

pub const REMORA_BASE_URL: &str = "http://127.0.0.1:8343/v1";

pub fn is_remora_url(url: &str) -> bool {
    url.trim_end_matches('/') == REMORA_BASE_URL
}

pub fn remora_product_name() -> String {
    std::env::var("MANTA_REMORA_CLIENT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "manta".to_string())
}

/// Only a configured loopback Remora endpoint can receive a product credential.
/// The launcher supplies a product name, never a key or an arbitrary filename.
pub fn remora_key(config_dir: &Path, url: Option<&str>, product: &str) -> Result<Option<String>> {
    if url.map(|s| s.trim_end_matches('/')) != Some(REMORA_BASE_URL) {
        return Ok(None);
    }
    let dir = config_dir.with_file_name("remora");
    if !dir.join("router.json").is_file() {
        return Ok(None);
    }
    if !matches!(product, "manta" | "ide" | "fin") {
        bail!("Unknown Remora client");
    }
    let key = std::fs::read_to_string(dir.join(format!("{product}.key")))?;
    let key = key.trim();
    if key.len() < 24 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        bail!("Invalid Remora client credential");
    }
    Ok(Some(key.to_owned()))
}

#[cfg(test)]
mod resume_tests {
    use std::sync::Arc;

    use rustcode_core::{
        AgentConfig, AutoApproveHandler, ChatResponse, LlmProvider, Message, ProviderKind,
        TokenUsage, ToolContext, ToolDefinition, ToolRegistry,
    };
    use rustcode_storage::FileSessionStore;
    use tokio::sync::mpsc;

    use super::*;

    struct DummyProvider;

    #[async_trait::async_trait]
    impl LlmProvider for DummyProvider {
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAi
        }

        fn model(&self) -> &str {
            "dummy"
        }

        async fn stream_chat(
            &self,
            _system_prompt: &str,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            _delta_tx: mpsc::UnboundedSender<String>,
        ) -> Result<ChatResponse> {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            })
        }
    }

    #[tokio::test]
    async fn resume_latest_session_loads_most_recent_for_workspace() {
        let root = std::env::temp_dir().join(format!("manta-resume-latest-{}", uuid::Uuid::new_v4()));
        let store = FileSessionStore::new(root.clone());
        let ws = root.display().to_string();

        let mut agent = Agent::new(
            Arc::new(DummyProvider),
            Arc::new(ToolRegistry::new()),
            Arc::new(AutoApproveHandler),
            ToolContext::new(root.clone()),
            AgentConfig::default(),
        );

        assert!(
            resume_latest_session(&mut agent, &store, &ws)
                .await
                .unwrap()
                .is_none()
        );

        // Save older and newer sessions with explicit timestamps to avoid same-second ties.
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("older111.json"),
            serde_json::json!({
                "id": "older111",
                "workspace": ws,
                "title": "old task",
                "updated_at_epoch_secs": 100,
                "messages": [{"role": "user", "content": "old"}]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("newer222.json"),
            serde_json::json!({
                "id": "newer222",
                "workspace": ws,
                "title": "latest task",
                "updated_at_epoch_secs": 200,
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "hello"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("other333.json"),
            serde_json::json!({
                "id": "other333",
                "workspace": "/some/other/workspace",
                "title": "other ws",
                "updated_at_epoch_secs": 999,
                "messages": [{"role": "user", "content": "wrong ws"}]
            })
            .to_string(),
        )
        .unwrap();

        let msg = resume_latest_session(&mut agent, &store, &ws)
            .await
            .unwrap()
            .expect("should resume latest session");
        assert!(msg.contains("newer222"));
        assert_eq!(agent.session_id(), "newer222");
        assert_eq!(agent.history_len(), 2);

        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod remora_tests {
    use super::*;
    #[test]
    fn remora_is_endpoint_bound_and_missing_client_keys_fail_closed() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("remora");
        std::fs::create_dir_all(&dir).unwrap();
        let config = root.join("rustcode");
        let url = Some("http://127.0.0.1:8343/v1");
        assert!(remora_key(&config, url, "ide").unwrap().is_none());
        std::fs::write(dir.join("router.json"), "{}").unwrap();
        std::fs::write(dir.join("ide.key"), "x".repeat(32)).unwrap();
        assert_eq!(
            remora_key(&config, url, "ide").unwrap(),
            Some("x".repeat(32))
        );
        assert!(remora_key(&config, url, "fin").is_err());
        assert!(remora_key(&config, url, "operator").is_err());
        assert!(
            remora_key(&config, Some("https://example.org/v1"), "ide")
                .unwrap()
                .is_none()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
