use std::path::PathBuf;

use rustcode_core::{ProviderConfig, ProviderKind};
use rustcode_mcp::{ExternalAgentClient, ExternalBackendKind};
use rustcode_providers::catalog::{fallback_models, list_available_models, lookup_model};
use rustcode_storage::{AppPaths, load_saved_credentials, load_ui_state};
use rustcode_tui::{ModelPickerAction, ModelPickerItem};

use super::env::{
    REMORA_BASE_URL, is_remora_url, remora_key, remora_product_name, resolve_api_key,
    resolve_base_url,
};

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

pub fn missing_cli_install_hint(backend: &str) -> String {
    match backend.trim().to_ascii_lowercase().as_str() {
        "codex" => {
            "Codex CLI (`codex`) is not installed.\n\
             - Tip: You do not need Codex CLI to use ChatGPT — run `/login chatgpt`.\n\
             - To install Codex CLI anyway: `npm install -g @openai/codex`."
                .to_string()
        }
        "agy" => {
            "Google Antigravity CLI (`agy`) is not installed or not on your `PATH`.\n\
             - Install `agy` and retry `/login agy`, or run `/login` to connect ChatGPT or a Gemini API key."
                .to_string()
        }
        other => format!(
            "`{other}` CLI is not installed on your `PATH`. Install it first or run `/login` to use ChatGPT or an API key."
        ),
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

pub async fn ollama_is_reachable(base_url: Option<&str>) -> bool {
    let base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_base_url(ProviderKind::Ollama, None));
    let authority = base
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or("127.0.0.1:11434");
    let host_port = if authority.contains(':') {
        authority.replace("localhost:", "127.0.0.1:")
    } else if base.starts_with("https://") {
        format!("{authority}:443")
    } else {
        format!("{authority}:11434")
    };
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        tokio::net::TcpStream::connect(host_port),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

pub fn native_provider_is_ready(cfg: &ProviderConfig, ollama_up: bool) -> bool {
    match cfg.kind {
        ProviderKind::Ollama => ollama_up,
        ProviderKind::ChatGpt => {
            cfg.oauth.as_ref().is_some_and(|t| {
                !t.access_token.trim().is_empty() || !t.refresh_token.trim().is_empty()
            }) || !cfg.api_key.trim().is_empty()
        }
        ProviderKind::OpenAi | ProviderKind::Anthropic | ProviderKind::Gemini => {
            !cfg.api_key.trim().is_empty()
        }
    }
}

/// Builds a unified `/model` & `/login` picker.
/// - In `/model` (`login_only == false`), ready-to-use models appear at the top and
///   unconfigured providers sit cleanly at the bottom under `Connect Provider`.
/// - In `/login` (`login_only == true`), only clean setup/sign-in actions are shown.
pub async fn build_unified_model_picker(
    paths: &AppPaths,
    active_native: Option<&ProviderConfig>,
    active_external: Option<&ExternalAgentClient>,
    login_only: bool,
) -> Vec<ModelPickerItem> {
    let mut ready_items = Vec::new();
    let mut setup_items = Vec::new();

    let saved_creds = load_saved_credentials(paths);
    let ui_state = load_ui_state(paths);

    let chatgpt_authed = saved_creds.get_oauth("chatgpt").is_some()
        || active_native.is_some_and(|cfg| {
            cfg.kind == ProviderKind::ChatGpt && native_provider_is_ready(cfg, false)
        });
    let codex_installed = command_exists("codex");
    let codex_authed = codex_is_logged_in();
    let agy_installed = command_exists("agy");
    let agy_authed = active_external.is_some_and(|c| c.kind() == ExternalBackendKind::Agy)
        || (agy_installed && agy_is_logged_in().await);
    let ollama_installed = command_exists("ollama");
    let ollama_up = ollama_is_reachable(
        active_native
            .filter(|c| c.kind == ProviderKind::Ollama)
            .map(|c| c.base_url.as_str()),
    )
    .await;

    let active_ext_kind = active_external.map(|c| c.kind());
    let active_ext_model = match active_external {
        Some(c) => c.current_model().await,
        None => String::new(),
    };

    // 0. Recently used models pinned at the very top (MRU)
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
            ready_items.push(ModelPickerItem {
                id: recent.model.clone(),
                group: "★ Recent".into(),
                detail,
                is_current,
                action,
            });
        }
    }

    // 1. Remora (live routed models first when running)
    {
        let active_is_remora = active_native.is_some_and(|cfg| is_remora_url(&cfg.base_url));
        let remora_token = remora_key(
            &paths.config_dir,
            Some(REMORA_BASE_URL),
            &remora_product_name(),
        )
        .ok()
        .flatten();
        let remora_up = remora_is_reachable().await;

        if !login_only && remora_up {
            let mut probe_cfg = ProviderConfig::new(
                ProviderKind::OpenAi,
                remora_token.clone().unwrap_or_default(),
            );
            probe_cfg.model = active_native
                .filter(|c| is_remora_url(&c.base_url))
                .map(|c| c.model.clone())
                .unwrap_or_else(|| "remora-gate".to_string());
            probe_cfg.base_url = REMORA_BASE_URL.to_string();
            let live = list_available_models(&probe_cfg).await;
            let mut remora_models: Vec<String> = if live.is_empty() {
                vec!["remora-gate".to_string()]
            } else {
                live.into_iter()
                    .filter(|id| {
                        // Hide internal test/alias clutter unless currently active.
                        let is_cur = active_is_remora
                            && active_native.is_some_and(|cfg| cfg.model == *id);
                        is_cur
                            || (!id.starts_with("smol-")
                                && !matches!(
                                    id.as_str(),
                                    "coding-gpt" | "coding-neon" | "text-auto"
                                ))
                    })
                    .collect()
            };
            remora_models.sort_by_key(|id| match id.as_str() {
                "remora-gate" => (0, id.clone()),
                "coding-auto" => (1, id.clone()),
                _ => (2, id.clone()),
            });
            for id in remora_models {
                let is_current =
                    active_is_remora && active_native.is_some_and(|cfg| cfg.model == id);
                let detail = if remora_token.is_none() {
                    "key missing".into()
                } else if id == "remora-gate" {
                    "auto · smart cost routing".into()
                } else if id.ends_with("-auto") {
                    "auto route".into()
                } else {
                    "via Remora".into()
                };
                ready_items.push(ModelPickerItem {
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
            let remora_installed =
                super::remora::find_remora_binary().is_some() || remora_token.is_some();
            let model = active_native
                .filter(|c| is_remora_url(&c.base_url))
                .map(|c| c.model.clone())
                .unwrap_or_else(|| "remora-gate".to_string());
            let (id, detail) = if remora_up {
                ("Remora (remora-gate)".into(), "running · smart cost routing".into())
            } else if remora_installed {
                ("Start Remora (remora-gate)".into(), "installed · auto-starts on select".into())
            } else {
                (
                    "Install Remora (-43% API bill)".into(),
                    "auto-downloads locally".into(),
                )
            };
            setup_items.push(ModelPickerItem {
                id,
                group: if login_only { "Remora" } else { "Connect Provider" }.into(),
                detail,
                is_current: active_is_remora,
                action: ModelPickerAction::SelectNative {
                    provider: "remora".into(),
                    model,
                },
            });
        }
    }

    // 2. Native ChatGPT sign-in (works standalone without Codex CLI)
    if !login_only && chatgpt_authed {
        for id in fallback_models(ProviderKind::ChatGpt) {
            let detail = lookup_model(id)
                .map(|m| format!("{}k ctx", m.context_window / 1000))
                .unwrap_or_default();
            let is_current = active_native
                .is_some_and(|cfg| cfg.kind == ProviderKind::ChatGpt && cfg.model == *id);
            ready_items.push(ModelPickerItem {
                id: (*id).to_string(),
                group: "ChatGPT".into(),
                detail,
                is_current,
                action: ModelPickerAction::SelectNative {
                    provider: "chatgpt".into(),
                    model: (*id).to_string(),
                },
            });
        }
    }
    setup_items.push(ModelPickerItem {
        id: "Sign in with ChatGPT".into(),
        group: if login_only { "ChatGPT" } else { "Connect Provider" }.into(),
        detail: if chatgpt_authed {
            "signed in".into()
        } else {
            "browser sign-in".into()
        },
        is_current: false,
        action: ModelPickerAction::LoginBackend {
            backend: "chatgpt".into(),
        },
    });

    // 3. API-key native providers (OpenAI, Anthropic, Gemini)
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
                ready_items.push(ModelPickerItem {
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
            setup_items.push(ModelPickerItem {
                id: format!("Update {group_label} key"),
                group: "Connect Provider".into(),
                detail: "configured".into(),
                is_current: false,
                action: ModelPickerAction::SetApiKey {
                    provider: p_str.into(),
                },
            });
        } else {
            setup_items.push(ModelPickerItem {
                id: format!(
                    "{} {group_label} key",
                    if has_key { "Update" } else { "Set" }
                ),
                group: if login_only { "API Keys" } else { "Connect Provider" }.into(),
                detail: if has_key {
                    "configured".into()
                } else {
                    "saved locally · syncs to Remora".into()
                },
                is_current: false,
                action: ModelPickerAction::SetApiKey {
                    provider: p_str.into(),
                },
            });
        }
    }

    // 4. Local Ollama (auto-detect installed & running)
    {
        if ollama_up {
            let probe_cfg = active_native
                .filter(|cfg| cfg.kind == ProviderKind::Ollama)
                .cloned()
                .unwrap_or_else(|| {
                    let mut cfg = ProviderConfig::new(ProviderKind::Ollama, String::new());
                    cfg.base_url = resolve_base_url(ProviderKind::Ollama, None);
                    cfg
                });
            let ollama_models = list_available_models(&probe_cfg).await;
            let show_count = if login_only { 2 } else { ollama_models.len() };
            for id in ollama_models.into_iter().take(show_count) {
                let is_current = active_native
                    .is_some_and(|cfg| cfg.kind == ProviderKind::Ollama && cfg.model == id);
                let target = if login_only { &mut setup_items } else { &mut ready_items };
                target.push(ModelPickerItem {
                    id: id.clone(),
                    group: "Ollama (Local)".into(),
                    detail: "running".into(),
                    is_current,
                    action: ModelPickerAction::SelectNative {
                        provider: "ollama".into(),
                        model: id,
                    },
                });
            }
        } else if ollama_installed || login_only {
            let default_model = ProviderKind::Ollama.default_model().to_string();
            let detail = if ollama_installed {
                "installed · start with `ollama serve`".into()
            } else {
                "local offline AI (optional)".into()
            };
            setup_items.push(ModelPickerItem {
                id: "Ollama (Local)".into(),
                group: if login_only { "Ollama (Local)" } else { "Connect Provider" }.into(),
                detail,
                is_current: false,
                action: ModelPickerAction::SelectNative {
                    provider: "ollama".into(),
                    model: default_model,
                },
            });
        }
    }

    // 5. External CLIs (only shown when actually installed so uninstalled CLIs never clutter the menu)
    if !login_only {
        if active_ext_kind == Some(ExternalBackendKind::Codex)
            && let Some(client) = active_external
        {
            for m in client.available_models().await {
                ready_items.push(ModelPickerItem {
                    is_current: m.id == active_ext_model,
                    group: "Codex CLI".into(),
                    detail: if m.name != m.id { m.name } else { String::new() },
                    action: ModelPickerAction::SelectBackend {
                        backend: "codex".into(),
                        model: m.id.clone(),
                    },
                    id: m.id,
                });
            }
        } else if codex_installed && codex_authed {
            for model in ["gpt-5.4", "gpt-5.3-codex", "o4-mini", "o3"] {
                ready_items.push(ModelPickerItem {
                    id: model.into(),
                    group: "Codex CLI".into(),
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
    if codex_installed {
        setup_items.push(ModelPickerItem {
            id: "Sign in with Codex CLI".into(),
            group: if login_only { "External CLIs" } else { "Connect Provider" }.into(),
            detail: if codex_authed || active_ext_kind == Some(ExternalBackendKind::Codex) {
                "signed in".into()
            } else {
                "CLI sign-in".into()
            },
            is_current: false,
            action: ModelPickerAction::LoginBackend {
                backend: "codex".into(),
            },
        });
    }

    if !login_only {
        if active_ext_kind == Some(ExternalBackendKind::Agy)
            && let Some(client) = active_external
        {
            for m in client.available_models().await {
                ready_items.push(ModelPickerItem {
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
            ready_items.push(ModelPickerItem {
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
    if agy_installed {
        setup_items.push(ModelPickerItem {
            id: "Sign in with Google (AGY)".into(),
            group: if login_only { "External CLIs" } else { "Connect Provider" }.into(),
            detail: if agy_authed {
                "signed in".into()
            } else {
                "CLI sign-in".into()
            },
            is_current: false,
            action: ModelPickerAction::LoginBackend {
                backend: "agy".into(),
            },
        });
    }

    ready_items.extend(setup_items);
    ready_items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unified_picker_exposes_native_chatgpt_and_api_keys_cleanly() {
        let root = std::env::temp_dir().join(format!("manta-picker-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        };
        let items = build_unified_model_picker(&paths, None, None, true).await;
        assert!(items.iter().any(|i| i.action
            == ModelPickerAction::LoginBackend {
                backend: "chatgpt".into()
            }));
        assert!(items.iter().any(|i| i.action
            == ModelPickerAction::SetApiKey {
                provider: "openai".into()
            }));
        assert!(items.iter().any(|i| i.action
            == ModelPickerAction::SetApiKey {
                provider: "gemini".into()
            }));

        let full_items = build_unified_model_picker(&paths, None, None, false).await;
        assert!(full_items.iter().any(|i| i.action
            == ModelPickerAction::LoginBackend {
                backend: "chatgpt".into()
            }));
    }

    #[test]
    fn native_provider_readiness_requires_reachable_ollama_or_credentials() {
        let ollama = ProviderConfig::new(ProviderKind::Ollama, "");
        assert!(!native_provider_is_ready(&ollama, false));
        assert!(native_provider_is_ready(&ollama, true));

        let openai_empty = ProviderConfig::new(ProviderKind::OpenAi, "");
        assert!(!native_provider_is_ready(&openai_empty, true));

        let openai_ok = ProviderConfig::new(ProviderKind::OpenAi, "sk-test");
        assert!(native_provider_is_ready(&openai_ok, false));

        let mut chatgpt = ProviderConfig::new(ProviderKind::ChatGpt, "");
        assert!(!native_provider_is_ready(&chatgpt, false));
        chatgpt.oauth = Some(rustcode_core::OAuthToken {
            access_token: "tok".into(),
            ..Default::default()
        });
        assert!(native_provider_is_ready(&chatgpt, false));
    }
}
