use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use colored::Colorize;
use rustcode_core::{
    AgentEvent, ApprovalDecision, ApprovalHandler, RiskLevel, ToolCall, UserPrompter, UserQuestion,
};

pub fn print_banner(
    provider: &str,
    model: &str,
    workspace: &str,
    session_id: &str,
    mode: &str,
    auto_approve: bool,
) {
    println!(
        "{} {}",
        "manta".bright_cyan().bold(),
        format!("v{} (Rust coding agent)", env!("CARGO_PKG_VERSION")).dimmed()
    );
    println!(
        "  {} {} / {}  {} {}  {} {}  {} {}",
        "model:".dimmed(),
        provider.bright_yellow(),
        model.bright_white().bold(),
        "mode:".dimmed(),
        mode.bright_magenta().bold(),
        "auto:".dimmed(),
        if auto_approve {
            "ON".bright_green()
        } else {
            "OFF".yellow()
        },
        "session:".dimmed(),
        session_id.bright_black()
    );
    println!("  {} {}", "cwd:  ".dimmed(), workspace.dimmed());
    println!(
        "  {}",
        "Type a message, or /help for commands. Ctrl+C cancels a turn; Ctrl+D exits.".dimmed()
    );
    println!();
}

pub fn print_colored_diff(text: &str) {
    for line in text.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            println!("  {}", line.bold());
        } else if line.starts_with("@@") {
            println!("  {}", line.cyan());
        } else if line.starts_with('+') {
            println!("  {}", line.green());
        } else if line.starts_with('-') {
            println!("  {}", line.red());
        } else {
            println!("  {}", line.dimmed());
        }
    }
}

#[derive(Default)]
pub struct RenderState {
    pub in_text_stream: bool,
    pub streamed_tool_output: bool,
    pub tool_started_at: HashMap<String, Instant>,
}

pub fn render_event(event: AgentEvent, io_lock: &Mutex<()>, state: &mut RenderState) {
    let _guard = io_lock.lock().unwrap_or_else(|e| e.into_inner());

    match event {
        AgentEvent::TextDelta(chunk) => {
            if !state.in_text_stream {
                print!("\n{} ", "▸".bright_cyan().bold());
                state.in_text_stream = true;
            }
            print!("{chunk}");
            let _ = io::stdout().flush();
        }
        AgentEvent::AssistantMessageEnd { .. } => {
            if state.in_text_stream {
                println!();
                state.in_text_stream = false;
            }
        }
        AgentEvent::ToolCallStarted { call, .. } => {
            if state.in_text_stream {
                println!();
                state.in_text_stream = false;
            }
            state.streamed_tool_output = false;
            state
                .tool_started_at
                .insert(call.id.clone(), Instant::now());
            let summary = call.summary();
            println!(
                "{} {} {}",
                "⚙".bright_blue().bold(),
                call.name.bright_blue().bold(),
                summary.dimmed()
            );
        }
        AgentEvent::ToolOutputDelta { chunk, .. } => {
            state.streamed_tool_output = true;
            for line in chunk.lines() {
                println!("  {} {}", "│".bright_black(), line.dimmed());
            }
            let _ = io::stdout().flush();
        }
        AgentEvent::ToolCallFinished { result } => {
            let icon = if result.is_error {
                "✗".red().bold()
            } else {
                "✓".green().bold()
            };
            let total_lines = result.output.lines().count();
            let timing = state
                .tool_started_at
                .remove(&result.tool_call_id)
                .map(|t0| {
                    let ms = t0.elapsed().as_millis();
                    if ms < 1000 {
                        format!(", {ms}ms")
                    } else {
                        format!(", {:.1}s", ms as f64 / 1000.0)
                    }
                })
                .unwrap_or_default();
            println!(
                "  {} {} ({} lines{})",
                icon,
                result.tool_name.dimmed(),
                total_lines,
                timing.dimmed()
            );

            // Avoid duplicating output already streamed line-by-line during execution.
            if !state.streamed_tool_output || result.is_error {
                let first_lines: Vec<&str> = result.output.lines().take(6).collect();
                for line in first_lines {
                    if result.is_error {
                        println!("    {}", line.red());
                    } else {
                        println!("    {}", line.dimmed());
                    }
                }
                if total_lines > 6 {
                    println!(
                        "    {}",
                        format!("... ({} more lines)", total_lines - 6).dimmed()
                    );
                }
            }
            state.streamed_tool_output = false;
        }
        AgentEvent::ToolCallRejected { call, reason, .. } => {
            println!(
                "  {} {} rejected: {}",
                "⊘".yellow().bold(),
                call.name.yellow(),
                reason.dimmed()
            );
        }
        AgentEvent::Cancelled => {
            if state.in_text_stream {
                println!();
                state.in_text_stream = false;
            }
            println!("{} {}", "⊘".yellow().bold(), "Turn cancelled.".yellow());
            println!();
        }
        AgentEvent::Status(msg) => {
            if state.in_text_stream {
                println!();
                state.in_text_stream = false;
            }
            println!("{} {}", "ℹ".cyan(), msg.dimmed());
        }
        AgentEvent::RunState { .. }
        | AgentEvent::GraphNode { .. }
        | AgentEvent::ModelRequest { .. }
        | AgentEvent::RecoveryChecked { .. } => {}
        AgentEvent::TurnCompleted { total_usage, steps } => {
            if state.in_text_stream {
                println!();
                state.in_text_stream = false;
            }
            if total_usage.input_tokens > 0 || total_usage.output_tokens > 0 {
                let cache_note = if total_usage.cache_read_tokens > 0 {
                    format!(", cached: {}", total_usage.cache_read_tokens)
                } else {
                    String::new()
                };
                println!(
                    "{}",
                    format!(
                        "[steps: {}, tokens: {} in / {} out{}]",
                        steps, total_usage.input_tokens, total_usage.output_tokens, cache_note
                    )
                    .dimmed()
                );
            }
            println!();
        }
    }
}

