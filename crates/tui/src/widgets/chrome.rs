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
            " manta ",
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
    // The box shows a limited number of rows. Scroll so the cursor's row is always visible;
    // otherwise long input looks cut off and typing past the last row appears to do nothing.
    let usable_width = area.width.saturating_sub(2) as usize;
    let inner_height = area.height.saturating_sub(2).max(1);
    let input_scroll = app
        .input
        .cursor_row_col(usable_width)
        .0
        .saturating_sub(inner_height - 1);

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

    // When the input is taller than the box, say how much there is and where the cursor is, so
    // it is clear that nothing was lost.
    let total_rows = app.input.display_rows_for_width(usable_width);
    let title = if total_rows > inner_height as usize {
        let cursor_row = app.input.cursor_row_col(usable_width).0 as usize + 1;
        format!("{title}· row {cursor_row}/{total_rows} ")
    } else {
        title.to_string()
    };

    let display = if app.input.text.is_empty() {
        let placeholder = if app.is_busy {
            "Send mid-turn steering note..."
        } else {
            "Ask manta anything, or type /help ..."
        };
        Paragraph::new(Span::styled(
            placeholder,
            Style::default().fg(Color::DarkGray),
        ))
    } else {
        let styled_lines: Vec<Line<'static>> = app
            .input
            .text
            .split('\n')
            .map(highlight_paste_pills)
            .collect();
        Paragraph::new(styled_lines)
            .wrap(Wrap { trim: false })
            .scroll((input_scroll, 0))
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
        || app.session_picker.is_some()
        || app.model_picker.is_some()
        || app.api_key_prompt.is_some()
        || app.auth_modal.is_some()
        || app.selected_entry.is_some();
    if !any_modal_open {
        let (row, col) = app.input.cursor_row_col(usable_width);
        let x = (area.x + 1 + col).min(area.x + area.width.saturating_sub(2));
        let y = (area.y + 1 + row.saturating_sub(input_scroll))
            .min(area.y + area.height.saturating_sub(2));
        frame.set_cursor_position((x, y));
    }
}

pub fn draw_footer(frame: &mut Frame, app: &TuiApp, area: Rect) {
    if let Some((msg, _)) = &app.copy_flash {
        let notice = Line::from(vec![
            Span::styled(
                format!(" ✓ {msg} "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  Drag any text to copy",
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        frame.render_widget(Paragraph::new(notice), area);
        return;
    }
    if app.selected_entry.is_some() {
        let sel_hints = Line::from(vec![
            Span::styled(" ↑/↓", Style::default().fg(Color::Cyan)),
            Span::styled(" Block  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Space/Enter", Style::default().fg(Color::Cyan)),
            Span::styled(" Expand  ", Style::default().fg(Color::DarkGray)),
            Span::styled("c", Style::default().fg(Color::Cyan)),
            Span::styled(" Copy Block  ", Style::default().fg(Color::DarkGray)),
            Span::styled("b", Style::default().fg(Color::Cyan)),
            Span::styled(" Copy Code  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Esc", Style::default().fg(Color::Cyan)),
            Span::styled(" Back to Prompt", Style::default().fg(Color::DarkGray)),
        ]);
        frame.render_widget(Paragraph::new(sel_hints), area);
        return;
    }
    let hints = Line::from(vec![
        Span::styled(" Enter", Style::default().fg(Color::Cyan)),
        Span::styled(" Send  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Ctrl+E", Style::default().fg(Color::Cyan)),
        Span::styled(" Select Block  ", Style::default().fg(Color::DarkGray)),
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

fn highlight_paste_pills(line: &str) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find("[Pasted #") {
        if start > 0 {
            spans.push(Span::raw(rest[..start].to_string()));
        }
        let after = &rest[start..];
        if let Some(end) = after.find(']') {
            spans.push(Span::styled(
                after[..=end].to_string(),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ));
            rest = &after[end + 1..];
        } else {
            spans.push(Span::raw(after.to_string()));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() || spans.is_empty() {
        spans.push(Span::raw(rest.to_string()));
    }
    Line::from(spans)
}
