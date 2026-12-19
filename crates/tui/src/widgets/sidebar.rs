use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, List, ListItem, Paragraph};

use crate::app::{ChatEntry, ToolRunStatus, TuiApp};

pub fn draw_sidebar(frame: &mut Frame, app: &TuiApp, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(9), Constraint::Min(4)])
        .split(area);

    let telemetry_block = Block::default()
        .title(" Session ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let inner = telemetry_block.inner(chunks[0]);
    frame.render_widget(telemetry_block, chunks[0]);

    let sub = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(inner);

    let pct = app.context_percent();
    let gauge_color = if pct >= 80 {
        Color::Red
    } else if pct >= 55 {
        Color::Yellow
    } else {
        Color::Cyan
    };
    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(gauge_color).bg(Color::Rgb(35, 40, 48)))
        .percent(pct)
        .label(format!("ctx {}% (~{} tok)", pct, app.estimated_ctx_tokens));
    frame.render_widget(gauge, sub[0]);

    let stats = vec![
        Line::from(vec![
            Span::styled("in/out: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!(
                "{} / {}",
                app.total_usage.input_tokens, app.total_usage.output_tokens
            )),
        ]),
        Line::from(vec![
            Span::styled("cached: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                format!("{}", app.total_usage.cache_read_tokens),
                Style::default().fg(Color::Green),
            ),
        ]),
        Line::from(vec![
            Span::styled("cost:   ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                app.estimated_cost_usd
                    .map(|c| format!("${c:.4}"))
                    .unwrap_or_else(|| "n/a".to_string()),
                Style::default().fg(Color::Yellow),
            ),
        ]),
        Line::from(vec![
            Span::styled("undo:   ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{} checkpoint(s)", app.checkpoint_count)),
        ]),
        Line::from(vec![
            Span::styled("cwd:    ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                shorten_path(&app.meta.workspace, inner.width.saturating_sub(8) as usize),
                Style::default().fg(Color::Gray),
            ),
        ]),
    ];
    frame.render_widget(Paragraph::new(stats), sub[1]);

    let mut tool_items: Vec<ListItem> = app
        .entries
        .iter()
        .rev()
        .filter_map(|e| match e {
            ChatEntry::ToolRun {
                name,
                summary,
                status,
                ..
            } => {
                let (icon, color) = match status {
                    ToolRunStatus::Running => (app.spinner_char(), Color::Blue),
                    ToolRunStatus::Done => ("✓", Color::Green),
                    ToolRunStatus::Error => ("✗", Color::Red),
                    ToolRunStatus::Rejected => ("⊘", Color::Yellow),
                };
                Some(ListItem::new(Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::styled(name.clone(), Style::default().fg(Color::White)),
                    Span::styled(
                        if summary.is_empty() {
                            String::new()
                        } else {
                            format!(" {summary}")
                        },
                        Style::default().fg(Color::DarkGray),
                    ),
                ])))
            }
            _ => None,
        })
        .take(chunks[1].height.saturating_sub(2) as usize)
        .collect();

    if tool_items.is_empty() {
        tool_items.push(ListItem::new(Span::styled(
            "(no tool runs yet)",
            Style::default().fg(Color::DarkGray),
        )));
    }

    let list = List::new(tool_items).block(
        Block::default()
            .title(" Tool Activity ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(list, chunks[1]);
}

fn shorten_path(path: &str, max_len: usize) -> String {
    if path.len() <= max_len || max_len < 6 {
        return path.to_string();
    }
    let tail_start = path.len().saturating_sub(max_len - 3);
    let boundary = path.ceil_char_boundary(tail_start);
    format!("...{}", &path[boundary..])
}
