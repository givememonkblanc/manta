use std::path::Path;

use rustcode_core::{ProviderKind, RuntimeConfig};
use rustcode_storage::{AppPaths, FileSessionStore, load_saved_credentials, load_ui_state};
use rustcode_core::SessionStore;

use super::env::{REMORA_BASE_URL, remora_key, remora_product_name, resolve_api_key};
use super::model_picker::{agy_is_logged_in, codex_is_logged_in, command_exists, remora_is_reachable};

/// Builds a compact diagnostic summary for `manta doctor` and `/doctor`.
pub async fn run_doctor_report(
    paths: &AppPaths,
    runtime_cfg: &RuntimeConfig,
    workspace: &Path,
) -> String {
    let saved_creds = load_saved_credentials(paths);
    let ui_state = load_ui_state(paths);
    let ws_str = workspace.display().to_string();

    let codex_bin = command_exists("codex");
    let codex_auth = codex_is_logged_in();
    let agy_bin = command_exists("agy");
    let agy_auth = agy_is_logged_in().await;

    let key_status = |kind: ProviderKind| -> &'static str {
        if !resolve_api_key(kind, None).is_empty() {
            "env var"
        } else if saved_creds.get(kind.as_str()).is_some() {
            "saved (credentials.json)"
        } else {
            "not set"
        }
    };

    let remora_key_ok = remora_key(
        &paths.config_dir,
        Some(REMORA_BASE_URL),
        &remora_product_name(),
    )
    .ok()
    .flatten()
    .is_some();
    let remora_up = remora_is_reachable().await;

    // Web search backend availability (used by `web_search`).
    let env_set = |name: &str| {
        std::env::var(name)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    };
    let brave_ok = env_set("BRAVE_SEARCH_API_KEY");
    let tavily_ok = env_set("TAVILY_API_KEY");
    let searxng_ok = env_set("SEARXNG_BASE_URL");
    let custom_ok = env_set("RUSTCODE_SEARCH_API_URL");
    let web_search_status = if custom_ok {
        "custom API (RUSTCODE_SEARCH_API_URL)"
    } else if brave_ok {
        "Brave Search API"
    } else if tavily_ok {
        "Tavily API"
    } else if searxng_ok {
        "SearXNG (self-hosted)"
    } else {
        "DuckDuckGo (no API key; may be rate-limited / blocked)"
    };

    let ollama_installed = super::model_picker::command_exists("ollama");
    let ollama_ok = super::model_picker::ollama_is_reachable(None).await;
    let chatgpt_oauth = saved_creds.get_oauth("chatgpt").is_some();

    let session_store = FileSessionStore::new(paths.sessions_dir());
    let ws_sessions = session_store
        .list_sessions(Some(&ws_str))
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let all_sessions = session_store
        .list_sessions(None)
        .await
        .map(|v| v.len())
        .unwrap_or(0);

    let last_sel = match (
        ui_state.last_backend.as_deref(),
        ui_state.last_provider.as_deref(),
        ui_state.last_model.as_deref(),
    ) {
        (Some(b), Some(p), Some(m)) => format!("{b} / {p} / {m}"),
        (Some(b), _, Some(m)) => format!("{b} / {m}"),
        _ => "(none saved)".to_string(),
    };

    format!(
        "**Manta Doctor**\n\
         - Workspace: `{ws_str}` (sessions: {ws_sessions} here / {all_sessions} total)\n\
         - Last selected: `{last_sel}`\n\
         - ChatGPT (Native OAuth): {}\n\
         - OpenAI (Codex CLI): {} | auth: {}\n\
         - Google (AGY CLI): {}\n\
         - API keys: openai={} | anthropic={} | gemini={}\n\
         - Local: ollama={} | remora={}\n\
         - Web search: {}\n\
         - Config: `{}`{} (MCP: {}, LSP: {}, permissions: {})",
        if chatgpt_oauth { "signed in (no CLI needed)" } else { "not signed in (`/login chatgpt`)" },
        if codex_bin { "installed" } else { "not found" },
        if codex_auth { "signed in" } else { "not signed in" },
        if agy_bin {
            if agy_auth {
                "installed | auth: signed in"
            } else {
                "installed | auth: not signed in"
            }
        } else {
            "not found"
        },
        key_status(ProviderKind::OpenAi),
        key_status(ProviderKind::Anthropic),
        key_status(ProviderKind::Gemini),
        match (ollama_installed, ollama_ok) {
            (_, true) => "running (11434)",
            (true, false) => "installed (not running — run `ollama serve`)",
            (false, false) => "not installed",
        },
        match (remora_up, remora_key_ok) {
            (true, true) => "running (127.0.0.1:8343)",
            (true, false) => "running (missing manta.key)",
            (false, true) => "configured (not running)",
            (false, false) => "not configured",
        },
        web_search_status,
        paths.config_file().display(),
        config_file_note(&paths.config_file()),
        runtime_cfg.mcp_servers.len(),
        runtime_cfg.lsp_servers.len(),
        runtime_cfg.permissions.len(),
    )
}

