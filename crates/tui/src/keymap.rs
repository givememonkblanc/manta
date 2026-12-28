use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use rustcode_core::ApprovalDecision;
use tokio::sync::mpsc;

use crate::app::{TextSelection, TuiApp};
use crate::runner::UiAction;

fn is_key_release(key: &KeyEvent) -> bool {
    key.kind == crossterm::event::KeyEventKind::Release
}

/// The character a key press would type into the prompt, if it is plain text input.
fn typed_char(event: &Event) -> Option<char> {
    let Event::Key(key) = event else { return None };
    if is_key_release(key)
        || key.modifiers.contains(KeyModifiers::CONTROL)
        || key.modifiers.contains(KeyModifiers::ALT)
    {
        return None;
    }
    match key.code {
        KeyCode::Char(c) => Some(c),
        KeyCode::Enter => Some('\n'),
        KeyCode::Tab => Some('\t'),
        _ => None,
    }
}

fn is_ignorable(event: &Event) -> bool {
    matches!(event, Event::Key(key) if is_key_release(key))
}

/// Fewest text keys in one burst before an Enter inside it counts as a pasted line break.
/// A Korean IME commit followed by Enter is two keys, so that still submits.
const PASTE_BURST_MIN_KEYS: usize = 3;

/// True when more input should be awaited before acting on `events`: they end with Enter (a
/// paste chunk may stop exactly at a line break, and the rest follows within milliseconds), or
/// they already look like a paste (a line break followed by more text) whose remaining chunks
/// should be gathered into the same paste.
pub fn may_be_partial_paste(events: &[Event]) -> bool {
    let typed: String = events
        .iter()
        .rev()
        .filter(|e| !is_ignorable(e))
        .map_while(typed_char)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    typed.ends_with('\n') || is_paste_text(&typed)
}

/// Text typed in one burst is a paste when a line break is followed by more text.
fn is_paste_text(text: &str) -> bool {
    text.chars().count() >= PASTE_BURST_MIN_KEYS && text.trim_end_matches('\n').contains('\n')
}

/// Turns key presses that arrived in one burst and contain a line break followed by more text
/// into a single `Event::Paste`, so pasting several lines does not submit after the first one.
/// Used where the console has no bracketed paste (Windows). Anything else — single keys, fast
/// typing ending in Enter, shortcuts — passes through unchanged.
pub fn coalesce_paste_burst(events: Vec<Event>) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut run: Vec<Event> = Vec::new();
    let mut text = String::new();

    fn flush(out: &mut Vec<Event>, run: &mut Vec<Event>, text: &mut String) {
        if is_paste_text(text) {
            out.push(Event::Paste(std::mem::take(text)));
            run.clear();
        } else {
            out.append(run);
            text.clear();
        }
    }

    for event in events {
        if is_ignorable(&event) {
            continue;
        }
        match typed_char(&event) {
            Some(c) => {
                text.push(c);
                run.push(event);
            }
            None => {
                flush(&mut out, &mut run, &mut text);
                out.push(event);
            }
        }
    }
    flush(&mut out, &mut run, &mut text);
    out
}

