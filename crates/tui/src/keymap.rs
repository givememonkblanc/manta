use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use rustcode_core::ApprovalDecision;
use tokio::sync::mpsc;

use crate::app::TuiApp;
use crate::runner::UiAction;

pub fn handle_terminal_event(
    app: &mut TuiApp,
    event: Event,
    action_tx: &mpsc::UnboundedSender<UiAction>,
) {
    match event {
        Event::Key(key) => handle_key_event(app, key, action_tx),
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => {
                if let Some(pending) = &mut app.pending_approval {
                    pending.scroll = pending.scroll.saturating_sub(2);
                } else if let Some(picker) = &mut app.session_picker
                    && !picker.items.is_empty()
                {
                    picker.selected = picker.selected.saturating_sub(1);
                } else {
                    app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(3);
                }
            }
            MouseEventKind::ScrollDown => {
                if let Some(pending) = &mut app.pending_approval {
                    pending.scroll = pending.scroll.saturating_add(2);
                } else if let Some(picker) = &mut app.session_picker
                    && !picker.items.is_empty()
                {
                    picker.selected = (picker.selected + 1).min(picker.items.len() - 1);
                } else {
                    app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(3);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn handle_key_event(app: &mut TuiApp, key: KeyEvent, action_tx: &mpsc::UnboundedSender<UiAction>) {
    // 1. Approval modal captures keys first when open.
    if let Some(pending) = &mut app.pending_approval {
        let no_ctrl_alt = !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.resolve_approval(ApprovalDecision::Deny("TUI closed".into()));
                app.should_quit = true;
            }
            KeyCode::Char('y' | 'Y') if no_ctrl_alt => {
                app.resolve_approval(ApprovalDecision::AllowOnce);
            }
            KeyCode::Enter => {
                app.resolve_approval(ApprovalDecision::AllowOnce);
            }
            KeyCode::Char('a' | 'A') if no_ctrl_alt => {
                app.resolve_approval(ApprovalDecision::AllowAllSession);
            }
            KeyCode::Char('n' | 'N') if no_ctrl_alt => {
                app.resolve_approval(ApprovalDecision::Deny("denied in TUI".into()));
            }
            KeyCode::Esc => {
                app.resolve_approval(ApprovalDecision::Deny("denied in TUI".into()));
            }
            KeyCode::Up => {
                pending.scroll = pending.scroll.saturating_sub(2);
            }
            KeyCode::Down => {
                pending.scroll = pending.scroll.saturating_add(2);
            }
            _ => {}
        }
        return;
    }

    // 1a. Question modal captures keys when open.
    if let Some(pending) = &mut app.pending_question {
        let opt_len = pending.current().map(|q| q.options.len()).unwrap_or(0);
        match key.code {
            KeyCode::Up if opt_len > 0 => {
                pending.selected_option = if pending.selected_option == 0 {
                    opt_len - 1
                } else {
                    pending.selected_option - 1
                };
            }
            KeyCode::Down if opt_len > 0 => {
                pending.selected_option = (pending.selected_option + 1) % opt_len;
            }
            KeyCode::Enter => {
                app.confirm_current_question();
            }
            KeyCode::Esc => {
                app.cancel_current_question();
            }
            KeyCode::Backspace => {
                pending.custom_text.pop();
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.cancel_current_question();
                app.should_quit = true;
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                pending.custom_text.push(c);
            }
            _ => {}
        }
        return;
    }

    // 1b. Session picker modal captures keys when open.
    if let Some(picker) = &mut app.session_picker {
        match key.code {
            KeyCode::Up => {
                picker.selected = if picker.selected == 0 {
                    picker.items.len().saturating_sub(1)
                } else {
                    picker.selected - 1
                };
            }
            KeyCode::Down => {
                if !picker.items.is_empty() {
                    picker.selected = (picker.selected + 1) % picker.items.len();
                }
            }
            KeyCode::Enter => {
                if let Some(item) = picker.items.get(picker.selected) {
                    let id = item.id.clone();
                    app.session_picker = None;
                    let _ = action_tx.send(UiAction::ResumeSession(id));
                } else {
                    app.session_picker = None;
                }
            }
            KeyCode::Esc => {
                app.session_picker = None;
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.session_picker = None;
                app.should_quit = true;
            }
            _ => {}
        }
        return;
    }

    // 2. Global shortcuts
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('q') => {
                app.should_quit = true;
                return;
            }
            KeyCode::Char('c') => {
                if app.is_busy {
                    let _ = action_tx.send(UiAction::CancelTurn);
                } else if !app.input.text.is_empty() {
                    app.input.clear();
                    app.refresh_completions();
                } else {
                    app.should_quit = true;
                }
                return;
            }
            KeyCode::Char('b') => {
                app.show_sidebar = !app.show_sidebar;
                return;
            }
            KeyCode::Char('o') => {
                app.expand_tools = !app.expand_tools;
                return;
            }
            KeyCode::Char('r') => {
                if !app.is_busy {
                    let _ = action_tx.send(UiAction::OpenSessionPicker);
                }
                return;
            }
            KeyCode::Char('u') => {
                app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(10);
                return;
            }
            KeyCode::Char('d') => {
                app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(10);
                return;
            }
            KeyCode::Char('j') => {
                app.input.insert_char('\n');
                app.refresh_completions();
                return;
            }
            _ => {}
        }
    }

    // 3. Scrolling & Cancel
    match key.code {
        KeyCode::PageUp => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(10);
            return;
        }
        KeyCode::PageDown => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(10);
            return;
        }
        KeyCode::Esc => {
            if !app.completions.is_empty() {
                app.completions.clear();
            } else if app.is_busy {
                let _ = action_tx.send(UiAction::CancelTurn);
            }
            return;
        }
        _ => {}
    }

    // Allow mid-turn steering input while busy (Enter dispatches UiAction::SteerTurn).
    if app.is_busy {
        match key.code {
            KeyCode::Enter => {
                let text = app.input.take();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    app.push_steering_message(trimmed.to_string());
                    let _ = action_tx.send(UiAction::SteerTurn(trimmed.to_string()));
                }
            }
            KeyCode::Backspace => app.input.backspace(),
            KeyCode::Delete => app.input.delete(),
            KeyCode::Left => app.input.move_left(),
            KeyCode::Right => app.input.move_right(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                app.input.insert_char(c);
            }
            _ => {}
        }
        return;
    }

    // 4. Autocomplete navigation
    if !app.completions.is_empty() {
        match key.code {
            KeyCode::Up => {
                app.selected_completion = if app.selected_completion == 0 {
                    app.completions.len() - 1
                } else {
                    app.selected_completion - 1
                };
                return;
            }
            KeyCode::Down => {
                app.selected_completion = (app.selected_completion + 1) % app.completions.len();
                return;
            }
            KeyCode::Tab => {
                app.accept_completion();
                return;
            }
            KeyCode::Enter
                if !key.modifiers.contains(KeyModifiers::ALT)
                    && !key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                let chosen = app.completions[app.selected_completion].insert.clone();
                app.accept_completion();
                if chosen.starts_with('/') && !chosen.ends_with(' ') {
                    let cmd = app.input.take();
                    if let Some(stripped) = cmd.trim().strip_prefix('/') {
                        let _ = action_tx.send(UiAction::SlashCommand(stripped.to_string()));
                    }
                }
                return;
            }
            _ => {}
        }
    }

    // 5. Mode toggle (Tab when no completions open)
    if key.code == KeyCode::Tab {
        let _ = action_tx.send(UiAction::ToggleMode);
        return;
    }

    // 6. Prompt input editing
    match key.code {
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::SHIFT)
            {
                app.input.insert_char('\n');
                app.refresh_completions();
            } else {
                let text = app.input.take();
                app.completions.clear();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return;
                }
                if let Some(cmd) = trimmed.strip_prefix('/') {
                    let _ = action_tx.send(UiAction::SlashCommand(cmd.to_string()));
                } else {
                    app.push_user_message(trimmed.to_string());
                    app.is_busy = true;
                    let _ = action_tx.send(UiAction::SubmitPrompt(trimmed.to_string()));
                }
            }
        }
        KeyCode::Backspace => {
            app.input.backspace();
            app.refresh_completions();
        }
        KeyCode::Delete => {
            app.input.delete();
            app.refresh_completions();
        }
        KeyCode::Left => app.input.move_left(),
        KeyCode::Right => app.input.move_right(),
        KeyCode::Home => app.input.move_home(),
        KeyCode::End => app.input.move_end(),
        KeyCode::Up => app.input.history_prev(),
        KeyCode::Down => app.input.history_next(),
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            app.input.insert_char(c);
            app.refresh_completions();
        }
        _ => {}
    }
}