/// Says so when the global config file is absent, so the path is not read as an existing file.
/// A missing file is normal: Manta runs on built-in defaults until the user creates one.
fn config_file_note(config_file: &Path) -> &'static str {
    if config_file.is_file() {
        ""
    } else {
        " — not created yet, using built-in defaults (optional; create it to add MCP/LSP servers or permission rules)"
    }
}

/// Copies text to the OS clipboard using native clipboard tools, falling back to OSC 52.
pub fn copy_to_clipboard(text: &str) -> Result<&'static str, String> {
    if text.trim().is_empty() {
        return Err("Nothing to copy yet.".to_string());
    }
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(target_os = "windows") {
        &[("clip", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };

    for (cmd, args) in candidates {
        if let Ok(mut child) = std::process::Command::new(cmd)
            .args(*args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take()
                && stdin.write_all(text.as_bytes()).is_ok()
            {
                drop(stdin);
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(cmd);
                }
            }
        }
    }

    if write_osc52_clipboard(text) {
        return Ok("osc52");
    }

    Err("No clipboard utility found (`wl-copy`, `xclip`, `xsel`, or `pbcopy`).".to_string())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn write_osc52_clipboard(text: &str) -> bool {
    use std::io::Write;
    let payload = format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()));
    if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
        return tty.write_all(payload.as_bytes()).is_ok() && tty.flush().is_ok();
    }
    false
}

/// Opens a URL in the user's default system browser (detached, non-blocking).
pub fn open_url_in_browser(url: &str) -> Result<&'static str, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("Only http:// or https:// URLs can be opened.".to_string());
    }
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("open", &[])]
    } else if cfg!(target_os = "windows") {
        &[("cmd", &["/C", "start", ""])]
    } else if std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::env::var_os("WSL_INTEROP").is_some()
    {
        &[
            ("wslview", &[]),
            ("explorer.exe", &[]),
            ("cmd.exe", &["/C", "start", ""]),
            ("xdg-open", &[]),
        ]
    } else if std::env::var("DISPLAY")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        || std::env::var("WAYLAND_DISPLAY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    {
        &[("xdg-open", &[]), ("wslview", &[])]
    } else {
        return Err("No GUI display detected (headless/SSH session)".to_string());
    };
    for (cmd, args) in candidates {
        if std::process::Command::new(cmd)
            .args(*args)
            .arg(trimmed)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok(cmd);
        }
    }
    Err("No browser opener found (`xdg-open`, `open`, or `wslview`).".to_string())
}

/// Formats a compact markdown summary of recent native turns for cross-backend handoff.
pub fn build_handoff_context(messages: &[rustcode_core::Message]) -> Option<String> {
    let relevant: Vec<String> = messages
        .iter()
        .filter(|m| matches!(m.role, rustcode_core::Role::User | rustcode_core::Role::Assistant))
        .filter(|m| !m.content.trim().is_empty())
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|m| {
            let label = match m.role {
                rustcode_core::Role::User => "User",
                _ => "Assistant",
            };
            let snippet: String = m.content.trim().chars().take(500).collect();
            format!("### {label}\n{snippet}")
        })
        .collect();
    if relevant.is_empty() {
        return None;
    }
    Some(format!(
        "Continue from the prior conversation context switched from another model:\n\n{}",
        relevant.join("\n\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_core::Message;

    #[test]
    fn doctor_flags_a_config_file_that_does_not_exist() {
        let dir = std::env::temp_dir().join(format!("manta-doctor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        let _ = std::fs::remove_file(&file);
        assert!(config_file_note(&file).contains("not created yet"));
        std::fs::write(&file, "").unwrap();
        assert_eq!(config_file_note(&file), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_context_keeps_recent_nonempty_turns_in_order() {
        assert!(build_handoff_context(&[]).is_none());
        let msgs = vec![
            Message::user("first question"),
            Message::assistant("first answer", vec![]),
            Message::user("second question"),
        ];
        let ctx = build_handoff_context(&msgs).unwrap();
        let p1 = ctx.find("first question").unwrap();
        let p2 = ctx.find("second question").unwrap();
        assert!(p1 < p2);
    }
}
