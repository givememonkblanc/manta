use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use rustcode_core::OAuthToken;
use serde::{Deserialize, Serialize};

use crate::paths::AppPaths;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedCredentials {
    #[serde(default)]
    pub api_keys: HashMap<String, String>,
    #[serde(default)]
    pub oauth_tokens: HashMap<String, OAuthToken>,
}

impl SavedCredentials {
    pub fn get(&self, provider: &str) -> Option<&str> {
        self.api_keys
            .get(&provider.trim().to_ascii_lowercase())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn get_oauth(&self, provider: &str) -> Option<&OAuthToken> {
        self.oauth_tokens
            .get(&provider.trim().to_ascii_lowercase())
            .filter(|t| !t.access_token.trim().is_empty() || !t.refresh_token.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentModel {
    pub backend: String,
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiState {
    #[serde(default)]
    pub last_backend: Option<String>,
    #[serde(default)]
    pub last_provider: Option<String>,
    #[serde(default)]
    pub last_model: Option<String>,
    #[serde(default)]
    pub recent_models: Vec<RecentModel>,
}

fn write_json_atomic(path: &Path, payload: &str, private: bool) -> Result<()> {
    let parent = path
        .parent()
        .context("Target path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create '{}'", parent.display()))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));

    #[cfg(unix)]
    if private {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("Failed to create '{}'", tmp.display()))?;
        f.write_all(payload.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("Failed to commit '{}'", path.display()))?;
        return Ok(());
    }

    let _ = private;
    std::fs::write(&tmp, payload)
        .with_context(|| format!("Failed to write '{}'", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("Failed to commit '{}'", path.display()))?;
    Ok(())
}

pub fn load_saved_credentials(paths: &AppPaths) -> SavedCredentials {
    let path = paths.credentials_file();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return SavedCredentials::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_provider_api_key(paths: &AppPaths, provider: &str, api_key: &str) -> Result<()> {
    let key_name = provider.trim().to_ascii_lowercase();
    let trimmed = api_key.trim();
    anyhow::ensure!(!key_name.is_empty(), "Provider name cannot be empty");
    anyhow::ensure!(!trimmed.is_empty(), "API key cannot be empty");

    let mut creds = load_saved_credentials(paths);
    creds.api_keys.insert(key_name, trimmed.to_string());
    let payload = serde_json::to_string_pretty(&creds)?;
    write_json_atomic(&paths.credentials_file(), &payload, true)
}

pub fn save_oauth_token(paths: &AppPaths, provider: &str, token: OAuthToken) -> Result<()> {
    let key_name = provider.trim().to_ascii_lowercase();
    anyhow::ensure!(!key_name.is_empty(), "Provider name cannot be empty");
    anyhow::ensure!(
        !token.access_token.trim().is_empty() || !token.refresh_token.trim().is_empty(),
        "OAuth token cannot be empty"
    );

    let mut creds = load_saved_credentials(paths);
    creds.oauth_tokens.insert(key_name, token);
    let payload = serde_json::to_string_pretty(&creds)?;
    write_json_atomic(&paths.credentials_file(), &payload, true)
}

pub fn load_ui_state(paths: &AppPaths) -> UiState {
    let path = paths.ui_state_file();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return UiState::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn record_model_selection(
    paths: &AppPaths,
    backend: &str,
    provider: &str,
    model: &str,
) -> Result<()> {
    let mut state = load_ui_state(paths);
    let backend = backend.trim().to_ascii_lowercase();
    let provider = provider.trim().to_ascii_lowercase();
    let model = model.trim().to_string();

    state.last_backend = Some(backend.clone());
    if !provider.is_empty() {
        state.last_provider = Some(provider.clone());
    }
    if !model.is_empty() {
        state.last_model = Some(model.clone());
        let entry = RecentModel {
            backend,
            provider,
            model,
        };
        state.recent_models.retain(|r| r != &entry);
        state.recent_models.insert(0, entry);
        state.recent_models.truncate(5);
    }

    let payload = serde_json::to_string_pretty(&state)?;
    write_json_atomic(&paths.ui_state_file(), &payload, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_and_ui_state_roundtrip_and_dedup_mru() {
        let root = std::env::temp_dir().join(format!("manta-state-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        };

        save_provider_api_key(&paths, "OpenAI", "sk-test-123").unwrap();
        let creds = load_saved_credentials(&paths);
        assert_eq!(creds.get("openai"), Some("sk-test-123"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.credentials_file())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        for i in 0..7 {
            record_model_selection(&paths, "native", "openai", &format!("m-{i}")).unwrap();
        }
        record_model_selection(&paths, "codex", "codex", "gpt-5.4").unwrap();
        record_model_selection(&paths, "codex", "codex", "gpt-5.4").unwrap();

        let state = load_ui_state(&paths);
        assert_eq!(state.last_backend.as_deref(), Some("codex"));
        assert_eq!(state.last_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(state.recent_models.len(), 5);
        assert_eq!(state.recent_models[0].model, "gpt-5.4");
        assert_eq!(state.recent_models[1].model, "m-6");

        let _ = std::fs::remove_dir_all(root);
    }
}
