use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use rustcode_core::{
    Agent, PermissionRule, ProviderConfig, ProviderKind, SessionStore, SharedProvider,
    estimate_messages_tokens,
};
use rustcode_providers::{catalog::estimate_usage_cost_usd, create_provider};
use rustcode_storage::{CustomCommand, SkillSummary};

use super::env::{build_provider_config, resume_session_by_prefix};

/// Unified outcome of a slash command, rendered identically in both TUI and REPL modes.
pub enum CommandOutcome {
    Message(String),
    MessageWithRestoreInput {
        message: String,
        restore_input: String,
    },
    Error(String),
    ClearChat(String),
    Compact,
    RunPrompt {
        label: String,
        prompt: String,
    },
    Exit,
}

pub struct CommandContext<'a> {
    pub agent: &'a mut Agent,
    pub provider_cfg: &'a mut ProviderConfig,
    pub shared_provider: &'a SharedProvider,
    pub session_store: &'a dyn SessionStore,
    pub workspace_str: &'a str,
    pub active_rules: &'a [PermissionRule],
    pub custom_commands: &'a HashMap<String, CustomCommand>,
    pub skills: &'a [SkillSummary],
}

pub fn split_command_and_args(raw: &str) -> (&str, &str) {
    let trimmed = raw.trim();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    }
}

