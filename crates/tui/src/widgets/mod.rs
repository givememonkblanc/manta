mod chat;
mod chrome;
mod overlays;
mod sidebar;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};

use crate::app::TuiApp;

pub fn draw(frame: &mut Frame, app: &TuiApp) {
    let input_height = (app.input.line_count() as u16 + 2).clamp(3, 6);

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
    {
        overlays::draw_completions(frame, app, root[2]);
    }

    if let Some(picker) = &app.session_picker {
        overlays::draw_session_picker(frame, picker, frame.area());
    }

    if let Some(pending) = &app.pending_question {
        overlays::draw_question_modal(frame, pending, frame.area());
    }

    if let Some(pending) = &app.pending_approval {
        overlays::draw_approval_modal(frame, pending, frame.area());
    }
}
