use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};

use crate::app::{ChatEntry, ToolRunStatus, TuiApp};
use crate::markdown::render_markdown_lines;

pub(crate) fn draw_chat_pane(frame: &mut Frame, app: &TuiApp, area: Rect) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let inner_height = area.height.saturating_sub(2) as usize;
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let mut selected_visual_range: Option<(usize, usize)> = None;
    let mut visual_cursor: usize = 0;

    for (entry_idx, entry) in app.entries.iter().enumerate() {
        let is_selected = app.selected_entry == Some(entry_idx);
        let is_expanded = app.expand_tools || app.expanded_entries.contains(&entry_idx);
        let entry_line_start = lines.len();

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
            }
            ChatEntry::Assistant(text) => {
                lines.push(Line::from(Span::styled(
                    "manta ▸",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )));
                lines.extend(render_markdown_lines(text));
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
                let visible_limit = if is_expanded {
                    output_lines.len().max(40)
                } else if *status == ToolRunStatus::Running || *status == ToolRunStatus::Error {
                    8
                } else {
                    4
                };
                let tail_start = output_lines.len().saturating_sub(visible_limit);
                if tail_start > 0 {
                    lines.push(Line::from(Span::styled(
                        format!(
                            "    │ ... ({tail_start} lines hidden, Ctrl+O or Ctrl+E+Space to expand)"
                        ),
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
            }
            ChatEntry::SystemNotice(msg) => {
                let mut md = render_markdown_lines(msg);
                for l in &mut md {
                    l.spans
                        .insert(0, Span::styled("ℹ ", Style::default().fg(Color::Cyan)));
                }
                lines.extend(md);
            }
        }

        if is_selected {
            let gutter_style = Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD);
            for line in &mut lines[entry_line_start..] {
                line.spans.insert(0, Span::styled("▌ ", gutter_style));
            }
        }

        let start_vis = visual_cursor;
        for line in &lines[entry_line_start..] {
            visual_cursor += cached_wrapped_line_count(app, line, inner_width as u16);
        }
        if is_selected {
            selected_visual_range = Some((start_vis, visual_cursor));
        }

        if entry_idx + 1 < app.entries.len() {
            lines.push(Line::from(Span::raw(String::new())));
            visual_cursor += 1;
        }
    }

    let max_scroll = visual_cursor.saturating_sub(inner_height) as u16;
    app.max_scroll.set(max_scroll);
    let clamped_offset = app.scroll_from_bottom.min(max_scroll);
    let scroll_y = if let Some((sel_start, sel_end)) = selected_visual_range {
        let base = max_scroll.saturating_sub(clamped_offset) as usize;
        if sel_start < base {
            sel_start.min(max_scroll as usize) as u16
        } else if sel_end > base + inner_height {
            sel_end.saturating_sub(inner_height).min(max_scroll as usize) as u16
        } else {
            base as u16
        }
    } else {
        max_scroll.saturating_sub(clamped_offset)
    };

    let (title, border_color) = if let Some(idx) = app.selected_entry {
        (
            format!(
                " Conversation [SELECT #{}/{} — Space:Expand  c:Copy  b:Code  Esc:Back] ",
                idx + 1,
                app.entries.len()
            ),
            Color::Cyan,
        )
    } else if clamped_offset > 0 {
        (
            format!(" Conversation [scroll +{}] ", clamped_offset),
            Color::DarkGray,
        )
    } else {
        (" Conversation ".to_string(), Color::DarkGray)
    };

    let chat = Paragraph::new(lines)
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color)),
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

/// `wrapped_line_count` with a per-app cache. The rendered row count for a given
/// `(line_text, width)` is deterministic, so we only allocate a `Buffer` and render
/// once per unique line instead of once per frame.
fn cached_wrapped_line_count(app: &TuiApp, line: &Line, width: u16) -> usize {
    let key = (line_text(line), width);
    let mut cache = app.wrapped_count_cache.borrow_mut();
    if let Some(&v) = cache.get(&key) {
        return v;
    }
    let v = wrapped_line_count(line, width);
    cache.insert(key, v);
    v
}

/// Extracts the full text of a `Line` for use as a cache key. This matches the
/// concatenation of all spans' content, which is what `Paragraph` renders.
fn line_text(line: &Line) -> String {
    let mut s = String::new();
    for span in &line.spans {
        s.push_str(&span.content);
    }
    s
}

