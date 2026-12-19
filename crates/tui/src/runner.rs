use std::io;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture, EventStream};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use rustcode_core::{AgentEvent, AgentMode, Message, TokenUsage};
use tokio::sync::mpsc;

use crate::app::{PendingApproval, PendingQuestion, SessionPicker, SessionPickerItem, TuiApp};
use crate::keymap::handle_terminal_event;
use crate::widgets;

/// Commands dispatched from the TUI frontend to the backend agent worker.
#[derive(Debug, Clone)]
pub enum UiAction {
    SubmitPrompt(String),
    SteerTurn(String),
    SlashCommand(String),
    ToggleMode,
    OpenSessionPicker,
    ResumeSession(String),
    CancelTurn,
    Quit,
}

/// Updates pushed from the backend agent worker back into the TUI.
#[derive(Debug, Clone)]
pub enum UiUpdate {
    AgentEvent(AgentEvent),
    Notice(String),
    Error(String),
    ClearChat,
    ReplaceHistory(Vec<Message>),
    RestoreInput(String),
    OpenSessionPicker(Vec<SessionPickerItem>),
    SyncState {
        provider: String,
        model: String,
        session_id: String,
        mode: AgentMode,
        auto_approve: bool,
        est_ctx_tokens: usize,
        context_window: usize,
        checkpoint_count: usize,
        total_usage: TokenUsage,
        estimated_cost_usd: Option<f64>,
    },
    TurnStarted,
    TurnEnded,
    Quit,
}

/// RAII guard that guarantees raw mode and alternate screen are always restored on exit/panic.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
    }
}

/// Runs the full-screen `ratatui` event loop until the user quits.
pub async fn run_tui(
    mut app: TuiApp,
    action_tx: mpsc::UnboundedSender<UiAction>,
    mut update_rx: mpsc::UnboundedReceiver<UiUpdate>,
    mut approval_rx: mpsc::UnboundedReceiver<PendingApproval>,
    mut question_rx: mpsc::UnboundedReceiver<PendingQuestion>,
) -> Result<()> {
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut term_events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(85));
    let mut needs_redraw = true;

    while !app.should_quit {
        if needs_redraw {
            terminal.draw(|f| widgets::draw(f, &app))?;
            needs_redraw = false;
        }

        tokio::select! {
            _ = tick.tick() => {
                if app.is_busy {
                    app.spinner_tick = app.spinner_tick.wrapping_add(1);
                    needs_redraw = true;
                }
            }
            Some(approval) = approval_rx.recv() => {
                app.enqueue_approval(approval);
                needs_redraw = true;
            }
            Some(question) = question_rx.recv() => {
                app.enqueue_question(question);
                needs_redraw = true;
            }
            Some(update) = update_rx.recv() => {
                apply_update(&mut app, update);
                needs_redraw = true;
            }
            Some(Ok(ev)) = term_events.next() => {
                handle_terminal_event(&mut app, ev, &action_tx);
                needs_redraw = true;
            }
        }
    }

    app.dismiss_all_modals();
    let _ = action_tx.send(UiAction::Quit);
    Ok(())
}

fn apply_update(app: &mut TuiApp, update: UiUpdate) {
    match update {
        UiUpdate::AgentEvent(ev) => app.apply_agent_event(ev),
        UiUpdate::Notice(msg) => app.push_notice(msg),
        UiUpdate::Error(err) => {
            app.is_busy = false;
            app.finalize_running_tools();
            app.push_notice(format!("**Error:** {err}"));
        }
        UiUpdate::ClearChat => {
            app.entries.clear();
            app.scroll_from_bottom = 0;
            app.push_notice("Conversation history cleared.");
        }
        UiUpdate::ReplaceHistory(messages) => {
            app.replace_entries_from_history(&messages);
        }
        UiUpdate::RestoreInput(prompt) => {
            app.input.clear();
            app.input.insert_str(&prompt);
            app.refresh_completions();
        }
        UiUpdate::OpenSessionPicker(items) => {
            if items.is_empty() {
                app.push_notice("No saved sessions for this workspace yet.");
            } else {
                let selected = items.iter().position(|i| i.is_current).unwrap_or(0);
                app.session_picker = Some(SessionPicker { items, selected });
            }
        }
        UiUpdate::SyncState {
            provider,
            model,
            session_id,
            mode,
            auto_approve,
            est_ctx_tokens,
            context_window,
            checkpoint_count,
            total_usage,
            estimated_cost_usd,
        } => {
            app.meta.provider = provider;
            app.meta.model = model;
            app.meta.session_id = session_id;
            app.meta.mode = mode;
            app.meta.auto_approve = auto_approve;
            app.meta.context_window = context_window;
            app.estimated_ctx_tokens = est_ctx_tokens;
            app.checkpoint_count = checkpoint_count;
            app.total_usage = total_usage;
            app.estimated_cost_usd = estimated_cost_usd;
        }
        UiUpdate::TurnStarted => {
            app.is_busy = true;
        }
        UiUpdate::TurnEnded => {
            app.is_busy = false;
            app.finalize_running_tools();
        }
        UiUpdate::Quit => {
            app.should_quit = true;
        }
    }
}
