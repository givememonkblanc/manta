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
}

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

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end_byte = self.char_to_byte(self.cursor);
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
        let out = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.history_idx = None;
        if !out.trim().is_empty() {
            self.history.push(out.clone());
        }
        out
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.history_idx = None;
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

    /// Returns `(row, col)` (0-based) of cursor inside wrapped/multiline text.
    pub fn cursor_row_col(&self) -> (u16, u16) {
        let mut row: u16 = 0;
        let mut col: u16 = 0;
        for (idx, ch) in self.text.chars().enumerate() {
            if idx == self.cursor {
                break;
            }
            if ch == '\n' {
                row += 1;
                col = 0;
            } else {
                col += 1;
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
    ("/resume ", "Resume saved session by ID prefix"),
    ("/model ", "Switch active LLM model"),
    (
        "/provider ",
        "Switch provider (openai|anthropic|gemini|ollama)",
    ),
    ("/auto", "Toggle auto-approve for write/shell tools"),
    ("/permissions", "Show active config.toml permission rules"),
    ("/memory", "Show or clear persistent .rustcode/memory.md"),
    ("/skills", "Show discovered SKILL.md skills"),
    ("/commands", "Show custom .rustcode/commands/*.md commands"),
    ("/status", "Show session info, cost, checkpoints, and usage"),
    ("/clear", "Start a fresh session and clear history"),
    ("/exit", "Quit rustcode"),
];

pub fn compute_completions(
    input: &InputBuffer,
    workspace_files: &[String],
    custom_commands: &[String],
) -> Vec<CompletionItem> {
    let (start_char, token) = input.active_token();

    // Slash command completion only at the very start of the prompt
    if start_char == 0 && token.starts_with('/') {
        let lower = token.to_ascii_lowercase();
        let mut items: Vec<CompletionItem> = SLASH_COMMANDS
            .iter()
            .filter(|(cmd, _)| cmd.starts_with(&lower))
            .map(|(cmd, desc)| CompletionItem {
                label: (*cmd).to_string(),
                insert: (*cmd).to_string(),
                detail: (*desc).to_string(),
            })
            .collect();

        for name in custom_commands {
            let slash = format!("/{name}");
            if slash.starts_with(&lower) {
                items.push(CompletionItem {
                    label: slash.clone(),
                    insert: format!("{slash} "),
                    detail: "custom command".to_string(),
                });
            }
        }
        items.truncate(10);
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
