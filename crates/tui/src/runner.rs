use std::io::{self, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::Engine as _;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use rustcode_core::{AgentEvent, AgentMode, Message, TokenUsage};
use tokio::sync::mpsc;

use crate::app::{
    ApiKeyPrompt, AuthModal, ModelPicker, ModelPickerAction, ModelPickerItem, PendingApproval,
    PendingQuestion, SessionPicker, SessionPickerItem, TuiApp,
};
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
    ToggleSessionPickerScope(bool),
    ResumeSession(String),
    ModelPickerSelect(ModelPickerAction),
    AlwaysAllowTool(String),
    SaveApiKey {
        provider: String,
        api_key: String,
    },
    AuthInput(String),
    AuthOpenUrl(String),
    AuthCopyUrl(String),
    AuthCancel,
    AuthFinished {
        backend: String,
        success: bool,
        message: String,
    },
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
    OpenSessionPicker {
        items: Vec<SessionPickerItem>,
        all_workspaces: bool,
    },
    OpenModelPicker(Vec<ModelPickerItem>),
    OpenApiKeyPrompt(String),
    AuthStarted {
        backend: String,
        command: String,
    },
    AuthOutput(String),
    AuthStatus(String),
    AuthClosed,
    ToggleMouseCapture,
    EnterChatSelect,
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
        // Enable mouse capture by default so multi-line drag auto-copy (sidebar/border safe)
        // and wheel scrolling work out of the box. Hold Shift or run `/mouse` for native select.
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(
            stdout,
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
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
    let mut mouse_captured = true;

    while !app.should_quit {
        if needs_redraw {
            terminal.draw(|f| widgets::draw(f, &app))?;
            needs_redraw = false;
        }

        tokio::select! {
            _ = tick.tick() => {
                if app.is_busy || app.auth_modal.is_some() {
                    app.spinner_tick = app.spinner_tick.wrapping_add(1);
                    needs_redraw = true;
                }
                if let Some((_, at)) = &app.copy_flash
                    && at.elapsed() >= Duration::from_secs(2)
                {
                    app.copy_flash = None;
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
                if matches!(update, UiUpdate::ToggleMouseCapture) {
                    mouse_captured = !mouse_captured;
                    if mouse_captured {
                        let _ = execute!(io::stdout(), EnableMouseCapture);
                        app.push_notice(
                            "Mouse capture **ON** (wheel scroll + drag auto-copy; hold Shift for terminal select).",
                        );
                    } else {
                        let _ = execute!(io::stdout(), DisableMouseCapture);
                        app.selection = None;
                        app.push_notice(
                            "Mouse capture **OFF** (native terminal drag-select & copy active; use PgUp/PgDn to scroll).",
                        );
                    }
                } else if matches!(update, UiUpdate::EnterChatSelect) {
                    if !app.entries.is_empty() {
                        app.selected_entry = Some(app.entries.len() - 1);
                    }
                } else {
                    apply_update(&mut app, update);
                }
                needs_redraw = true;
            }
            Some(Ok(first)) = term_events.next() => {
                // Windows consoles have no bracketed paste: pasted text arrives as a burst of
                // key events and every line break would submit the prompt. Collect what arrived
                // together and fold such a burst back into one paste.
                let events = if cfg!(windows) {
                    let mut batch = vec![first];
                    drain_ready_events(&mut term_events, &mut batch).await;
                    crate::keymap::coalesce_paste_burst(batch)
                } else {
                    vec![first]
                };
                for ev in events {
                let is_left_up = matches!(
                    ev,
                    Event::Mouse(m) if matches!(m.kind, MouseEventKind::Up(MouseButton::Left))
                );
                let mut copy_req: Option<(String, String)> = None;
                handle_terminal_event(&mut app, ev, &action_tx, &mut copy_req);
                if let Some((text, label)) = copy_req {
                    copy_text_to_clipboard(&text);
                    app.copy_flash = Some((label, Instant::now()));
                }
                if is_left_up
                    && let Some(sel) = app.selection.take()
                    && sel.is_non_empty()
                {
                    let mut text = String::new();
                    let _ = terminal.draw(|f| {
                        widgets::draw(f, &app);
                        text = widgets::extract_selection_text(f.buffer_mut(), &app, &sel);
                    });
                    if !text.trim().is_empty() {
                        copy_text_to_clipboard(&text);
                        app.copy_flash = Some((
                            format!("Copied {} chars", text.chars().count()),
                            Instant::now(),
                        ));
                    }
                }
                }
                needs_redraw = true;
            }
        }
    }

    app.dismiss_all_modals();
    let _ = action_tx.send(UiAction::Quit);
    Ok(())
}

/// Appends every terminal event that is already waiting, then keeps listening briefly while the
/// batch may be an unfinished paste. The console hands a paste over in chunks of unpredictable
/// size, so a chunk can end exactly at a line break or consist of the line break alone; acting
/// on it right away would submit the prompt mid-paste. Waiting also gathers the whole paste into
/// one piece. The cost is a short, unnoticeable delay after Enter.
async fn drain_ready_events(stream: &mut EventStream, batch: &mut Vec<Event>) {
    use futures_util::FutureExt;
    const MAX_BATCH: usize = 400_000;
    const CHUNK_GRACE: Duration = Duration::from_millis(50);
    loop {
        while batch.len() < MAX_BATCH {
            match stream.next().now_or_never() {
                Some(Some(Ok(ev))) => batch.push(ev),
                _ => break,
            }
        }
        if batch.len() >= MAX_BATCH || !crate::keymap::may_be_partial_paste(batch) {
            return;
        }
        match tokio::time::timeout(CHUNK_GRACE, stream.next()).await {
            Ok(Some(Ok(ev))) => batch.push(ev),
            _ => return,
        }
    }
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
            app.selected_entry = None;
            app.expanded_entries.clear();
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
        UiUpdate::OpenSessionPicker {
            items,
            all_workspaces,
        } => {
            if items.is_empty() {
                app.session_picker = None;
                app.push_notice(if all_workspaces {
                    "No saved sessions found."
                } else {
                    "No saved sessions for this workspace yet."
                });
            } else {
                let selected = items.iter().position(|i| i.is_current).unwrap_or(0);
                let prev_filter = app
                    .session_picker
                    .as_ref()
                    .map(|p| p.filter.clone())
                    .unwrap_or_default();
                app.session_picker = Some(SessionPicker {
                    items,
                    selected,
                    filter: prev_filter,
                    all_workspaces,
                });
            }
        }
        UiUpdate::OpenModelPicker(items) => {
            if items.is_empty() {
                app.push_notice("No available models found for this provider.");
            } else {
                let selected = items.iter().position(|i| i.is_current).unwrap_or(0);
                app.model_picker = Some(ModelPicker {
                    items,
                    selected,
                    filter: String::new(),
                    active_tab: 0,
                });
            }
        }
        UiUpdate::OpenApiKeyPrompt(provider) => {
            app.api_key_prompt = Some(ApiKeyPrompt {
                provider,
                input: String::new(),
            });
        }
        UiUpdate::AuthStarted { backend, command } => {
            app.auth_modal = Some(AuthModal {
                backend,
                command,
                lines: Vec::new(),
                input: String::new(),
                detected_url: None,
                status_hint: None,
            });
        }
        UiUpdate::AuthOutput(line) => {
            if let Some(modal) = &mut app.auth_modal {
                if let Some(url) = crate::app::extract_first_url(&line) {
                    modal.detected_url = Some(url);
                }
                modal.lines.push(line);
                if modal.lines.len() > 24 {
                    let excess = modal.lines.len() - 24;
                    modal.lines.drain(0..excess);
                }
            }
        }
        UiUpdate::AuthStatus(msg) => {
            if let Some(modal) = &mut app.auth_modal {
                modal.status_hint = Some(msg);
            }
        }
        UiUpdate::AuthClosed => {
            app.auth_modal = None;
        }
        UiUpdate::ToggleMouseCapture | UiUpdate::EnterChatSelect => {}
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

/// Copies dragged text via OSC 52 (works across SSH/tmux/VS Code/modern terminals) and
/// opportunistically via the OS clipboard utility in a background thread.
fn copy_text_to_clipboard(text: &str) {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b]52;c;{encoded}\x07");
    let _ = stdout.flush();

    let owned = text.to_string();
    std::thread::spawn(move || {
        let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("pbcopy", &[])]
        } else if cfg!(target_os = "windows") {
            &[("clip", &[])]
        } else if std::env::var_os("WSL_DISTRO_NAME").is_some()
            || std::env::var_os("WSL_INTEROP").is_some()
        {
            &[
                ("clip.exe", &[]),
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        } else {
            &[
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
                ("clip.exe", &[]),
            ]
        };
        for (cmd, args) in candidates {
            if let Ok(mut child) = std::process::Command::new(cmd)
                .args(*args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                && let Some(mut stdin) = child.stdin.take()
                && stdin.write_all(owned.as_bytes()).is_ok()
            {
                drop(stdin);
                if child.wait().is_ok_and(|s| s.success()) {
                    break;
                }
            }
        }
    });
}
