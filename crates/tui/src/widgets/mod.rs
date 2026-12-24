pub(crate) mod chat;
mod chrome;
mod overlays;
mod sidebar;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;

use crate::app::{TextSelection, TuiApp};

/// Computes the inner `(min_x, max_x_exclusive, min_y, max_y_exclusive)` bounds for a drag
/// selection so dragging across the conversation pane never pulls in box borders, the right
/// sidebar, or the prompt box below.
pub fn selection_bounds(area: Rect, app: &TuiApp, sel: &TextSelection) -> (u16, u16, u16, u16) {
    let any_modal = app.pending_approval.is_some()
        || app.pending_question.is_some()
        || app.session_picker.is_some()
        || app.model_picker.is_some()
        || app.api_key_prompt.is_some()
        || app.auth_modal.is_some();

    if !any_modal {
        let usable_width = area.width.saturating_sub(2) as usize;
        let input_height = (app.input.display_rows_for_width(usable_width) as u16 + 2)
            .clamp(3, 10);
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(6),
                Constraint::Length(input_height),
                Constraint::Length(1),
            ])
            .split(area);
        let body_area = root[1];
        let (sx, sy) = sel.start;
        if sy >= body_area.y && sy < body_area.y + body_area.height {
            let pane = if app.show_sidebar && area.width >= 84 {
                let body = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(72), Constraint::Percentage(28)])
                    .split(body_area);
                if sx < body[0].x + body[0].width {
                    body[0]
                } else {
                    body[1]
                }
            } else {
                body_area
            };
            if pane.width > 2 && pane.height > 2 {
                return (
                    pane.x + 1,
                    pane.x + pane.width - 1,
                    pane.y + 1,
                    pane.y + pane.height - 1,
                );
            }
            return (pane.x, pane.x + pane.width, pane.y, pane.y + pane.height);
        }
    }
    (area.x, area.x + area.width, area.y, area.y + area.height)
}

/// Computes the column bounds `(min_x, max_x_exclusive)` to clamp drag-selection so
/// multi-line chat drags never pull in the right sidebar border or text.
pub fn selection_column_bounds(area: Rect, app: &TuiApp, sel: &TextSelection) -> (u16, u16) {
    let (min_x, max_x, _, _) = selection_bounds(area, app, sel);
    (min_x, max_x)
}

fn cell_display_width(sym: &str) -> u16 {
    let Some(c) = sym.chars().next() else {
        return 1;
    };
    let u = c as u32;
    let is_wide = matches!(
        u,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA960..=0xA97C
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6B
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    );
    if is_wide { 2 } else { 1 }
}

/// Extracts plain text from the rendered buffer for a drag selection (CJK-safe).
pub fn extract_selection_text(buf: &Buffer, app: &TuiApp, sel: &TextSelection) -> String {
    let area = *buf.area();
    if area.width == 0 || area.height == 0 {
        return String::new();
    }
    let ((sc, sr), (ec, er)) = sel.normalized();
    let (bound_min_x, bound_max_x, bound_min_y, bound_max_y) = selection_bounds(area, app, sel);
    if bound_min_x >= bound_max_x || bound_min_y >= bound_max_y {
        return String::new();
    }

    let r_start = sr.clamp(bound_min_y, bound_max_y - 1);
    let r_end = er.clamp(bound_min_y, bound_max_y - 1);

    let mut lines = Vec::new();
    for y in r_start..=r_end {
        let col_start = if y == r_start {
            sc.clamp(bound_min_x, bound_max_x - 1)
        } else {
            bound_min_x
        };
        let col_end = if y == r_end {
            ec.clamp(bound_min_x, bound_max_x - 1)
        } else {
            bound_max_x - 1
        };
        if col_start > col_end {
            lines.push(String::new());
            continue;
        }
        let mut row_text = String::new();
        let mut x = col_start;
        while x <= col_end {
            if let Some(cell) = buf.cell((x, y)) {
                if cell.skip {
                    x += 1;
                    continue;
                }
                let sym = cell.symbol();
                row_text.push_str(sym);
                x += cell_display_width(sym);
            } else {
                x += 1;
            }
        }
        lines.push(row_text.trim_end().to_string());
    }
    lines.join("\n").trim_end().to_string()
}