/// Single shared slash-command executor used by both TUI and REPL frontends.
pub async fn execute_slash_command(raw_cmd: &str, ctx: &mut CommandContext<'_>) -> CommandOutcome {
    let (cmd_name, rest_args) = split_command_and_args(raw_cmd);
    let lower = cmd_name.to_ascii_lowercase();

    // Custom `.rustcode/commands/<name>.md` commands take precedence if matched.
    if let Some(custom) = ctx.custom_commands.get(&lower) {
        return CommandOutcome::RunPrompt {
            label: format!("/{}", custom.name),
            prompt: custom.expand(rest_args),
        };
    }

    let args: Vec<&str> = rest_args.split_whitespace().collect();

    match lower.as_str() {
        "exit" | "quit" | "q" => CommandOutcome::Exit,
        "help" | "h" => CommandOutcome::Message(
            "Commands: `/mode`, `/undo`, `/redo`, `/compact`, `/fork`, `/sessions [query]`, `/resume <id>`, `/memory [clear]`, `/model <name>`, \
             `/provider <kind> [model]`, `/auto`, `/permissions`, `/skills`, `/commands`, `/status`, `/clear`, `/exit`\n\
             TUI keys: `Tab` (Plan/Build), `Ctrl+R` (session picker), `Alt+Enter` (newline), `Ctrl+O` (expand tools), `Ctrl+B` (sidebar), `PgUp/PgDn` (scroll), `Esc/Ctrl+C` (cancel), `Ctrl+Q` (quit)"
                .to_string(),
        ),
        "fork" => {
            let old_id = ctx.agent.session_id().to_string();
            let new_id = ctx.agent.fork_session().await;
            CommandOutcome::Message(format!(
                "Forked session `{old_id}` -> **`{new_id}`** ({} messages copied).",
                ctx.agent.history_len()
            ))
        }
        "clear" => {
            ctx.agent.clear_history();
            CommandOutcome::ClearChat(format!(
                "Started fresh session `{}`.",
                ctx.agent.session_id()
            ))
        }
        "mode" => {
            let next = ctx.agent.mode().toggle();
            ctx.agent.set_mode(next);
            CommandOutcome::Message(format!(
                "Switched mode to **{}**.",
                next.as_str().to_uppercase()
            ))
        }
        "auto" => {
            let next = !ctx.agent.auto_approve();
            ctx.agent.set_auto_approve(next);
            CommandOutcome::Message(format!(
                "Auto-approve is now **{}**.",
                if next { "ON" } else { "OFF" }
            ))
        }
        "compact" => CommandOutcome::Compact,
        "undo" => match ctx.agent.undo_last_turn().await {
            Ok(None) => CommandOutcome::Message("No turns left to undo.".into()),
            Ok(Some(outcome)) => {
                let mut msg = format!(
                    "Reverted last turn ({} message(s) rolled back; prompt was: `{}`).",
                    outcome.reverted_messages, outcome.reverted_prompt
                );
                if !outcome.restored_files.is_empty() {
                    let list: Vec<String> = outcome
                        .restored_files
                        .iter()
                        .map(|p| format!("- `{}`", p.display()))
                        .collect();
                    msg.push_str(&format!(
                        "\nRestored {} file(s):\n{}",
                        outcome.restored_files.len(),
                        list.join("\n")
                    ));
                }
                CommandOutcome::MessageWithRestoreInput {
                    message: msg,
                    restore_input: outcome.reverted_prompt,
                }
            }
            Err(e) => CommandOutcome::Error(format!("{e:#}")),
        },
        "redo" => match ctx.agent.redo_last_turn().await {
            Some(count) => CommandOutcome::Message(format!(
                "Re-applied undone turn ({count} conversation message(s) restored; note: on-disk file edits reverted by `/undo` are not re-applied)."
            )),
            None => CommandOutcome::Message("Nothing to redo.".into()),
        },
        "sessions" => match ctx.session_store.list_sessions(Some(ctx.workspace_str)).await {
            Ok(list) => {
                let query = rest_args.to_ascii_lowercase();
                let filtered: Vec<_> = list
                    .into_iter()
                    .filter(|s| {
                        query.is_empty()
                            || s.id.to_ascii_lowercase().contains(&query)
                            || s.title.to_ascii_lowercase().contains(&query)
                    })
                    .collect();

                if filtered.is_empty() {
                    let msg = if query.is_empty() {
                        "No saved sessions for this workspace yet.".to_string()
                    } else {
                        format!("No saved sessions matching `{rest_args}`.")
                    };
                    CommandOutcome::Message(msg)
                } else {
                    let lines: Vec<String> = filtered
                        .iter()
                        .take(15)
                        .map(|s| {
                            let mark = if s.id == ctx.agent.session_id() { "*" } else { " " };
                            format!(
                                "{} `{}` ({} msgs) — {}",
                                mark, s.id, s.message_count, s.title
                            )
                        })
                        .collect();
                    CommandOutcome::Message(format!(
                        "**Saved sessions:**\n{}\nUse `/resume <id>` to switch.",
                        lines.join("\n")
                    ))
                }
            }
            Err(e) => CommandOutcome::Error(format!("{e:#}")),
        },
        "resume" => {
            let Some(prefix) = args.first() else {
                return CommandOutcome::Message("Usage: `/resume <session_id_prefix>`".into());
            };
            match resume_session_by_prefix(ctx.agent, ctx.session_store, ctx.workspace_str, prefix)
                .await
            {
                Ok(Some(msg)) => CommandOutcome::Message(msg),
                Ok(None) => CommandOutcome::Message(format!("No session matching `{prefix}`.")),
                Err(e) => CommandOutcome::Error(format!("{e:#}")),
            }
        }
        "model" => {
            if let Some(new_model) = args.first() {
                ctx.provider_cfg.model = (*new_model).to_string();
                let next_provider = create_provider(ctx.provider_cfg.clone());
                *ctx.shared_provider
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = Arc::clone(&next_provider);
                ctx.agent.set_provider(next_provider);
                CommandOutcome::Message(format!(
                    "Switched model to `{}` ({}).",
                    ctx.provider_cfg.model,
                    ctx.provider_cfg.kind.as_str()
                ))
            } else {
                CommandOutcome::Message(format!(
                    "Current model: `{}` ({})",
                    ctx.provider_cfg.model,
                    ctx.provider_cfg.kind.as_str()
                ))
            }
        }
        "provider" => {
            let Some(kind_str) = args.first() else {
                return CommandOutcome::Message(format!(
                    "Current provider: **{}** (`{}`)",
                    ctx.provider_cfg.kind.as_str(),
                    ctx.provider_cfg.base_url
                ));
            };
            match ProviderKind::from_str(kind_str) {
                Ok(new_kind) => {
                    let new_model = args.get(1).copied();
                    *ctx.provider_cfg = build_provider_config(
                        new_kind,
                        new_model,
                        None,
                        None,
                        ctx.provider_cfg.prompt_caching,
                    );
                    let next_provider = create_provider(ctx.provider_cfg.clone());
                    *ctx.shared_provider
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = Arc::clone(&next_provider);
                    ctx.agent.set_provider(next_provider);
                    CommandOutcome::Message(format!(
                        "Switched provider to **{}** / `{}`.",
                        ctx.provider_cfg.kind.as_str(),
                        ctx.provider_cfg.model
                    ))
                }
                Err(e) => CommandOutcome::Error(format!("{e}")),
            }
        }
        "memory" => {
            let mem_path = ctx.agent.workspace_root().join(".rustcode").join("memory.md");
            if args.first().copied() == Some("clear") {
                match std::fs::remove_file(&mem_path) {
                    Ok(()) => CommandOutcome::Message("Cleared `.rustcode/memory.md`.".into()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        CommandOutcome::Message("No `.rustcode/memory.md` file to clear.".into())
                    }
                    Err(e) => CommandOutcome::Error(format!(
                        "Failed to clear `.rustcode/memory.md`: {e}"
                    )),
                }
            } else {
                match std::fs::read_to_string(&mem_path) {
                    Ok(text) if !text.trim().is_empty() => CommandOutcome::Message(format!(
                        "**Project Memory (`{}`):**\n{}",
                        mem_path.display(),
                        text.trim()
                    )),
                    _ => CommandOutcome::Message(
                        "No project memory saved yet. Ask rustcode to remember facts with `memory_write`, or edit `.rustcode/memory.md`."
                            .into(),
                    ),
                }
            }
        }
        "permissions" => {
            if ctx.active_rules.is_empty() {
                CommandOutcome::Message(
                    "No custom permission rules loaded (configure `[[permissions]]` in `config.toml`)."
                        .into(),
                )
            } else {
                let lines: Vec<String> = ctx
                    .active_rules
                    .iter()
                    .map(|r| {
                        format!(
                            "- `[{:?}]` tool=`{}` pattern=`{}`",
                            r.action,
                            r.tool,
                            r.pattern.as_deref().unwrap_or("*")
                        )
                    })
                    .collect();
                CommandOutcome::Message(format!(
                    "**Active permission rules:**\n{}",
                    lines.join("\n")
                ))
            }
        }
        "skills" => {
            if ctx.skills.is_empty() {
                CommandOutcome::Message(
                    "No skills found. Add `SKILL.md` under `.rustcode/skills/<name>/` or `~/.config/rustcode/skills/<name>/`."
                        .into(),
                )
            } else {
                let lines: Vec<String> = ctx
                    .skills
                    .iter()
                    .map(|s| {
                        format!(
                            "- **{}**: {} (`{}`)",
                            s.name,
                            s.description,
                            s.skill_file.display()
                        )
                    })
                    .collect();
                CommandOutcome::Message(format!("**Loaded skills:**\n{}", lines.join("\n")))
            }
        }
        "commands" => {
            if ctx.custom_commands.is_empty() {
                CommandOutcome::Message(
                    "No custom commands found. Add `*.md` under `.rustcode/commands/` or `~/.config/rustcode/commands/`."
                        .into(),
                )
            } else {
                let mut names: Vec<&String> = ctx.custom_commands.keys().collect();
                names.sort();
                let lines: Vec<String> = names
                    .into_iter()
                    .map(|n| format!("- `/{n}` ({})", ctx.custom_commands[n].source_path.display()))
                    .collect();
                CommandOutcome::Message(format!("**Custom commands:**\n{}", lines.join("\n")))
            }
        }
        "status" => {
            let u = ctx.agent.session_usage();
            let est = estimate_messages_tokens(ctx.agent.history());
            let cost_str = estimate_usage_cost_usd(&ctx.provider_cfg.model, u)
                .map(|c| format!(" (~${c:.4})"))
                .unwrap_or_default();
            CommandOutcome::Message(format!(
                "**Session `{}`** | mode: `{}` | model: `{}/{}` | auto: `{}` | msgs: {} (~{} tok) | usage: {} in / {} out (cached: {}){} | checkpoints: {}",
                ctx.agent.session_id(),
                ctx.agent.mode().as_str(),
                ctx.provider_cfg.kind.as_str(),
                ctx.provider_cfg.model,
                ctx.agent.auto_approve(),
                ctx.agent.history_len(),
                est,
                u.input_tokens,
                u.output_tokens,
                u.cache_read_tokens,
                cost_str,
                ctx.agent.checkpoint_count()
            ))
        }
        other => CommandOutcome::Message(format!("Unknown command `/{other}`. Type `/help`.")),
    }
}
