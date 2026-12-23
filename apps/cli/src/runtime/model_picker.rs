use std::path::PathBuf;

use rustcode_core::{ProviderConfig, ProviderKind};
use rustcode_mcp::{ExternalAgentClient, ExternalBackendKind};
use rustcode_providers::catalog::{fallback_models, list_available_models, lookup_model};
use rustcode_storage::{AppPaths, load_saved_credentials, load_ui_state};
use rustcode_tui::{ModelPickerAction, ModelPickerItem};

use super::env::{REMORA_BASE_URL, is_remora_url, remora_key, remora_product_name, resolve_api_key};

pub fn command_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
    })
}

pub fn codex_is_logged_in() -> bool {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(h) = home
        && h.join(".codex").join("auth.json").is_file()
    {
        return true;
    }
    false
}

pub async fn agy_is_logged_in() -> bool {
    if !command_exists("agy") {
        return false;
    }
    let fut = tokio::process::Command::new("agy")
        .args(["login", "--status"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    tokio::time::timeout(std::time::Duration::from_millis(900), fut)
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|s| s.success())
}

pub fn auth_command_for(backend: &str) -> Option<(&'static str, Vec<String>)> {
    match backend.trim().to_ascii_lowercase().as_str() {
        "codex" => Some(("codex", vec!["login".to_string()])),
        "agy" => Some(("agy", vec!["login".to_string()])),
        _ => None,
    }
}

pub async fn remora_is_reachable() -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        tokio::net::TcpStream::connect("127.0.0.1:8343"),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

/// Builds a unified `/model` & `/login` picker across Remora, OpenAI (Codex OAuth),
/// Google (AGY OAuth), API-key providers (OpenAI / Anthropic / Gemini), and local Ollama.
pub async fn build_unified_model_picker(
    paths: &AppPaths,
    active_native: Option<&ProviderConfig>,
    active_external: Option<&ExternalAgentClient>,
    login_only: bool,
) -> Vec<ModelPickerItem> {
    let mut items = Vec::new();
    let saved_creds = load_saved_credentials(paths);
    let ui_state = load_ui_state(paths);

    let codex_installed = command_exists("codex");
    let codex_authed = codex_is_logged_in();
    let agy_installed = command_exists("agy");
    let agy_authed = active_external.is_some_and(|c| c.kind() == ExternalBackendKind::Agy)
        || (agy_installed && agy_is_logged_in().await);

    let active_ext_kind = active_external.map(|c| c.kind());
    let active_ext_model = match active_external {
        Some(c) => c.current_model().await,
        None => String::new(),
    };

    // 0. Recently used models pinned at the top (MRU)
    if !login_only {
        for recent in ui_state.recent_models.iter().take(3) {
            let (is_current, action, detail) = match recent.backend.as_str() {
                "codex" => (
                    active_ext_kind == Some(ExternalBackendKind::Codex)
                        && active_ext_model == recent.model,
                    ModelPickerAction::SelectBackend {
                        backend: "codex".into(),
                        model: recent.model.clone(),
                    },
                    "codex".to_string(),
                ),
                "agy" => (
                    active_ext_kind == Some(ExternalBackendKind::Agy)
                        && active_ext_model == recent.model,
                    ModelPickerAction::SelectBackend {
                        backend: "agy".into(),
                        model: recent.model.clone(),
                    },
                    "agy".to_string(),
                ),
                _ => (
                    active_native.is_some_and(|cfg| {
                        let active_p = if is_remora_url(&cfg.base_url) {
                            "remora"
                        } else {
                            cfg.kind.as_str()
                        };
                        active_p == recent.provider && cfg.model == recent.model
                    }),
                    ModelPickerAction::SelectNative {
                        provider: recent.provider.clone(),
                        model: recent.model.clone(),
                    },
                    recent.provider.clone(),
                ),
            };
            items.push(ModelPickerItem {
                id: recent.model.clone(),
                group: "★ Recent".into(),
                detail,
                is_current,
                action,
            });
        }
    }

    // 1. Remora (Manta's local routing gateway)
    if !login_only {
        let active_is_remora = active_native.is_some_and(|cfg| is_remora_url(&cfg.base_url));
        let remora_token = remora_key(
            &paths.config_dir,
            Some(REMORA_BASE_URL),
            &remora_product_name(),
        )
        .ok()
        .flatten();
        let remora_up = remora_is_reachable().await;

        if remora_up {
            let probe_cfg = ProviderConfig {
                kind: ProviderKind::OpenAi,
                model: active_native
                    .filter(|c| is_remora_url(&c.base_url))
                    .map(|c| c.model.clone())
                    .unwrap_or_else(|| "chat".to_string()),
                api_key: remora_token.clone().unwrap_or_default(),
                base_url: REMORA_BASE_URL.to_string(),
                max_tokens: 8192,
                prompt_caching: true,
            };
            let live = list_available_models(&probe_cfg).await;
            let mut remora_models: Vec<String> = if live.is_empty() {
                vec!["remora-gate".to_string()]
            } else {
                live
            };
            // Pin the canonical `remora-gate` alias first so Manta always offers a
            // single entry point governed entirely by Remora's console rules.
            remora_models.sort_by_key(|id| match id.as_str() {
                "remora-gate" => (0, id.clone()),
                s if s.ends_with("-auto") || s.starts_with("coding-") => (1, id.clone()),
                _ => (2, id.clone()),
            });
            for id in remora_models {
                let is_current =
                    active_is_remora && active_native.is_some_and(|cfg| cfg.model == id);
                let detail = if remora_token.is_none() {
                    "key missing".into()
                } else if id == "remora-gate" {
                    "auto · Remora console".into()
                } else if id.ends_with("-auto") || id.starts_with("coding-") {
                    "auto route".into()
                } else {
                    "gateway".into()
                };
                items.push(ModelPickerItem {
                    id: id.clone(),
                    group: "Remora".into(),
                    detail,
                    is_current,
                    action: ModelPickerAction::SelectNative {
                        provider: "remora".into(),
                        model: id,
                    },
                });
            }
        } else {
            let model = active_native
                .filter(|c| is_remora_url(&c.base_url))
                .map(|c| c.model.clone())
                .unwrap_or_else(|| "chat".to_string());
            let detail = if remora_token.is_some() {
                "127.0.0.1:8343 — offline".into()
            } else {
                "127.0.0.1:8343 — not configured".into()
            };
            items.push(ModelPickerItem {
                id: model.clone(),
                group: "Remora".into(),
                detail,
                is_current: active_is_remora,
                action: ModelPickerAction::SelectNative {
                    provider: "remora".into(),
                    model,
                },
            });
        }
    }

    // 2. OpenAI (Codex OAuth)
    if !login_only {
        if active_ext_kind == Some(ExternalBackendKind::Codex)
            && let Some(client) = active_external
        {
            let models = client.available_models().await;
            for m in models {
                items.push(ModelPickerItem {
                    is_current: m.id == active_ext_model,
                    group: "OpenAI (Codex)".into(),
                    detail: if m.name != m.id { m.name } else { String::new() },
                    action: ModelPickerAction::SelectBackend {
                        backend: "codex".into(),
                        model: m.id.clone(),
                    },
                    id: m.id,
                });
            }
        } else if codex_installed && codex_authed {
            items.push(ModelPickerItem {
                id: "Codex (default)".into(),
                group: "OpenAI (Codex)".into(),
                detail: String::new(),
                is_current: false,
                action: ModelPickerAction::SelectBackend {
                    backend: "codex".into(),
                    model: String::new(),
                },
            });
            for model in ["gpt-5.4", "gpt-5.3-codex", "o4-mini", "o3"] {
                items.push(ModelPickerItem {
                    id: model.into(),
                    group: "OpenAI (Codex)".into(),
                    detail: String::new(),
                    is_current: false,
                    action: ModelPickerAction::SelectBackend {
                        backend: "codex".into(),
                        model: model.into(),
                    },
                });
            }
        }
    }
    items.push(ModelPickerItem {
        id: "Sign in with OpenAI (Codex)".into(),
        group: "OpenAI (Codex)".into(),
        detail: if !codex_installed {
            "CLI not found".into()
        } else if codex_authed || active_ext_kind == Some(ExternalBackendKind::Codex) {
            "signed in".into()
        } else {
            "OAuth".into()
        },
        is_current: false,
        action: ModelPickerAction::LoginBackend {
            backend: "codex".into(),
        },
    });

    // 2. Google (AGY OAuth)
    if !login_only {
        if active_ext_kind == Some(ExternalBackendKind::Agy)
            && let Some(client) = active_external
        {
            let models = client.available_models().await;
            for m in models {
                items.push(ModelPickerItem {
                    is_current: m.id == active_ext_model,
                    group: "Google (AGY)".into(),
                    detail: if m.name != m.id { m.name } else { String::new() },
                    action: ModelPickerAction::SelectBackend {
                        backend: "agy".into(),
                        model: m.id.clone(),
                    },
                    id: m.id,
                });
            }
        } else if agy_installed && agy_authed {
            items.push(ModelPickerItem {
                id: "AGY (default)".into(),
                group: "Google (AGY)".into(),
                detail: String::new(),
                is_current: false,
                action: ModelPickerAction::SelectBackend {
                    backend: "agy".into(),
                    model: String::new(),
                },
            });
        }
    }
    items.push(ModelPickerItem {
        id: "Sign in with Google (AGY)".into(),
        group: "Google (AGY)".into(),
        detail: if !agy_installed {
            "CLI not found".into()
        } else if agy_authed {
            "signed in".into()
        } else {
            "OAuth".into()
        },
        is_current: false,
        action: ModelPickerAction::LoginBackend {
            backend: "agy".into(),
        },
    });

    // 3. API-key native providers (OpenAI API, Anthropic, Gemini)
    let mut key_actions = Vec::new();
    for (kind, group_label) in [
        (ProviderKind::OpenAi, "OpenAI API"),
        (ProviderKind::Anthropic, "Anthropic API"),
        (ProviderKind::Gemini, "Gemini API"),
    ] {
        let p_str = kind.as_str();
        let is_active_provider = active_native
            .is_some_and(|cfg| cfg.kind == kind && !is_remora_url(&cfg.base_url));
        let has_key = is_active_provider && !active_native.unwrap().api_key.is_empty()
            || !resolve_api_key(kind, saved_creds.get(p_str)).is_empty();

        if !login_only && (is_active_provider || has_key) {
            let models: Vec<String> = if let Some(cfg) = active_native
                && cfg.kind == kind
            {
                list_available_models(cfg).await
            } else {
                fallback_models(kind)
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            };
            for id in models {
                let detail = lookup_model(&id)
                    .map(|m| format!("{}k ctx", m.context_window / 1000))
                    .unwrap_or_default();
                let is_current = active_native.is_some_and(|cfg| {
                    cfg.kind == kind && !is_remora_url(&cfg.base_url) && cfg.model == id
                });
                items.push(ModelPickerItem {
                    id: id.clone(),
                    group: group_label.into(),
                    detail,
                    is_current,
                    action: ModelPickerAction::SelectNative {
                        provider: p_str.into(),
                        model: id,
                    },
                });
            }
            items.push(ModelPickerItem {
                id: format!("Update {group_label} key"),
                group: group_label.into(),
                detail: "configured".into(),
                is_current: false,
                action: ModelPickerAction::SetApiKey {
                    provider: p_str.into(),
                },
            });
        } else {
            key_actions.push(ModelPickerItem {
                id: format!("Set {group_label} key"),
                group: "API Keys".into(),
                detail: String::new(),
                is_current: false,
                action: ModelPickerAction::SetApiKey {
                    provider: p_str.into(),
                },
            });
        }
    }
    items.extend(key_actions);

    // 4. Local Ollama
    if !login_only {
        let ollama_models: Vec<String> = if let Some(cfg) = active_native
            && cfg.kind == ProviderKind::Ollama
        {
            list_available_models(cfg).await
        } else {
            fallback_models(ProviderKind::Ollama)
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        };
        for id in ollama_models {
            let is_current = active_native
                .is_some_and(|cfg| cfg.kind == ProviderKind::Ollama && cfg.model == id);
            items.push(ModelPickerItem {
                id: id.clone(),
                group: "Ollama (Local)".into(),
                detail: String::new(),
                is_current,
                action: ModelPickerAction::SelectNative {
                    provider: "ollama".into(),
                    model: id,
                },
            });
        }
    }

    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unified_picker_always_exposes_codex_agy_and_api_key_login_options() {
        let root = std::env::temp_dir().join(format!("manta-picker-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        };
        let items = build_unified_model_picker(&paths, None, None, true).await;
        assert!(items.iter().any(|i| i.action
            == ModelPickerAction::LoginBackend {
                backend: "codex".into()
            }));
        assert!(items.iter().any(|i| i.action
            == ModelPickerAction::LoginBackend {
                backend: "agy".into()
            }));
        assert!(items.iter().any(|i| i.action
            == ModelPickerAction::SetApiKey {
                provider: "openai".into()
            }));

        let full_items = build_unified_model_picker(&paths, None, None, false).await;
        assert!(full_items.iter().any(|i| i.group == "Remora"));
    }
}
