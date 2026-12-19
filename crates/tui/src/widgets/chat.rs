use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use crate::app::{ChatEntry, ToolRunStatus, TuiApp};
use crate::markdown::render_markdown_lines;

pub fn draw_chat_pane(frame: &mut Frame, app: &TuiApp, area: Rect) {
    let mut lines: Vec<Line<'static>> = Vec::new();

    for entry in &app.entries {
        match entry {
            ChatEntry::User(text) => {
                lines.push(Line::from(vec![
                    Span::styled(
                        "you ▸ ",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        text.lines().next().unwrap_or("").to_string(),
                        Style::default().fg(Color::White),
                    ),
                ]));
                for extra in text.lines().skip(1) {
                    lines.push(Line::from(Span::styled(
                        format!("      {extra}"),
                        Style::default().fg(Color::White),
                    )));
                }
                lines.push(Line::from(Span::raw(String::new())));
            }
            ChatEntry::Assistant(text) => {
                lines.push(Line::from(Span::styled(
                    "rustcode ▸",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )));
                lines.extend(render_markdown_lines(text));
                lines.push(Line::from(Span::raw(String::new())));
            }
            ChatEntry::ToolRun {
                tool_call_id: _,
                name,
                summary,
                status,
                output_lines,
                started_at,
                elapsed_ms,
            } => {
                let (icon, color) = match status {
                    ToolRunStatus::Running => (app.spinner_char(), Color::Blue),
                    ToolRunStatus::Done => ("✓", Color::Green),
                    ToolRunStatus::Error => ("✗", Color::Red),
                    ToolRunStatus::Rejected => ("⊘", Color::Yellow),
                };
                let duration_str = match (*status, elapsed_ms, started_at) {
                    (ToolRunStatus::Running, _, Some(t0)) => {
                        format!(" ({})", format_duration_ms(t0.elapsed().as_millis()))
                    }
                    (_, Some(ms), _) => format!(" ({})", format_duration_ms(*ms)),
                    _ => String::new(),
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {icon} "),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        name.clone(),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        if summary.is_empty() {
                            String::new()
                        } else {
                            format!(" {summary}")
                        },
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::styled(duration_str, Style::default().fg(Color::Rgb(110, 120, 140))),
                ]));
                let visible_limit = if app.expand_tools {
                    40
                } else if *status == ToolRunStatus::Running || *status == ToolRunStatus::Error {
                    8
                } else {
                    4
                };
                let tail_start = output_lines.len().saturating_sub(visible_limit);
                if tail_start > 0 {
                    lines.push(Line::from(Span::styled(
                        format!("    │ ... ({tail_start} lines hidden, Ctrl+O to expand)"),
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                for out in &output_lines[tail_start..] {
                    let style = if *status == ToolRunStatus::Error {
                        Style::default().fg(Color::Red)
                    } else {
                        Style::default().fg(Color::DarkGray)
                    };
                    lines.push(Line::from(vec![
                        Span::styled("    │ ", Style::default().fg(Color::Rgb(60, 65, 75))),
                        Span::styled(out.clone(), style),
                    ]));
                }
                lines.push(Line::from(Span::raw(String::new())));
            }
            ChatEntry::SystemNotice(msg) => {
                let mut md = render_markdown_lines(msg);
                for l in &mut md {
                    l.spans
                        .insert(0, Span::styled("ℹ ", Style::default().fg(Color::Cyan)));
                }
                lines.extend(md);
                lines.push(Line::from(Span::raw(String::new())));
            }
        }
    }

    let inner_height = area.height.saturating_sub(2) as usize;
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let visual_lines: usize = lines
        .iter()
        .map(|l| l.width().div_ceil(inner_width).max(1))
        .sum();
    let max_scroll = visual_lines.saturating_sub(inner_height) as u16;
    let scroll_y = max_scroll.saturating_sub(app.scroll_from_bottom);

    let title = if app.scroll_from_bottom > 0 {
        format!(" Conversation [scroll +{}] ", app.scroll_from_bottom)
    } else {
        " Conversation ".to_string()
    };

    let chat = Paragraph::new(lines)
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));

    frame.render_widget(chat, area);
}

fn format_duration_ms(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}
