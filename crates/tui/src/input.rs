use std::path::Path;

use ignore::WalkBuilder;

/// Multi-line text input buffer with byte-safe cursor movement, history, and completion helpers.
#[derive(Debug, Default, Clone)]
pub struct InputBuffer {
    pub text: String,
    /// Cursor position as a character index (0..=chars.len()).
    pub cursor: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    pasted: Vec<(String, String)>,
    paste_seq: usize,
}

const PASTE_COLLAPSE_LINES: usize = 4;
const PASTE_COLLAPSE_CHARS: usize = 200;

impl InputBuffer {
    pub fn insert_char(&mut self, c: char) {
        let byte_idx = self.char_to_byte(self.cursor);
        self.text.insert(byte_idx, c);
        self.cursor += 1;
        self.history_idx = None;
    }

    pub fn insert_str(&mut self, s: &str) {
        let byte_idx = self.char_to_byte(self.cursor);
        self.text.insert_str(byte_idx, s);
        self.cursor += s.chars().count();
        self.history_idx = None;
    }

    /// Inserts pasted text, collapsing large blocks into a compact `[Pasted #N (...)]` pill
    /// that expands to the full content on submit.
    pub fn insert_paste(&mut self, raw: &str) {
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        let line_count = normalized.lines().count().max(1);
        let char_count = normalized.chars().count();

        if line_count >= PASTE_COLLAPSE_LINES || char_count > PASTE_COLLAPSE_CHARS {
            self.paste_seq += 1;
            let token = if line_count >= 2 {
                format!("[Pasted #{} ({} lines)]", self.paste_seq, line_count)
            } else {
                format!("[Pasted #{} ({} chars)]", self.paste_seq, char_count)
            };
            self.pasted.push((token.clone(), normalized));
            self.insert_str(&token);
        } else {
            self.insert_str(&normalized);
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end_byte = self.char_to_byte(self.cursor);
        // Delete an entire `[Pasted #...]` pill in one backspace when cursor is at its end.
        if let Some(pos) = self
            .pasted
            .iter()
            .position(|(tok, _)| self.text[..end_byte].ends_with(tok.as_str()))
        {
            let (tok, _) = self.pasted.remove(pos);
            let start_byte = end_byte - tok.len();
            self.text.replace_range(start_byte..end_byte, "");
            self.cursor -= tok.chars().count();
            return;
        }
        let start_byte = self.char_to_byte(self.cursor - 1);
        self.text.replace_range(start_byte..end_byte, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        let total = self.char_len();
        if self.cursor >= total {
            return;
        }
        let start_byte = self.char_to_byte(self.cursor);
        let end_byte = self.char_to_byte(self.cursor + 1);
        self.text.replace_range(start_byte..end_byte, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let total = self.char_len();
        if self.cursor < total {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.char_len();
    }

    pub fn take(&mut self) -> String {
        let (_, expanded) = self.take_expanded();
        expanded
    }

    /// Takes the current input, returning `(display_text_with_pills, expanded_full_text)`.
    pub fn take_expanded(&mut self) -> (String, String) {
        let display = std::mem::take(&mut self.text);
        let pasted = std::mem::take(&mut self.pasted);
        self.cursor = 0;
        self.history_idx = None;
        self.paste_seq = 0;

        let mut expanded = display.clone();
        for (token, content) in pasted {
            expanded = expanded.replacen(&token, &content, 1);
        }
        if !display.trim().is_empty() {
            self.history.push(display.clone());
        }
        (display, expanded)
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.pasted.clear();
        self.cursor = 0;
        self.history_idx = None;
        self.paste_seq = 0;
    }

    pub fn is_browsing_history(&self) -> bool {
        self.history_idx.is_some()
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next_idx = match self.history_idx {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next_idx);
        self.text = self.history[next_idx].clone();
        self.cursor = self.char_len();
    }

    pub fn history_next(&mut self) {
        let Some(curr) = self.history_idx else {
            return;
        };
        if curr + 1 >= self.history.len() {
            self.history_idx = None;
            self.text.clear();
            self.cursor = 0;
        } else {
            let next_idx = curr + 1;
            self.history_idx = Some(next_idx);
            self.text = self.history[next_idx].clone();
            self.cursor = self.char_len();
        }
    }

    /// Returns `(token_start_char_idx, token_str)` for the word immediately before the cursor.
    pub fn active_token(&self) -> (usize, String) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut start = self.cursor;
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let token: String = chars[start..self.cursor].iter().collect();
        (start, token)
    }

    /// Replaces the active token immediately before the cursor with `replacement`.
    pub fn replace_active_token(&mut self, replacement: &str) {
        let (start_char, _) = self.active_token();
        let start_byte = self.char_to_byte(start_char);
        let end_byte = self.char_to_byte(self.cursor);
        self.text.replace_range(start_byte..end_byte, replacement);
        self.cursor = start_char + replacement.chars().count();
    }

    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn line_count(&self) -> usize {
        self.text.split('\n').count().max(1)
    }

    /// Returns the number of display rows needed to render `text` inside a box
    /// of `width` usable columns, accounting for both explicit `\n` breaks and
    /// automatic word wrapping (CJK/wide chars occupy 2 columns).
    pub fn display_rows_for_width(&self, width: usize) -> usize {
        let width = width.max(1);
        let mut rows = 0usize;
        for line in self.text.split('\n') {
            let mut col = 0usize;
            for ch in line.chars() {
                if ch == '\t' {
                    col = (col / 4 + 1) * 4;
                } else {
                    col += char_width(ch);
                }
                if col > width {
                    rows += 1;
                    col = char_width(ch);
                }
            }
            rows += 1;
        }
        rows.max(1)
    }

    /// Returns `(row, col)` (0-based) of cursor inside wrapped/multiline text,
    /// accounting for automatic wrapping so the cursor lands on the correct cell.
    pub fn cursor_row_col(&self, width: usize) -> (u16, u16) {
        let width = width.max(1);
        let mut row: u16 = 0;
        let mut col: u16 = 0;
        let mut wrapped_col = 0usize;
        for (idx, ch) in self.text.chars().enumerate() {
            if idx == self.cursor {
                break;
            }
            if ch == '\n' {
                row += 1;
                col = 0;
                wrapped_col = 0;
            } else {
                let w = if ch == '\t' { 4 - (wrapped_col % 4) } else { char_width(ch) };
                if wrapped_col + w > width {
                    row += 1;
                    wrapped_col = w;
                    col = if ch == '\t' { 4 } else { w as u16 };
                } else {
                    wrapped_col += w;
                    col += w as u16;
                }
            }
        }
        (row, col)
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }
}

/// Display width of a single character (1 or 2 columns, CJK-aware).
fn char_width(c: char) -> usize {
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

/// Scans workspace files (respecting `.gitignore`, up to 1500 entries) for `@file` autocomplete.
pub fn scan_workspace_files(workspace_root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let walker = WalkBuilder::new(workspace_root)
        .hidden(false)
        .filter_entry(|e| {
            let name = e.file_name();
            name != ".git" && name != "target" && name != "node_modules"
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(workspace_root) {
            files.push(rel.display().to_string());
            if files.len() >= 1500 {
                break;
            }
        }
    }
    files.sort();
    files
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub insert: String,
    pub detail: String,
}

const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show keybinds and slash commands"),
    ("/mode", "Toggle BUILD / PLAN (read-only) mode"),
    ("/undo", "Revert last turn and restore modified files"),
    ("/redo", "Re-apply the last undone turn"),
    ("/compact", "Summarize conversation to save context"),
    ("/fork", "Fork current session into a new branch ID"),
    (
        "/sessions",
        "List or search saved sessions (/sessions [query])",
    ),
    ("/resume", "Pick a saved session to resume (/resume [id])"),
    ("/model", "Pick model or sign in to OpenAI/AGY (/model [id])"),
    ("/remora", "Open local Remora console link (API keys, routing, costs)"),
    ("/login", "Sign in with ChatGPT (OAuth), API keys, Codex CLI, or AGY"),
    (
        "/provider",
        "Show or switch provider (/provider <chatgpt|remora|openai|anthropic|gemini|ollama>)",
    ),
    ("/auto", "Toggle auto-approve for write/shell tools"),
    ("/permissions", "Show active config.toml permission rules"),
    ("/memory", "Show or clear persistent .manta/memory.md"),
    ("/skills", "Show discovered SKILL.md skills"),
    ("/commands", "Show custom .manta/commands/*.md commands"),
    ("/status", "Show session info, cost, checkpoints, and usage"),
    ("/copy", "Copy last assistant response to clipboard"),
    ("/select", "Select a message, code block, or tool box to expand/copy (Ctrl+E)"),
    ("/mouse", "Toggle mouse capture (ON = drag auto-copy & wheel scroll, OFF = terminal select)"),
    ("/doctor", "Check auth, providers, local backends, and workspace"),
    ("/clear", "Start a fresh session and clear history"),
    ("/exit", "Quit manta"),
];

const EXTERNAL_SUPPORTED_COMMANDS: &[&str] = &[
    "/help",
    "/mode",
    "/compact",
    "/sessions",
    "/resume",
    "/model",
    "/remora",
    "/login",
    "/status",
    "/copy",
    "/select",
    "/mouse",
    "/doctor",
    "/clear",
    "/exit",
];

pub fn compute_completions(
    input: &InputBuffer,
    workspace_files: &[String],
    custom_commands: &[String],
    is_external_backend: bool,
) -> Vec<CompletionItem> {
    let (start_char, token) = input.active_token();

    // Slash command completion only at the very start of the prompt
    if start_char == 0 && token.starts_with('/') {
        let lower = token.to_ascii_lowercase();
        let mut items: Vec<CompletionItem> = SLASH_COMMANDS
            .iter()
            .filter(|(cmd, _)| !is_external_backend || EXTERNAL_SUPPORTED_COMMANDS.contains(cmd))
            .filter(|(cmd, _)| cmd.starts_with(&lower))
            .map(|(cmd, desc)| CompletionItem {
                label: (*cmd).to_string(),
                insert: (*cmd).to_string(),
                detail: (*desc).to_string(),
            })
            .collect();

        if !is_external_backend {
            for name in custom_commands {
                let slash = format!("/{name}");
                if slash.starts_with(&lower) {
                    items.push(CompletionItem {
                        label: slash.clone(),
                        insert: slash,
                        detail: "custom command".to_string(),
                    });
                }
            }
        }
        return items;
    }

    // @file completion anywhere in the prompt
    if let Some(query) = token.strip_prefix('@') {
        let lower_q = query.to_ascii_lowercase();
        return workspace_files
            .iter()
            .filter(|path| lower_q.is_empty() || path.to_ascii_lowercase().contains(&lower_q))
            .take(8)
            .map(|path| CompletionItem {
                label: format!("@{path}"),
                insert: format!("@{path} "),
                detail: "file".to_string(),
            })
            .collect();
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_paste_collapses_into_pill_and_expands_on_submit() {
        let mut buf = InputBuffer::default();
        buf.insert_str("fix this: ");
        buf.insert_paste("line1\nline2\nline3\nline4\nline5");
        assert_eq!(buf.text, "fix this: [Pasted #1 (5 lines)]");

        let (display, expanded) = buf.take_expanded();
        assert_eq!(display, "fix this: [Pasted #1 (5 lines)]");
        assert_eq!(expanded, "fix this: line1\nline2\nline3\nline4\nline5");
    }

    #[test]
    fn short_paste_inserts_inline_and_backspace_deletes_pill_atomically() {
        let mut buf = InputBuffer::default();
        buf.insert_paste("short text");
        assert_eq!(buf.text, "short text");

        buf.clear();
        buf.insert_str("check ");
        buf.insert_paste(&"x".repeat(250));
        assert_eq!(buf.text, "check [Pasted #1 (250 chars)]");
        buf.backspace();
        assert_eq!(buf.text, "check ");
    }

    #[test]
    fn wrapped_cursor_moves_to_next_row_when_line_exceeds_width() {
        let mut buf = InputBuffer::default();
        // 10 chars exactly fits width 10 -> single row.
        buf.insert_str("aaaaa bbbb");
        assert_eq!(buf.cursor_row_col(10), (0, 10));
        assert_eq!(buf.display_rows_for_width(10), 1);

        // Append one more char -> wraps to second row.
        buf.insert_str("b");
        assert_eq!(buf.cursor_row_col(10), (1, 1));
        assert_eq!(buf.display_rows_for_width(10), 2);
    }

    #[test]
    fn wrapped_cursor_respects_explicit_newline() {
        let mut buf = InputBuffer::default();
        buf.insert_str("aaaaa\nbbbb");
        assert_eq!(buf.cursor_row_col(10), (1, 4));
        assert_eq!(buf.display_rows_for_width(10), 2);
    }

    #[test]
    fn wide_chars_count_two_columns_for_wrap() {
        let mut buf = InputBuffer::default();
        // 5 wide chars = 10 columns, width 10 -> exactly fits one row.
        buf.insert_str("한글한글한"); // 5 wide chars
        assert_eq!(buf.cursor_row_col(10), (0, 10));
        assert_eq!(buf.display_rows_for_width(10), 1);

        // One more wide char wraps to second row, occupying 2 columns.
        buf.insert_str("글");
        assert_eq!(buf.cursor_row_col(10), (1, 2));
        assert_eq!(buf.display_rows_for_width(10), 2);
    }
}