pub fn draw(frame: &mut Frame, app: &TuiApp) {
    let usable_width = frame.area().width.saturating_sub(2) as usize;
    let input_height = (app.input.display_rows_for_width(usable_width) as u16 + 2).clamp(3, 10);

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(6),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(frame.area());

    chrome::draw_header(frame, app, root[0]);

    if app.show_sidebar && root[1].width >= 84 {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(72), Constraint::Percentage(28)])
            .split(root[1]);
        chat::draw_chat_pane(frame, app, body[0]);
        sidebar::draw_sidebar(frame, app, body[1]);
    } else {
        chat::draw_chat_pane(frame, app, root[1]);
    }

    chrome::draw_input_box(frame, app, root[2]);
    chrome::draw_footer(frame, app, root[3]);

    if !app.completions.is_empty()
        && app.pending_approval.is_none()
        && app.pending_question.is_none()
        && app.session_picker.is_none()
        && app.model_picker.is_none()
        && app.api_key_prompt.is_none()
        && app.auth_modal.is_none()
    {
        overlays::draw_completions(frame, app, root[2]);
    }

    if let Some(picker) = &app.session_picker {
        overlays::draw_session_picker(frame, picker, frame.area());
    }

    if let Some(picker) = &app.model_picker {
        overlays::draw_model_picker(frame, picker, frame.area());
    }

    if let Some(prompt) = &app.api_key_prompt {
        overlays::draw_api_key_prompt(frame, prompt, frame.area());
    }

    if let Some(modal) = &app.auth_modal {
        overlays::draw_auth_modal(frame, modal, app.spinner_char(), frame.area());
    }

    if let Some(pending) = &app.pending_question {
        overlays::draw_question_modal(frame, pending, frame.area());
    }

    if let Some(pending) = &app.pending_approval {
        overlays::draw_approval_modal(frame, pending, frame.area());
    }

    if let Some(sel) = &app.selection
        && sel.is_non_empty()
    {
        highlight_selection(frame, app, sel);
    }
}

fn highlight_selection(frame: &mut Frame, app: &TuiApp, sel: &TextSelection) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let ((sc, sr), (ec, er)) = sel.normalized();
    let (bound_min_x, bound_max_x, bound_min_y, bound_max_y) = selection_bounds(area, app, sel);
    if bound_min_x >= bound_max_x || bound_min_y >= bound_max_y {
        return;
    }
    let r_start = sr.clamp(bound_min_y, bound_max_y - 1);
    let r_end = er.clamp(bound_min_y, bound_max_y - 1);
    let buf = frame.buffer_mut();

    for y in r_start..=r_end {
        let col_start = if y == r_start {
            sc.clamp(bound_min_x, bound_max_x - 1)
        } else {
            bound_min_x
        };
        let col_end = if y == r_end {
            ec.clamp(bound_min_x, bound_max_x - 1)
        } else {
            bound_max_x - 1
        };
        if col_start > col_end {
            continue;
        }
        for x in col_start..=col_end {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::Terminal;

    use crate::app::{ChatEntry, TuiApp, TuiMeta};
    use crate::widgets::chat::draw_chat_pane;

    fn test_app() -> TuiApp {
        let mut app = TuiApp::new(
            TuiMeta {
                provider: "test".into(),
                model: "test".into(),
                session_id: "s".into(),
                workspace: "/tmp".into(),
                git_branch: None,
                mode: rustcode_core::AgentMode::Build,
                auto_approve: false,
                context_window: 128_000,
            },
            Vec::new(),
        );
        app.entries.clear();
        app.entries.push(ChatEntry::User(
            "This is a fairly long user message that will definitely wrap across several lines when the chat pane is narrow enough to require it.".into(),
        ));
        app.entries.push(ChatEntry::Assistant(
            "Here is a detailed assistant response that also wraps and contains enough words to force word-level line wrapping to occur inside the chat pane viewport.".into(),
        ));
        app
    }

    /// Renders `draw_chat_pane` exactly as production does and asserts the newest
    /// (bottom) message is not cut off when pinned to the latest.
    #[test]
    fn draw_chat_pane_shows_latest_message_when_pinned() {
        let app = test_app();
        let backend = TestBackend::new(62, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                draw_chat_pane(frame, &app, Rect::new(0, 0, 62, 20));
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let area = buf.area();
        let interior: String = (1..area.height - 1)
            .map(|y| {
                (1..area.width - 1)
                    .map(|x| buf.cell((x, y)).map(|c| c.symbol()).unwrap_or(""))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            interior.contains("chat pane viewport."),
            "newest message cut off from interior:\n{interior}"
        );
    }
}