pub fn handle_terminal_event(
    app: &mut TuiApp,
    event: Event,
    action_tx: &mpsc::UnboundedSender<UiAction>,
    copy_out: &mut Option<(String, String)>,
) {
    match event {
        // Windows consoles report key-up as well as key-down. Acting on both types every
        // character twice ("안녕" → "안안녕녕"), so only presses and auto-repeats count.
        Event::Key(key) if is_key_release(&key) => {}
        Event::Key(key) => {
            app.selection = None;
            handle_key_event(app, key, action_tx, copy_out);
        }
        Event::Paste(text) => {
            app.selection = None;
            handle_paste_event(app, &text);
        }
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                app.selection = Some(TextSelection {
                    start: (mouse.column, mouse.row),
                    end: (mouse.column, mouse.row),
                    dragging: true,
                });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(sel) = &mut app.selection {
                    sel.end = (mouse.column, mouse.row);
                    sel.dragging = true;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(sel) = &mut app.selection {
                    sel.end = (mouse.column, mouse.row);
                    sel.dragging = false;
                }
            }
            MouseEventKind::ScrollUp => {
                app.selection = None;
                if let Some(pending) = &mut app.pending_approval {
                    pending.scroll = pending.scroll.saturating_sub(2);
                } else if let Some(picker) = &mut app.session_picker {
                    let count = picker.filtered_indices().len();
                    if count > 0 {
                        picker.selected = picker.selected.saturating_sub(1);
                    }
                } else if let Some(picker) = &mut app.model_picker {
                    let count = picker.filtered_indices().len();
                    if count > 0 {
                        picker.selected = picker.selected.saturating_sub(1);
                    }
                } else {
                    app.scroll_up(3);
                }
            }
            MouseEventKind::ScrollDown => {
                app.selection = None;
                if let Some(pending) = &mut app.pending_approval {
                    pending.scroll = pending.scroll.saturating_add(2);
                } else if let Some(picker) = &mut app.session_picker {
                    let count = picker.filtered_indices().len();
                    if count > 0 {
                        picker.selected = (picker.selected + 1).min(count - 1);
                    }
                } else if let Some(picker) = &mut app.model_picker {
                    let count = picker.filtered_indices().len();
                    if count > 0 {
                        picker.selected = (picker.selected + 1).min(count - 1);
                    }
                } else {
                    app.scroll_down(3);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn handle_paste_event(app: &mut TuiApp, text: &str) {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if let Some(modal) = &mut app.auth_modal {
        modal.input.push_str(normalized.trim());
    } else if let Some(prompt) = &mut app.api_key_prompt {
        prompt.input.push_str(normalized.trim());
    } else if let Some(picker) = &mut app.model_picker {
        picker.filter.push_str(normalized.trim());
        picker.selected = 0;
    } else if let Some(picker) = &mut app.session_picker {
        picker.filter.push_str(normalized.trim());
        picker.selected = 0;
    } else if app.pending_approval.is_none() && app.pending_question.is_none() {
        app.input.insert_paste(&normalized);
        app.refresh_completions();
    }
}

fn handle_key_event(
    app: &mut TuiApp,
    key: KeyEvent,
    action_tx: &mpsc::UnboundedSender<UiAction>,
    copy_out: &mut Option<(String, String)>,
) {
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
            KeyCode::Char('p' | 'P') if no_ctrl_alt => {
                let tool_name = pending.call.name.clone();
                app.resolve_approval(ApprovalDecision::AllowOnce);
                let _ = action_tx.send(UiAction::AlwaysAllowTool(tool_name));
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

    // 1b. Session picker modal captures keys when open (live filter + Tab scope toggle).
    if let Some(picker) = &mut app.session_picker {
        let count = picker.filtered_indices().len();
        match key.code {
            KeyCode::Up => {
                if count > 0 {
                    picker.selected = if picker.selected == 0 {
                        count - 1
                    } else {
                        picker.selected - 1
                    };
                }
            }
            KeyCode::Down => {
                if count > 0 {
                    picker.selected = (picker.selected + 1) % count;
                }
            }
            KeyCode::Tab => {
                let next_all = !picker.all_workspaces;
                let _ = action_tx.send(UiAction::ToggleSessionPickerScope(next_all));
            }
            KeyCode::Enter => {
                if let Some(item) = picker.selected_item().cloned() {
                    app.session_picker = None;
                    let _ = action_tx.send(UiAction::ResumeSession(item.id));
                } else {
                    app.session_picker = None;
                }
            }
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.selected = 0;
            }
            KeyCode::Esc => {
                if !picker.filter.is_empty() {
                    picker.filter.clear();
                    picker.selected = 0;
                } else {
                    app.session_picker = None;
                }
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.session_picker = None;
                app.should_quit = true;
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                picker.filter.push(c);
                picker.selected = 0;
            }
            _ => {}
        }
        return;
    }

    // 1c. In-TUI OAuth sign-in modal captures keys when open (never leaves manta).
    if let Some(modal) = &mut app.auth_modal {
        match key.code {
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(url) = modal.detected_url.clone() {
                    let _ = action_tx.send(UiAction::AuthOpenUrl(url));
                }
            }
            KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(url) = modal.detected_url.clone() {
                    let _ = action_tx.send(UiAction::AuthCopyUrl(url));
                }
            }
            KeyCode::Enter => {
                let text = std::mem::take(&mut modal.input);
                let _ = action_tx.send(UiAction::AuthInput(text));
            }
            KeyCode::Esc => {
                app.auth_modal = None;
                let _ = action_tx.send(UiAction::AuthCancel);
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.auth_modal = None;
                let _ = action_tx.send(UiAction::AuthCancel);
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.auth_modal = None;
                let _ = action_tx.send(UiAction::AuthCancel);
                app.should_quit = true;
            }
            KeyCode::Backspace => {
                modal.input.pop();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                modal.input.push(c);
            }
            _ => {}
        }
        return;
    }

    // 1d. API key prompt modal captures keys when open.
    if let Some(prompt) = &mut app.api_key_prompt {
        match key.code {
            KeyCode::Enter => {
                let provider = prompt.provider.clone();
                let api_key = prompt.input.trim().to_string();
                app.api_key_prompt = None;
                if !api_key.is_empty() {
                    let _ = action_tx.send(UiAction::SaveApiKey { provider, api_key });
                }
            }
            KeyCode::Esc => {
                app.api_key_prompt = None;
            }
            KeyCode::Backspace => {
                prompt.input.pop();
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.api_key_prompt = None;
                app.should_quit = true;
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                prompt.input.push(c);
            }
            _ => {}
        }
        return;
    }

    // 1d. Model picker modal captures keys when open (with live filter typing).
    if let Some(picker) = &mut app.model_picker {
        let count = picker.filtered_indices().len();
        match key.code {
            KeyCode::Up => {
                if count > 0 {
                    picker.selected = if picker.selected == 0 {
                        count - 1
                    } else {
                        picker.selected - 1
                    };
                }
            }
            KeyCode::Down => {
                if count > 0 {
                    picker.selected = (picker.selected + 1) % count;
                }
            }
            KeyCode::Tab | KeyCode::Right => {
                let tab_count = picker.tabs().len().max(1);
                picker.active_tab = (picker.active_tab + 1) % tab_count;
                picker.selected = 0;
            }
            KeyCode::BackTab | KeyCode::Left => {
                let tab_count = picker.tabs().len().max(1);
                picker.active_tab = if picker.active_tab == 0 {
                    tab_count - 1
                } else {
                    picker.active_tab - 1
                };
                picker.selected = 0;
            }
            KeyCode::Enter => {
                if let Some(item) = picker.selected_item().cloned() {
                    app.model_picker = None;
                    let _ = action_tx.send(UiAction::ModelPickerSelect(item.action));
                } else {
                    app.model_picker = None;
                }
            }
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.selected = 0;
            }
            KeyCode::Esc => {
                if !picker.filter.is_empty() {
                    picker.filter.clear();
                    picker.selected = 0;
                } else {
                    app.model_picker = None;
                }
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.model_picker = None;
                app.should_quit = true;
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                picker.filter.push(c);
                picker.selected = 0;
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
            KeyCode::Char('e') => {
                if app.selected_entry.is_some() {
                    app.selected_entry = None;
                } else if !app.entries.is_empty() {
                    app.completions.clear();
                    app.selected_entry = Some(app.entries.len() - 1);
                }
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
                // Shell convention: Ctrl+U clears the line being typed. With an empty prompt it
                // keeps its old meaning (scroll the conversation up).
                if app.input.text.is_empty() {
                    app.scroll_up(10);
                } else {
                    app.input.clear();
                    app.refresh_completions();
                }
                return;
            }
            KeyCode::Char('d') => {
                app.scroll_down(10);
                return;
            }
            KeyCode::Char('p') => {
                app.input.history_prev();
                return;
            }
            KeyCode::Char('n') => {
                app.input.history_next();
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

    // 2b. Chat block selection mode: pick message / code block / tool box to expand or copy.
    if let Some(sel_idx) = app.selected_entry {
        let len = app.entries.len();
        if len == 0 {
            app.selected_entry = None;
            return;
        }
        let idx = sel_idx.min(len - 1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                app.selected_entry = Some(idx.saturating_sub(1));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                app.selected_entry = Some((idx + 1).min(len - 1));
            }
            KeyCode::Home | KeyCode::Char('g') => {
                app.selected_entry = Some(0);
            }
            KeyCode::End | KeyCode::Char('G') => {
                app.selected_entry = Some(len - 1);
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if !app.expanded_entries.remove(&idx) {
                    app.expanded_entries.insert(idx);
                }
            }
            KeyCode::Char('c') | KeyCode::Char('y') => {
                if let Some(text) = app.entry_copy_text(idx)
                    && !text.trim().is_empty()
                {
                    let label =
                        format!("Copied block #{} ({} chars)", idx + 1, text.chars().count());
                    *copy_out = Some((text, label));
                }
            }
            KeyCode::Char('b') => {
                if let Some((text, block_count)) = app.entry_code_blocks_text(idx)
                    && !text.trim().is_empty()
                {
                    let label = if block_count > 0 {
                        format!(
                            "Copied {} code block(s) ({} chars)",
                            block_count,
                            text.chars().count()
                        )
                    } else {
                        format!("Copied block #{} ({} chars)", idx + 1, text.chars().count())
                    };
                    *copy_out = Some((text, label));
                }
            }
            KeyCode::Esc => {
                app.selected_entry = None;
            }
            KeyCode::PageUp => {
                app.scroll_up(10);
            }
            KeyCode::PageDown => {
                app.scroll_down(10);
            }
            _ => {}
        }
        return;
    }

    // 3. Scrolling & Cancel
    match key.code {
        KeyCode::PageUp => {
            app.scroll_up(10);
            return;
        }
        KeyCode::PageDown => {
            app.scroll_down(10);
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
                let (display, expanded) = app.input.take_expanded();
                let trimmed_exp = expanded.trim();
                if !trimmed_exp.is_empty() {
                    app.push_steering_message(display.trim().to_string());
                    let _ = action_tx.send(UiAction::SteerTurn(trimmed_exp.to_string()));
                }
            }
            KeyCode::Backspace => app.input.backspace(),
            KeyCode::Delete => app.input.delete(),
            KeyCode::Left => app.input.move_left(),
            KeyCode::Right => app.input.move_right(),
            KeyCode::Up => app.scroll_up(3),
            KeyCode::Down => app.scroll_down(3),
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
                    app.completions.clear();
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
                let (display, expanded) = app.input.take_expanded();
                app.completions.clear();
                let trimmed_exp = expanded.trim();
                if trimmed_exp.is_empty() {
                    return;
                }
                if let Some(cmd) = trimmed_exp.strip_prefix('/') {
                    let _ = action_tx.send(UiAction::SlashCommand(cmd.to_string()));
                } else {
                    app.push_user_message(display.trim().to_string());
                    app.is_busy = true;
                    let _ = action_tx.send(UiAction::SubmitPrompt(trimmed_exp.to_string()));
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
        KeyCode::Up if key.modifiers.contains(KeyModifiers::ALT) => app.input.history_prev(),
        KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => app.input.history_next(),
        KeyCode::Up => {
            // In alternate screen without mouse capture, mouse wheel sends Up/Down arrows.
            // Scroll the conversation when the prompt is empty and there is scrollable content.
            if !app.input.is_browsing_history()
                && app.input.text.is_empty()
                && app.max_scroll.get() > 0
            {
                app.scroll_up(3);
            } else {
                app.input.history_prev();
            }
        }
        KeyCode::Down => {
            if !app.input.is_browsing_history()
                && app.input.text.is_empty()
                && app.scroll_from_bottom > 0
            {
                app.scroll_down(3);
            } else {
                app.input.history_next();
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::TuiMeta;
    use crossterm::event::{KeyEventKind, KeyEventState};
    use rustcode_core::AgentMode;

    fn key(c: char, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        })
    }

    fn burst(text: &str) -> Vec<Event> {
        text.chars()
            .flat_map(|c| {
                let code = if c == '\n' {
                    KeyCode::Enter
                } else {
                    KeyCode::Char(c)
                };
                [KeyEventKind::Press, KeyEventKind::Release].map(|kind| {
                    Event::Key(KeyEvent {
                        code,
                        modifiers: KeyModifiers::NONE,
                        kind,
                        state: KeyEventState::NONE,
                    })
                })
            })
            .collect()
    }

    #[test]
    fn multi_line_key_burst_becomes_one_paste() {
        let out = coalesce_paste_burst(burst("LINE-ONE\nLINE-TWO\nLINE-THREE"));
        assert_eq!(
            out,
            vec![Event::Paste("LINE-ONE\nLINE-TWO\nLINE-THREE".into())]
        );
        // A trailing line break stays inside the paste instead of submitting it.
        let out = coalesce_paste_burst(burst("a b\nc d\n"));
        assert_eq!(out, vec![Event::Paste("a b\nc d\n".into())]);
    }

    #[test]
    fn typing_that_ends_with_enter_is_not_a_paste() {
        // A Korean IME commits the last syllable and Enter back to back.
        let ime = burst("녕\n");
        assert_eq!(coalesce_paste_burst(ime.clone()).len(), 2);
        // Type-ahead while the UI was busy: still an ordinary submit.
        let typed = coalesce_paste_burst(burst("ls -la\n"));
        assert_eq!(typed.len(), 7);
        assert!(typed.iter().all(|e| matches!(e, Event::Key(_))));
        // A lone Enter and a single-line paste are untouched too.
        assert_eq!(coalesce_paste_burst(burst("\n")).len(), 1);
        assert_eq!(coalesce_paste_burst(burst("hello world")).len(), 11);
    }

    #[test]
    fn shortcuts_split_bursts_and_pass_through() {
        let ctrl_c = Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let mut events = burst("ab\ncd");
        events.push(ctrl_c.clone());
        events.extend(burst("x\n"));
        let out = coalesce_paste_burst(events);
        assert_eq!(out[0], Event::Paste("ab\ncd".into()));
        assert_eq!(out[1], ctrl_c);
        assert_eq!(out.len(), 4); // paste, Ctrl+C, 'x', Enter
    }

    #[test]
    fn enter_or_paste_shape_asks_for_more_input() {
        // A chunk boundary can fall right after a line break, even a lone one.
        assert!(may_be_partial_paste(&burst("LINE-ONE\n")));
        assert!(may_be_partial_paste(&burst("\n")));
        // Already a paste: keep gathering so the whole text becomes one paste.
        assert!(may_be_partial_paste(&burst("LINE-ONE\nLINE-TW")));
        // Plain typing is acted on immediately.
        assert!(!may_be_partial_paste(&burst("LINE-ONE")));
        assert!(!may_be_partial_paste(&burst("a")));
    }

    #[test]
    fn paste_split_into_awkward_chunks_is_still_one_paste_once_gathered() {
        // What the event loop sees after gathering: text, then a lone line break, then the rest.
        let mut events = burst("\n");
        events.extend(burst("PASTE-LINE-2\nPASTE-LINE-3"));
        assert_eq!(
            coalesce_paste_burst(events),
            vec![Event::Paste("\nPASTE-LINE-2\nPASTE-LINE-3".into())]
        );
    }

    fn test_app() -> TuiApp {
        TuiApp::new(
            TuiMeta {
                provider: "openai".into(),
                model: "gpt-4o".into(),
                session_id: "test1234".into(),
                workspace: "/tmp".into(),
                git_branch: None,
                mode: AgentMode::Build,
                auto_approve: false,
                context_window: 128_000,
            },
            vec![],
        )
    }

    fn screen_text(app: &TuiApp) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| crate::widgets::draw(f, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    /// The prompt box is only a few rows tall; it has to follow the cursor.
    #[test]
    fn long_input_scrolls_so_the_cursor_line_stays_visible() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut copy = None;
        let lines: Vec<String> = (1..=20).map(|n| format!("TYPED-LINE-{n}")).collect();
        // Three lines per paste stays below the collapse threshold, so the text is shown as is.
        for chunk in lines.chunks(3) {
            let text = format!("{}\n", chunk.join("\n"));
            handle_terminal_event(&mut app, Event::Paste(text), &tx, &mut copy);
        }
        for c in "ZZEND".chars() {
            handle_terminal_event(&mut app, key(c, KeyEventKind::Press), &tx, &mut copy);
        }
        let screen = screen_text(&app);
        assert!(
            screen.contains("ZZEND"),
            "text typed after long input must be visible"
        );
        assert!(screen.contains("TYPED-LINE-20"));
        assert!(
            !screen.contains("TYPED-LINE-1 "),
            "the first rows scroll out of the box"
        );
    }

    #[test]
    fn ctrl_u_clears_typed_input_and_long_input_shows_its_size() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut copy = None;
        for chunk in ["a\nb\nc\n", "d\ne\nf\n", "g\nh\ni\n", "j\nk\nl"] {
            handle_terminal_event(&mut app, Event::Paste(chunk.into()), &tx, &mut copy);
        }
        assert!(
            screen_text(&app).contains("row 12/12"),
            "title shows cursor row and total rows"
        );
        let ctrl_u = Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        handle_terminal_event(&mut app, ctrl_u, &tx, &mut copy);
        assert_eq!(app.input.text, "");
        assert!(!screen_text(&app).contains("row "));
    }

    /// A long paste is one collapsed pill, not the first few lines of it.
    #[test]
    fn sixty_line_paste_gathered_from_chunks_shows_as_one_pill() {
        let mut app = test_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut copy = None;
        let text = (1..=60)
            .map(|n| format!("PASTE-LINE-{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        for ev in coalesce_paste_burst(burst(&text)) {
            handle_terminal_event(&mut app, ev, &tx, &mut copy);
        }
        assert_eq!(app.input.text, "[Pasted #1 (60 lines)]");
        assert!(screen_text(&app).contains("[Pasted #1 (60 lines)]"));
        assert!(rx.try_recv().is_err());
        let (_, expanded) = app.input.take_expanded();
        assert!(expanded.ends_with("PASTE-LINE-60") && expanded.starts_with("PASTE-LINE-1\n"));
    }

    #[test]
    fn pasted_burst_lands_in_the_prompt_without_submitting() {
        let meta = TuiMeta {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            session_id: "test1234".into(),
            workspace: "/tmp".into(),
            git_branch: None,
            mode: AgentMode::Build,
            auto_approve: false,
            context_window: 128_000,
        };
        let mut app = TuiApp::new(meta, vec![]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut copy = None;
        for ev in coalesce_paste_burst(burst("LINE-ONE\nLINE-TWO\nLINE-THREE")) {
            handle_terminal_event(&mut app, ev, &tx, &mut copy);
        }
        assert_eq!(app.input.text, "LINE-ONE\nLINE-TWO\nLINE-THREE");
        assert!(
            rx.try_recv().is_err(),
            "nothing may be submitted by a paste"
        );
    }

    /// Windows consoles (ConPTY) deliver a release for every press.
    #[test]
    fn key_releases_do_not_type_characters_twice() {
        let meta = TuiMeta {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            session_id: "test1234".into(),
            workspace: "/tmp".into(),
            git_branch: None,
            mode: AgentMode::Build,
            auto_approve: false,
            context_window: 128_000,
        };
        let mut app = TuiApp::new(meta, vec![]);
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut copy = None;
        for c in "안녕 t1".chars() {
            handle_terminal_event(&mut app, key(c, KeyEventKind::Press), &tx, &mut copy);
            handle_terminal_event(&mut app, key(c, KeyEventKind::Release), &tx, &mut copy);
        }
        assert_eq!(app.input.text, "안녕 t1");
        // Holding a key still repeats.
        handle_terminal_event(&mut app, key('x', KeyEventKind::Repeat), &tx, &mut copy);
        assert_eq!(app.input.text, "안녕 t1x");
    }
}