/// Number of visual rows a [`Line`] occupies when rendered with
/// `Paragraph::wrap(Wrap { trim: false })` at the given width.
///
/// Renders `[line, sentinel]` via ratatui's own `Paragraph` and reads the sentinel's
/// row index so blank lines, whitespace-only wrapped rows, and CJK wide characters
/// all match the exact row count drawn by `draw_chat_pane`.
fn wrapped_line_count(line: &Line, width: u16) -> usize {
    if width == 0 {
        return 0;
    }
    if line.width() == 0 {
        return 1;
    }
    let est = if width <= 2 {
        line.width() + 4
    } else {
        (line.width() / width as usize).saturating_mul(2) + 16
    };
    let height = est.clamp(4, 4096) as u16;
    let mut buf = ratatui::buffer::Buffer::empty(Rect::new(0, 0, width, height));
    let para = Paragraph::new(vec![line.clone(), Line::from("X")]).wrap(Wrap { trim: false });
    para.render(Rect::new(0, 0, width, height), &mut buf);
    (0..height)
        .rfind(|&y| buf.cell((0, y)).is_some_and(|c| c.symbol() == "X"))
        .map(|y| y as usize)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    use ratatui::widgets::{Paragraph, Widget, Wrap};

    use super::{cached_wrapped_line_count, wrapped_line_count};

    /// Renders a single `Line` followed by a sentinel via `Paragraph::wrap(Wrap { trim: false })`
    /// and returns the exact visual row count (including blank/whitespace rows).
    fn rendered_rows(line: &Line, width: u16) -> usize {
        let height = 4096;
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        let para = Paragraph::new(vec![line.clone(), Line::from("X")])
            .wrap(Wrap { trim: false });
        para.render(Rect::new(0, 0, width, height), &mut buf);
        (0..height)
            .rfind(|&y| buf.cell((0, y)).is_some_and(|c| c.symbol() == "X"))
            .map(|y| y as usize)
            .unwrap_or(1)
    }

    #[test]
    fn wrapped_count_counts_blank_and_whitespace_lines_like_ratatui() {
        assert_eq!(wrapped_line_count(&Line::from(""), 20), 1);
        assert_eq!(
            wrapped_line_count(&Line::from("   "), 20),
            rendered_rows(&Line::from("   "), 20)
        );
        assert_eq!(
            wrapped_line_count(&Line::from("     "), 3),
            rendered_rows(&Line::from("     "), 3)
        );
    }

    #[test]
    fn wrapped_count_matches_render_for_short_line() {
        let line = Line::from("hello world");
        assert_eq!(wrapped_line_count(&line, 20), 1);
        assert_eq!(rendered_rows(&line, 20), 1);
    }

    #[test]
    fn wrapped_count_matches_render_for_long_line() {
        let line = Line::from("hello world this is a long line that wraps");
        assert_eq!(wrapped_line_count(&line, 10), rendered_rows(&line, 10));
    }

    #[test]
    fn wrapped_count_matches_render_for_wide_chars() {
        let line = Line::from("한국어 테스트 문장입니다");
        assert_eq!(wrapped_line_count(&line, 10), rendered_rows(&line, 10));
    }

    /// Fuzz-style comparison: for many inputs and widths, the hand-rolled reflow
    /// must match the number of rows ratatui actually renders. This catches subtle
    /// `WordWrapper` re-implementation mismatches.
    #[test]
    fn wrapped_count_matches_render_across_many_inputs() {
        let inputs = [
            "",
            " ",
            "   ",
            "a",
            "hello world",
            "hello world this is a long line that wraps",
            "한국어 테스트 문장입니다",
            "컴퓨터上で文字を扱う場合、典型的には文字による通信を行う場合にその両端点では、",
            "a b c d e f g h i j",
            "  leading and trailing  ",
            "word\nwith\nnewlines",
            &"a".repeat(100),
            "The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs.",
            "😀 emoji test 🎉 with wide chars",
            "A very long singlewordthathastobeBrokenBecauseItDoesNotFit",
            "  indented code block line     with    multiple    spaces",
        ];
        for input in inputs {
            for width in [1u16, 2, 3, 5, 8, 10, 16, 20, 30, 40, 60] {
                let line = Line::from(input);
                let got = wrapped_line_count(&line, width);
                let want = rendered_rows(&line, width);
                assert_eq!(got, want, "mismatch for input {input:?} at width {width}");
            }
        }
    }

    /// The cache must return the same count on repeated calls for the same
    /// `(line, width)`, so re-draws don't re-allocate a `Buffer` per line.
    #[test]
    fn wrapped_count_cache_reuses_results() {
        use crate::app::{TuiApp, TuiMeta};

        let app = TuiApp::new(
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

        let line = Line::from("hello world this is a long line that wraps");
        let width = 10;
        let first = cached_wrapped_line_count(&app, &line, width);
        assert_eq!(first, wrapped_line_count(&line, width));
        assert_eq!(app.wrapped_count_cache.borrow().len(), 1);

        // Second call hits the cache (does not grow the map).
        let second = cached_wrapped_line_count(&app, &line, width);
        assert_eq!(second, first);
        assert_eq!(app.wrapped_count_cache.borrow().len(), 1);
    }

    /// Verifies `draw_chat_pane` keeps the very bottom message visible even after
    /// many multi-paragraph Markdown + Korean replies containing blank lines.
    #[test]
    fn bottom_of_chat_is_visible_when_pinned_to_latest() {
        use crate::app::{ChatEntry, TuiApp, TuiMeta};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = TuiApp::new(
            TuiMeta {
                provider: "test".into(),
                model: "test".into(),
                session_id: "test-session".into(),
                workspace: "/tmp".into(),
                git_branch: None,
                mode: rustcode_core::AgentMode::Build,
                auto_approve: false,
                context_window: 128_000,
            },
            Vec::new(),
        );
        app.entries.clear();
        for i in 0..8 {
            app.entries.push(ChatEntry::User(format!(
                "질문 {i}: 긴 한국어 메시지가 여러 줄로 감겨서 내려갈 때 하단이 잘리지 않아야 합니다."
            )));
            app.entries.push(ChatEntry::Assistant(format!(
                "첫 번째 문단입니다.\n\n두 번째 문단입니다.\n\n```rust\nfn demo_{i}() {{}}\n```\n\n세 번째 요약 문단입니다."
            )));
        }
        app.entries.push(ChatEntry::Assistant(
            "마지막 답변 첫 줄\n\nFINAL_BOTTOM_VISIBLE".into(),
        ));

        let area = Rect::new(0, 0, 62, 20);
        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                super::draw_chat_pane(frame, &app, area);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let last_row = area.y + area.height - 2;
        let last_row_text: String = (1..area.width - 1)
            .map(|x| buf.cell((x, last_row)).map(|c| c.symbol()).unwrap_or(""))
            .collect();
        assert!(
            last_row_text.contains("FINAL_BOTTOM_VISIBLE"),
            "newest bottom line was cut off! last interior row {last_row} contained: {last_row_text:?}"
        );
    }
}
