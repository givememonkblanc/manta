use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use rustcode_core::AgentMode;

use crate::app::TuiApp;

pub fn draw_header(frame: &mut Frame, app: &TuiApp, area: Rect) {
    let mode_span = match app.meta.mode {
        AgentMode::Build => Span::styled(
            " BUILD ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        AgentMode::Plan => Span::styled(
            " PLAN ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ),
    };

    let mut spans = vec![
        Span::styled(
            " rustcode ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        mode_span,
        Span::raw(" "),
        Span::styled(
            format!("{}/{}", app.meta.provider, app.meta.model),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  #{}", app.meta.session_id),
            Style::default().fg(Color::DarkGray),
        ),
    ];

    if let Some(branch) = &app.meta.git_branch {
        spans.push(Span::styled(
            format!("  git:{branch}"),
            Style::default().fg(Color::LightBlue),
        ));
    }

    if app.meta.auto_approve {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            " AUTO ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if app.is_busy {
        spans.push(Span::styled(
            format!("  {} working...", app.spinner_char()),
            Style::default().fg(Color::Cyan),
        ));
    }

    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(Color::Rgb(24, 28, 36)));
    frame.render_widget(bar, area);
}

pub fn draw_input_box(frame: &mut Frame, app: &TuiApp, area: Rect) {
    let border_color = if app.is_busy {
        Color::Yellow
    } else if app.meta.mode == AgentMode::Plan {
        Color::Magenta
    } else {
        Color::Cyan
    };

    let title = if app.is_busy {
        " Working... (Type to steer | Esc / Ctrl+C to cancel) "
    } else if app.meta.mode == AgentMode::Plan {
        " Prompt [PLAN - Read-Only] (@file, /cmd) "
    } else {
        " Prompt (@file, /cmd) "
    };

    let display = if app.input.text.is_empty() {
        let placeholder = if app.is_busy {
            "Send mid-turn steering note..."
        } else {
            "Ask rustcode anything, or type /help ..."
        };
        Paragraph::new(Span::styled(
            placeholder,
            Style::default().fg(Color::DarkGray),
        ))
    } else {
        Paragraph::new(app.input.text.as_str()).wrap(Wrap { trim: false })
    };

    let widget = display.block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color)),
    );
    frame.render_widget(widget, area);

    let any_modal_open = app.pending_approval.is_some()
        || app.pending_question.is_some()
        || app.session_picker.is_some();
    if !any_modal_open {
        let (row, col) = app.input.cursor_row_col();
        let x = (area.x + 1 + col).min(area.x + area.width.saturating_sub(2));
        let y = (area.y + 1 + row).min(area.y + area.height.saturating_sub(2));
        frame.set_cursor_position((x, y));
    }
}

pub fn draw_footer(frame: &mut Frame, _app: &TuiApp, area: Rect) {
    let hints = Line::from(vec![
        Span::styled(" Enter", Style::default().fg(Color::Cyan)),
        Span::styled(" Send  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Alt+Enter", Style::default().fg(Color::Cyan)),
        Span::styled(" Newline  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Tab", Style::default().fg(Color::Cyan)),
        Span::styled(" Plan/Build  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Ctrl+O", Style::default().fg(Color::Cyan)),
        Span::styled(" Expand  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Ctrl+B", Style::default().fg(Color::Cyan)),
        Span::styled(" Sidebar  ", Style::default().fg(Color::DarkGray)),
        Span::styled("PgUp/Dn", Style::default().fg(Color::Cyan)),
        Span::styled(" Scroll  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Ctrl+Q", Style::default().fg(Color::Cyan)),
        Span::styled(" Quit", Style::default().fg(Color::DarkGray)),
    ]);
    frame.render_widget(Paragraph::new(hints), area);
}
