use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Lightweight Markdown + code block + unified diff renderer into `ratatui::text::Line`s.
pub fn render_markdown_lines(text: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut in_code_block = false;
    let mut code_lang = String::new();

    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if !in_code_block {
                in_code_block = true;
                code_lang = rest.trim().to_string();
                let header = if code_lang.is_empty() {
                    "┌─ code ─────────────────────────────".to_string()
                } else {
                    format!("┌─ {} ─────────────────────────────", code_lang)
                };
                lines.push(Line::from(Span::styled(
                    header,
                    Style::default().fg(Color::DarkGray),
                )));
            } else {
                in_code_block = false;
                code_lang.clear();
                lines.push(Line::from(Span::styled(
                    "└────────────────────────────────────".to_string(),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            continue;
        }

        if in_code_block {
            let style = if code_lang == "diff" {
                diff_line_style(raw)
            } else {
                Style::default().fg(Color::Rgb(210, 225, 245))
            };
            lines.push(Line::from(vec![
                Span::styled("│ ".to_string(), Style::default().fg(Color::DarkGray)),
                Span::styled(raw.to_string(), style),
            ]));
            continue;
        }

        if let Some(h1) = trimmed.strip_prefix("# ") {
            lines.push(Line::from(Span::styled(
                h1.to_string(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )));
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            lines.push(Line::from(Span::styled(
                h2.to_string(),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            lines.push(Line::from(Span::styled(
                h3.to_string(),
                Style::default()
                    .fg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD),
            )));
        } else if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let indent_len = raw.len() - trimmed.len();
            let mut spans = vec![Span::styled(
                format!("{}• ", " ".repeat(indent_len)),
                Style::default().fg(Color::Cyan),
            )];
            spans.extend(parse_inline_spans(bullet));
            lines.push(Line::from(spans));
        } else {
            lines.push(Line::from(parse_inline_spans(raw)));
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::raw(String::new())));
    }
    lines
}

pub fn render_diff_lines(diff: &str) -> Vec<Line<'static>> {
    diff.lines()
        .map(|l| Line::from(Span::styled(l.to_string(), diff_line_style(l))))
        .collect()
}

fn diff_line_style(line: &str) -> Style {
    if line.starts_with("+++") || line.starts_with("---") {
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with("@@") {
        Style::default().fg(Color::Cyan)
    } else if line.starts_with('+') {
        Style::default().fg(Color::Green)
    } else if line.starts_with('-') {
        Style::default().fg(Color::Red)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

/// Parses inline `` `code` `` and `**bold**` spans cleanly.
fn parse_inline_spans(line: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut buf = String::new();

    while i < chars.len() {
        if chars[i] == '`'
            && let Some(end_rel) = chars[(i + 1)..].iter().position(|&c| c == '`')
        {
            if !buf.is_empty() {
                spans.push(Span::raw(std::mem::take(&mut buf)));
            }
            let code: String = chars[(i + 1)..(i + 1 + end_rel)].iter().collect();
            spans.push(Span::styled(
                code,
                Style::default()
                    .fg(Color::LightYellow)
                    .bg(Color::Rgb(40, 44, 52)),
            ));
            i += end_rel + 2;
            continue;
        }

        if i + 1 < chars.len()
            && chars[i] == '*'
            && chars[i + 1] == '*'
            && let Some(end_rel) = find_double_star(&chars[(i + 2)..])
        {
            if !buf.is_empty() {
                spans.push(Span::raw(std::mem::take(&mut buf)));
            }
            let bold: String = chars[(i + 2)..(i + 2 + end_rel)].iter().collect();
            spans.push(Span::styled(
                bold,
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
            i += end_rel + 4;
            continue;
        }

        buf.push(chars[i]);
        i += 1;
    }

    if !buf.is_empty() {
        spans.push(Span::raw(buf));
    }
    if spans.is_empty() {
        spans.push(Span::raw(String::new()));
    }
    spans
}

fn find_double_star(slice: &[char]) -> Option<usize> {
    (0..slice.len().saturating_sub(1)).find(|&idx| slice[idx] == '*' && slice[idx + 1] == '*')
}
