use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use rustcode_core::RiskLevel;

use crate::app::{
    ApiKeyPrompt, AuthModal, ModelPicker, ModelPickerAction, PendingApproval, PendingQuestion,
    SessionPicker, TuiApp,
};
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
            .title(format!(
                " Commands ({}/{}) — Up/Down, Tab/Enter ",
                app.selected_completion + 1,
                app.completions.len()
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    let mut state = ListState::default();
    if !app.completions.is_empty() {
        state.select(Some(
            app.selected_completion.min(app.completions.len() - 1),
        ));
    }
    frame.render_stateful_widget(list, popup_area, &mut state);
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
            " [p] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" Always allow   "),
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

fn format_relative_age(epoch_secs: u64) -> String {
    if epoch_secs == 0 {
        return String::new();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let diff = now.saturating_sub(epoch_secs);
    if diff < 60 {
        "now".to_string()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

pub fn draw_session_picker(frame: &mut Frame, picker: &SessionPicker, full: Rect) {
    let modal = centered_rect(78, 64, full);
    frame.render_widget(Clear, modal);

    let indices = picker.filtered_indices();
    let items: Vec<ListItem> = indices
        .iter()
        .enumerate()
        .map(|(vis_idx, &orig_idx)| {
            let s = &picker.items[orig_idx];
            let selected = vis_idx == picker.selected;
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
            let age = format_relative_age(s.updated_at_epoch_secs);
            let mut spans = vec![
                Span::styled(format!(" {mark} {} ", s.id), base),
                Span::styled(format!("({} msgs", s.message_count), meta),
            ];
            if !age.is_empty() {
                spans.push(Span::styled(format!(", {age}"), meta));
            }
            spans.push(Span::styled(") ", meta));
            if picker.all_workspaces && !s.workspace.is_empty() {
                let ws_name = std::path::Path::new(&s.workspace)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&s.workspace);
                spans.push(Span::styled(format!("[{ws_name}] "), meta));
            }
            spans.push(Span::styled(s.title.clone(), base));
            ListItem::new(Line::from(spans))
        })
        .collect();

    let scope = if picker.all_workspaces { "All" } else { "Workspace" };
    let title = if picker.filter.is_empty() {
        format!(" Sessions [{scope}] (type to filter, Tab: scope, Enter, Esc) ")
    } else {
        format!(" Sessions [{scope}] [filter: {}] (Tab: scope, Enter, Esc) ", picker.filter)
    };
    let list = List::new(items).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    let mut state = ListState::default();
    if !indices.is_empty() {
        state.select(Some(picker.selected.min(indices.len() - 1)));
    }
    frame.render_stateful_widget(list, modal, &mut state);
}

pub fn draw_model_picker(frame: &mut Frame, picker: &ModelPicker, full: Rect) {
    let modal = centered_rect(76, 72, full);
    frame.render_widget(Clear, modal);

    let outer = Block::default()
        .title(" Models & Sign-In ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let inner = outer.inner(modal);
    frame.render_widget(outer, modal);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(inner);

    // 1. Search bar
    let search_line = if picker.filter.is_empty() {
        Line::from(vec![
            Span::styled(" Search: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                "type to filter models or providers...",
                Style::default().fg(Color::DarkGray),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Search: ", Style::default().fg(Color::Cyan)),
            Span::styled(
                picker.filter.clone(),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    };
    frame.render_widget(Paragraph::new(search_line), sections[0]);

    // 2. Provider tabs
    let tabs = picker.tabs();
    let mut tab_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    for (idx, tab) in tabs.iter().enumerate() {
        let label = tab.replace(" (Local)", "").replace(" API", "");
        if idx == picker.active_tab {
            tab_spans.push(Span::styled(
                format!(" [{label}] "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            tab_spans.push(Span::styled(
                format!(" {label} "),
                Style::default().fg(Color::DarkGray),
            ));
        }
        tab_spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(tab_spans)), sections[1]);

    // 3. Subtle divider
    let divider = "─".repeat(sections[2].width as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            divider,
            Style::default().fg(Color::Rgb(55, 65, 80)),
        ))),
        sections[2],
    );

    // 4. Grouped list with section headers and blank spacers between groups
    let indices = picker.filtered_indices();
    let show_headers = picker.active_tab == 0;
    let mut rows: Vec<ListItem> = Vec::new();
    let mut selected_visual_row: Option<usize> = None;
    let mut last_group: Option<&str> = None;

    for (vis_idx, &orig_idx) in indices.iter().enumerate() {
        let m = &picker.items[orig_idx];
        if show_headers && last_group != Some(m.group.as_str()) {
            if last_group.is_some() {
                rows.push(ListItem::new(Line::from(Span::raw(""))));
            }
            rows.push(ListItem::new(Line::from(Span::styled(
                format!("  {}", m.group),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ))));
            last_group = Some(m.group.as_str());
        }

        let selected = vis_idx == picker.selected;
        if selected {
            selected_visual_row = Some(rows.len());
        }
        let is_action = matches!(
            m.action,
            ModelPickerAction::LoginBackend { .. } | ModelPickerAction::SetApiKey { .. }
        );
        let base = if selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else if is_action {
            Style::default().fg(Color::Yellow)
        } else {
            Style::default().fg(Color::White)
        };
        let meta = if selected {
            Style::default().fg(Color::Black).bg(Color::Cyan)
        } else {
            Style::default().fg(Color::DarkGray)
        };

        let prefix = if m.is_current {
            "  * "
        } else if is_action {
            "  → "
        } else {
            "    "
        };
        let mut spans = vec![Span::styled(format!("{prefix}{}", m.id), base)];
        if !m.detail.is_empty() {
            spans.push(Span::styled(format!("   {}", m.detail), meta));
        }
        spans.push(Span::styled(" ", base));
        rows.push(ListItem::new(Line::from(spans)));
    }

    if rows.is_empty() {
        rows.push(ListItem::new(Line::from(Span::styled(
            "  No matching models or providers.",
            Style::default().fg(Color::DarkGray),
        ))));
    }

    let list = List::new(rows);
    let mut state = ListState::default();
    if let Some(row) = selected_visual_row {
        state.select(Some(row));
    }
    frame.render_stateful_widget(list, sections[3], &mut state);

    // 5. Keybind footer
    let footer = Line::from(vec![
        Span::styled(" ↑/↓", Style::default().fg(Color::Cyan)),
        Span::styled(" Move  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Tab/←/→", Style::default().fg(Color::Cyan)),
        Span::styled(" Provider  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Type", Style::default().fg(Color::Cyan)),
        Span::styled(" Filter  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Enter", Style::default().fg(Color::Cyan)),
        Span::styled(" Select  ", Style::default().fg(Color::DarkGray)),
        Span::styled("Esc", Style::default().fg(Color::Cyan)),
        Span::styled(" Close", Style::default().fg(Color::DarkGray)),
    ]);
    frame.render_widget(Paragraph::new(footer), sections[4]);
}

pub fn draw_api_key_prompt(frame: &mut Frame, prompt: &ApiKeyPrompt, full: Rect) {
    let modal = centered_rect(64, 24, full);
    frame.render_widget(Clear, modal);

    let masked = if prompt.input.is_empty() {
        "(paste or type API key)".to_string()
    } else {
        format!(
            "{} ({} chars)",
            "•".repeat(prompt.input.chars().count().min(36)),
            prompt.input.chars().count()
        )
    };
    let body = Paragraph::new(vec![
        Line::from(Span::styled(
            format!("Enter API key for {} (saved with 0600 permissions):", prompt.provider),
            Style::default().fg(Color::White),
        )),
        Line::from(Span::raw("")),
        Line::from(Span::styled(
            masked,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
    ])
    .wrap(Wrap { trim: false })
    .block(
        Block::default()
            .title(format!(" API Key: {} (Enter save, Esc cancel) ", prompt.provider))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow)),
    );
    frame.render_widget(body, modal);
}

pub fn draw_auth_modal(frame: &mut Frame, modal: &AuthModal, spinner: &str, full: Rect) {
    let area = centered_rect(78, 62, full);
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(format!(
            " Sign in: {} ({}) — Esc to cancel ",
            modal.backend, modal.command
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if modal.detected_url.is_some() { 3 } else { 2 }),
            Constraint::Min(4),
            Constraint::Length(3),
        ])
        .split(inner);

    let mut header_lines = vec![Line::from(vec![
        Span::styled(
            format!(" {spinner} "),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "Waiting for {} sign-in inside manta (complete in browser or enter code below)...",
                modal.backend
            ),
            Style::default().fg(Color::White),
        ),
    ])];
    if modal.detected_url.is_some() {
        let hint = modal
            .status_hint
            .as_deref()
            .unwrap_or("URL 감지됨 · 박스 클릭 대신 단축키로 열거나 복사하세요");
        header_lines.push(Line::from(vec![
            Span::styled(
                " [Ctrl+O] 브라우저 열기  [Ctrl+Y] URL 복사 ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {hint}"), Style::default().fg(Color::Green)),
        ]));
    }
    let header = Paragraph::new(header_lines);
    frame.render_widget(header, sections[0]);

    let mut log_lines: Vec<Line<'static>> = if modal.lines.is_empty() {
        vec![Line::from(Span::styled(
            " Starting login flow...",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        modal
            .lines
            .iter()
            .map(|l| {
                if let Some(url) = crate::app::extract_first_url(l) {
                    if url.len() > 72 {
                        let host = url
                            .split("://")
                            .nth(1)
                            .and_then(|s| s.split('/').next())
                            .unwrap_or("login");
                        return Line::from(vec![
                            Span::styled(
                                format!(" {host} OAuth URL 감지됨 "),
                                Style::default()
                                    .fg(Color::Cyan)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                "(긴 URL 줄바꿈 깨짐 방지 → Ctrl+O 열기 / Ctrl+Y 복사)",
                                Style::default().fg(Color::DarkGray),
                            ),
                        ]);
                    }
                    Line::from(Span::styled(
                        format!(" {l}"),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::UNDERLINED),
                    ))
                } else {
                    Line::from(Span::styled(format!(" {l}"), Style::default().fg(Color::White)))
                }
            })
            .collect()
    };
    let max_rows = sections[1].height.saturating_sub(2) as usize;
    if log_lines.len() > max_rows && max_rows > 0 {
        log_lines = log_lines.split_off(log_lines.len() - max_rows);
    }
    let output_box = Paragraph::new(log_lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(" Output / URL ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
    frame.render_widget(output_box, sections[1]);

    let input_display = if modal.input.is_empty() {
        Span::styled(
            " (optional: paste code / press Enter to send, Esc to cancel)",
            Style::default().fg(Color::DarkGray),
        )
    } else {
        Span::styled(
            format!(" > {}", modal.input),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    };
    let input_box = Paragraph::new(Line::from(input_display)).block(
        Block::default()
            .title(" Response ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(input_box, sections[2]);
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
