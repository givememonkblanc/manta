use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use rustcode_core::RiskLevel;

use crate::app::{PendingApproval, PendingQuestion, SessionPicker, TuiApp};
use crate::markdown::render_diff_lines;

pub fn draw_completions(frame: &mut Frame, app: &TuiApp, input_area: Rect) {
    let height = (app.completions.len() as u16 + 2).min(10);
    let width = input_area.width.min(72);
    let y = input_area.y.saturating_sub(height);
    let popup_area = Rect::new(input_area.x, y, width, height);

    frame.render_widget(Clear, popup_area);
    let items: Vec<ListItem> = app
        .completions
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let selected = idx == app.selected_completion;
            let style = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            let detail_style = if selected {
                Style::default().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!(" {:<18}", item.label), style),
                Span::styled(format!(" {}", item.detail), detail_style),
            ]))
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .title(" Completions (Tab/Enter) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(list, popup_area);
}

pub fn draw_approval_modal(frame: &mut Frame, pending: &PendingApproval, full: Rect) {
    let modal = centered_rect(78, 70, full);
    frame.render_widget(Clear, modal);

    let (badge, border_color) = match pending.risk {
        RiskLevel::Write => (" WRITE APPROVAL ", Color::Yellow),
        RiskLevel::Execute => (" SHELL APPROVAL ", Color::Red),
        RiskLevel::ReadOnly => (" APPROVAL ", Color::Green),
    };

    let outer = Block::default()
        .title(badge)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));
    let inner = outer.inner(modal);
    frame.render_widget(outer, modal);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(inner);

    let header = Paragraph::new(Line::from(vec![
        Span::styled("Tool: ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            pending.call.name.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    frame.render_widget(header, sections[0]);

    let preview_lines = match &pending.preview {
        Some(p) if p.starts_with("--- ") || p.contains("\n@@ ") => render_diff_lines(p),
        Some(p) => p
            .lines()
            .map(|l| {
                Line::from(Span::styled(
                    l.to_string(),
                    Style::default().fg(Color::White),
                ))
            })
            .collect(),
        None => vec![Line::from(Span::styled(
            pending.call.arguments.to_string(),
            Style::default().fg(Color::Gray),
        ))],
    };

    let preview = Paragraph::new(preview_lines)
        .block(
            Block::default()
                .title(" Preview (Up/Down to scroll) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .wrap(Wrap { trim: false })
        .scroll((pending.scroll, 0));
    frame.render_widget(preview, sections[1]);

    let actions = Paragraph::new(Line::from(vec![
        Span::styled(
            " [y / Enter] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Allow once   "),
        Span::styled(
            " [a] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Allow session   "),
        Span::styled(
            " [n / Esc] ",
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Deny"),
    ]));
    frame.render_widget(actions, sections[2]);
}

pub fn draw_session_picker(frame: &mut Frame, picker: &SessionPicker, full: Rect) {
    let modal = centered_rect(72, 60, full);
    frame.render_widget(Clear, modal);

    let items: Vec<ListItem> = picker
        .items
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let selected = idx == picker.selected;
            let base = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            let meta = if selected {
                Style::default().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            let mark = if s.is_current { "*" } else { " " };
            ListItem::new(Line::from(vec![
                Span::styled(format!(" {mark} {} ", s.id), base),
                Span::styled(format!("({} msgs) ", s.message_count), meta),
                Span::styled(s.title.clone(), base),
            ]))
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .title(" Sessions (Up/Down, Enter to resume, Esc to close) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    let mut state = ListState::default();
    if !picker.items.is_empty() {
        state.select(Some(picker.selected.min(picker.items.len() - 1)));
    }
    frame.render_stateful_widget(list, modal, &mut state);
}

pub fn draw_question_modal(frame: &mut Frame, pending: &PendingQuestion, full: Rect) {
    let modal = centered_rect(76, 62, full);
    frame.render_widget(Clear, modal);

    let total = pending.questions.len().max(1);
    let idx = (pending.current_idx + 1).min(total);
    let title = format!(" QUESTION ({idx}/{total}) ");

    let outer = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Magenta));
    let inner = outer.inner(modal);
    frame.render_widget(outer, modal);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(inner);

    let q_text = pending
        .current()
        .map(|q| q.question.clone())
        .unwrap_or_default();
    let header = Paragraph::new(Line::from(Span::styled(
        q_text,
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    )))
    .wrap(Wrap { trim: false });
    frame.render_widget(header, sections[0]);

    let items: Vec<ListItem> = pending
        .current()
        .map(|q| {
            q.options
                .iter()
                .enumerate()
                .map(|(i, opt)| {
                    let selected = i == pending.selected_option && pending.custom_text.is_empty();
                    let style = if selected {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Magenta)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::White)
                    };
                    ListItem::new(Line::from(Span::styled(
                        format!(" {}. {} ", i + 1, opt),
                        style,
                    )))
                })
                .collect()
        })
        .unwrap_or_default();

    let list = List::new(items).block(
        Block::default()
            .title(" Options (Up/Down) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(list, sections[1]);

    let custom = Paragraph::new(pending.custom_text.as_str()).block(
        Block::default()
            .title(" Or type custom answer ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if pending.custom_text.is_empty() {
                Color::DarkGray
            } else {
                Color::Cyan
            })),
    );
    frame.render_widget(custom, sections[2]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            " [Enter] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Confirm   "),
        Span::styled(
            " [Esc] ",
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Skip"),
    ]));
    frame.render_widget(footer, sections[3]);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}