pub struct TerminalApprovalHandler {
    io_lock: Arc<Mutex<()>>,
}

impl TerminalApprovalHandler {
    pub fn new(io_lock: Arc<Mutex<()>>) -> Self {
        Self { io_lock }
    }
}

#[async_trait]
impl ApprovalHandler for TerminalApprovalHandler {
    async fn request_approval(
        &self,
        call: &ToolCall,
        risk: RiskLevel,
        preview: Option<&str>,
    ) -> ApprovalDecision {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let io_lock = Arc::clone(&self.io_lock);
        let tool_name = call.name.clone();
        let summary = call.summary();
        let preview_owned = preview.map(|s| s.to_string());

        tokio::task::spawn_blocking(move || {
            let _guard = io_lock.lock().unwrap_or_else(|e| e.into_inner());
            println!();
            let badge = match risk {
                RiskLevel::Write => "[WRITE]".yellow().bold(),
                RiskLevel::Execute => "[SHELL]".red().bold(),
                RiskLevel::ReadOnly => "[READ]".green().bold(),
            };
            println!(
                "{} {} {}",
                badge,
                tool_name.bright_white().bold(),
                summary.dimmed()
            );

            if let Some(p) = &preview_owned {
                if p.starts_with("--- ") || p.contains("\n@@ ") {
                    print_colored_diff(p);
                } else {
                    for line in p.lines().take(20) {
                        println!("  {}", line.bright_white());
                    }
                }
            }

            print!(
                "{}",
                "  Allow? [y]es / [n]o / [a]lways (session) > "
                    .bright_yellow()
                    .bold()
            );
            let _ = io::stdout().flush();

            read_approval(io::stdin().lock())
        })
        .await
        .unwrap_or_else(|_| ApprovalDecision::Deny("approval task failed".into()))
    }
}

fn read_approval(mut input: impl io::BufRead) -> ApprovalDecision {
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(0) => return ApprovalDecision::Deny("approval input closed".into()),
        Err(_) => return ApprovalDecision::Deny("failed to read approval input".into()),
        Ok(_) => {}
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" | "" => ApprovalDecision::AllowOnce,
        "a" | "always" => {
            println!("  {}", "Auto-approve enabled for this session.".green());
            ApprovalDecision::AllowAllSession
        }
        _ => ApprovalDecision::Deny("denied by user".into()),
    }
}

/// Interactive terminal prompter for `ask_user_question` in REPL mode.
pub struct TerminalPrompter {
    io_lock: Arc<Mutex<()>>,
}

impl TerminalPrompter {
    pub fn new(io_lock: Arc<Mutex<()>>) -> Self {
        Self { io_lock }
    }
}

#[async_trait]
impl UserPrompter for TerminalPrompter {
    async fn ask(&self, questions: &[UserQuestion]) -> Option<Vec<String>> {
        let lock = Arc::clone(&self.io_lock);
        let qs = questions.to_vec();
        tokio::task::spawn_blocking(move || {
            let _guard = lock.lock().unwrap();
            let mut answers = Vec::with_capacity(qs.len());
            println!();
            for (idx, q) in qs.iter().enumerate() {
                println!(
                    "{} {}",
                    format!("[Q{}]", idx + 1).cyan().bold(),
                    q.question.bold()
                );
                for (oi, opt) in q.options.iter().enumerate() {
                    println!("  {}. {}", oi + 1, opt);
                }
                print!(
                    "{}",
                    "  Your choice (number or custom text) > ".bright_yellow()
                );
                let _ = io::stdout().flush();
                let mut line = String::new();
                if io::stdin().read_line(&mut line).is_err() {
                    answers.push(String::new());
                    continue;
                }
                let trimmed = line.trim();
                if let Ok(num) = trimmed.parse::<usize>()
                    && num >= 1
                    && num <= q.options.len()
                {
                    answers.push(q.options[num - 1].clone());
                } else {
                    answers.push(trimmed.to_string());
                }
            }
            Some(answers)
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_approval_input_is_denied_and_enter_keeps_its_interactive_default() {
        assert!(matches!(read_approval(&b""[..]), ApprovalDecision::Deny(_)));
        assert_eq!(read_approval(&b"\n"[..]), ApprovalDecision::AllowOnce);
        assert_eq!(read_approval(&b"yes\n"[..]), ApprovalDecision::AllowOnce);
        assert!(matches!(
            read_approval(&b"no\n"[..]),
            ApprovalDecision::Deny(_)
        ));
    }
}
