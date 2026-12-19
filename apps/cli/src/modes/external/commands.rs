use rustcode_core::AgentMode;
use rustcode_mcp::{ExternalAgentClient, ExternalBackendKind};

use crate::runtime::commands::split_command_and_args;

pub enum SlashOutcome {
    Notice(String),
    ClearChat(String),
    Error(String),
    Exit,
}

pub async fn execute_backend_slash_command(
    raw: &str,
    client: &ExternalAgentClient,
) -> SlashOutcome {
    let (cmd, arg) = split_command_and_args(raw);
    let badge = client.provider_badge();
    match cmd.to_ascii_lowercase().as_str() {
        "exit" | "quit" | "q" => SlashOutcome::Exit,
        "help" | "h" => {
            let compact_line = if client.kind() == ExternalBackendKind::Codex {
                "- `/compact`           Compact conversation history on the Codex server\n"
            } else {
                ""
            };
            SlashOutcome::Notice(format!(
                "Commands ({badge} backend):\n\
                 - `/models`            List available models\n\
                 - `/model <id>`        Switch model live on the current session\n\
                 - `/mode [plan|build]` Toggle or set Plan / Build mode\n\
                 {compact_line}\
                 - `/clear`             Start a brand-new session\n\
                 - `/status`            Show backend, model, session ID, and token usage\n\
                 - `/exit`              Quit rustcode"
            ))
        }
        "models" => {
            let cur = client.current_model().await;
            let list = client.available_models().await;
            if list.is_empty() {
                SlashOutcome::Notice(format!(
                    "Current model: `{cur}` (no model catalog reported)"
                ))
            } else {
                let mut lines = vec![format!("Available `{}` models:", client.backend_label())];
                for m in list {
                    let marker = if m.id == cur { " *" } else { "" };
                    lines.push(format!("- `{}` — {}{marker}", m.id, m.name));
                }
                SlashOutcome::Notice(lines.join("\n"))
            }
        }
        "model" => {
            let target = arg.trim();
            if target.is_empty() {
                return SlashOutcome::Notice(format!(
                    "Current model: `{}`. Run `/models` to see available IDs.",
                    client.current_model().await
                ));
            }
            match client.set_model(target).await {
                Ok(()) => SlashOutcome::Notice(format!(
                    "Switched `{}` model to `{target}`.",
                    client.backend_label()
                )),
                Err(e) => SlashOutcome::Error(format!("Failed to switch model: {e:#}")),
            }
        }
        "mode" => {
            let next = match arg.trim().to_ascii_lowercase().as_str() {
                "" => client.mode().await.toggle(),
                "plan" => AgentMode::Plan,
                "build" | "auto" => AgentMode::Build,
                other => {
                    return SlashOutcome::Error(format!(
                        "Unknown mode '{other}'. Use `/mode plan` or `/mode build`."
                    ));
                }
            };
            match client.set_mode(next).await {
                Ok(()) => SlashOutcome::Notice(format!(
                    "Switched mode to **{}**.",
                    next.as_str().to_uppercase()
                )),
                Err(e) => SlashOutcome::Error(format!("Failed to set mode: {e:#}")),
            }
        }
        "compact" => match client.compact().await {
            Some(Ok(())) => SlashOutcome::Notice("Triggered Codex thread compaction.".to_string()),
            Some(Err(e)) => SlashOutcome::Error(format!("Compaction failed: {e:#}")),
            None => {
                SlashOutcome::Error(format!("`/compact` is managed automatically on `{badge}`."))
            }
        },
        "clear" | "new" => match client.start_new_session().await {
            Ok(sid) => SlashOutcome::ClearChat(format!(
                "Started fresh `{}` session `{sid}`.",
                client.backend_label()
            )),
            Err(e) => SlashOutcome::Error(format!("Failed to start new session: {e:#}")),
        },
        "status" => {
            let usage = client.total_usage().await;
            let sid = client.session_id().await;
            let model = client.current_model().await;
            let mode = client.mode().await;
            let ctx_used = client.estimated_ctx_tokens();
            let ctx_win = client.context_window();
            SlashOutcome::Notice(format!(
                "Backend: `{badge}` ({})\nModel: `{model}` | Mode: `{}`\nSession: `{sid}`\nContext: {ctx_used} / {ctx_win} tokens\nSession usage: {} in / {} out (cached: {})",
                client.backend_desc(),
                mode.as_str(),
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
            ))
        }
        other => SlashOutcome::Error(format!(
            "Command `/{other}` is not supported on `{badge}`. Type `/help` for available commands."
        )),
    }
}
