//! What compaction must not lose. Collected from the messages themselves, never by the model,
//! and kept in the ledger so repeated compactions add to it instead of rewriting it.
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::context::Focus;
use crate::types::{Message, Role, ToolCall};

pub(super) const MARKER: &str = "[Session context compacted]";
pub(super) const ACCEPTANCE_FAILED: &str = "The requested acceptance check failed. Diagnose its output and repair the work. Keep the acceptance criteria intact. The same command will be checked again before completion.";

const RECENT_FILES: usize = 20;
const MAX_REQUEST_BYTES: usize = 4_000;
const MAX_VIEW_BYTES: usize = 56_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Carried {
    /// Every user request in order, word for word.
    pub requests: Vec<String>,
    /// Every file a file tool changed, latest last.
    pub edited: Vec<String>,
    /// The last files read or changed, latest last.
    pub recent: Vec<String>,
    /// One summary per compaction, each covering only its own stretch.
    pub checkpoints: Vec<String>,
    /// Where the removed messages were saved in full.
    pub archive: Option<String>,
}

fn touch(list: &mut Vec<String>, path: &str) {
    list.retain(|known| known != path);
    list.push(path.to_owned());
}

fn paths(call: &ToolCall, root: &Path) -> Vec<String> {
    let args = &call.arguments;
    let named: Vec<&str> = if call.name == "apply_patch" {
        args["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|op| op["path"].as_str())
            .collect()
    } else {
        args["path"].as_str().into_iter().collect()
    };
    named
        .into_iter()
        .map(|path| {
            let path = Path::new(path);
            let path = path.strip_prefix(root).unwrap_or(path);
            path.strip_prefix(".").unwrap_or(path).display().to_string()
        })
        .collect()
}

/// Newest entries that fit, returned oldest first, with the number left out.
fn newest(items: &[String], budget: usize) -> (&[String], usize) {
    let mut used = 0;
    let kept = items
        .iter()
        .rev()
        .take_while(|item| {
            used += item.len() + 8;
            used <= budget
        })
        .count();
    (&items[items.len() - kept..], items.len() - kept)
}

impl Carried {
    pub fn is_empty(&self) -> bool {
        self.requests.is_empty() && self.checkpoints.is_empty()
    }

    pub(super) fn record(&mut self, messages: &[Message], root: &Path) {
        for (index, message) in messages.iter().enumerate() {
            if message.role == Role::User && message.content != ACCEPTANCE_FAILED {
                let mut text = message.content.trim().to_owned();
                if !message.images.is_empty() {
                    text.push_str(&format!(" [{} image(s) attached]", message.images.len()));
                }
                if !text.is_empty() {
                    self.requests.push(text);
                }
            }
            for call in &message.tool_calls {
                let edits = matches!(
                    call.name.as_str(),
                    "write_file" | "edit_file" | "apply_patch"
                );
                if !edits && !matches!(call.name.as_str(), "read_file" | "read_image") {
                    continue;
                }
                // Call ids can repeat across turns, so look only at this call's own group.
                let succeeded = messages[index + 1..]
                    .iter()
                    .take_while(|m| m.role == Role::Tool)
                    .filter_map(|m| m.tool_result.as_ref())
                    .any(|result| result.tool_call_id == call.id && !result.is_error);
                if !succeeded {
                    continue;
                }
                for path in paths(call, root) {
                    touch(&mut self.recent, &path);
                    if edits {
                        touch(&mut self.edited, &path);
                    }
                }
            }
        }
        let extra = self.recent.len().saturating_sub(RECENT_FILES);
        self.recent.drain(..extra);
    }

    /// The text the next model reads. `limit` is the context limit in tokens.
    pub(super) fn render(&self, limit: usize) -> String {
        // At most a third of the context, at four bytes a token.
        let budget = MAX_VIEW_BYTES.min(limit.saturating_mul(4) / 3);
        let whole = Focus::new(std::iter::empty());
        let mut out = String::new();

        // The first request states the goal, so it stays even when later ones fill the space.
        let shown: Vec<String> = self
            .requests
            .iter()
            .map(|text| whole.excerpt(text, MAX_REQUEST_BYTES.min(budget / 8)))
            .collect();
        if let Some((first, rest)) = shown.split_first() {
            out.push_str("## User requests, word for word, oldest first\n");
            out.push_str(&format!("- {first}\n"));
            let (kept, omitted) = newest(rest, (budget * 2 / 5).saturating_sub(first.len()));
            if omitted > 0 {
                out.push_str(&format!("- ({omitted} earlier request(s) left out here)\n"));
            }
            for text in kept {
                out.push_str(&format!("- {text}\n"));
            }
        }

        let mut list = |title: &str, files: &[String], budget: usize| {
            let (kept, omitted) = newest(files, budget);
            if files.is_empty() {
                return;
            }
            out.push_str(&format!("\n## {title}, latest first\n"));
            for path in kept.iter().rev() {
                out.push_str(&format!("- {path}\n"));
            }
            if omitted > 0 {
                out.push_str(&format!("- ({omitted} older file(s) left out here)\n"));
            }
        };
        list(
            "Files changed with file tools (shell changes are not tracked)",
            &self.edited,
            budget / 6,
        );
        let read: Vec<String> = self
            .recent
            .iter()
            .filter(|path| !self.edited.contains(path))
            .cloned()
            .collect();
        list("Other files read recently", &read, budget / 24);

        if let Some((last, earlier)) = self.checkpoints.split_last() {
            out.push_str("\n## Checkpoints, oldest first. A later one overrides an earlier one\n");
            let last = whole.excerpt(last, budget / 4);
            let (kept, omitted) = newest(earlier, (budget * 7 / 20).saturating_sub(last.len()));
            if omitted > 0 {
                out.push_str(&format!(
                    "({omitted} earlier checkpoint(s) left out here)\n"
                ));
            }
            for (index, text) in kept.iter().chain(std::iter::once(&last)).enumerate() {
                out.push_str(&format!(
                    "\n### Checkpoint {}\n{}\n",
                    omitted + index + 1,
                    text.trim()
                ));
            }
        }
        if let Some(path) = &self.archive {
            out.push_str(&format!(
                "\nThe removed messages are saved in full, one JSON object per line: {path}\n"
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ToolResult;

    fn turn(name: &str, args: serde_json::Value, is_error: bool) -> Vec<Message> {
        vec![
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "same-id".into(),
                    name: name.into(),
                    arguments: args,
                }],
            ),
            Message::tool(ToolResult {
                tool_call_id: "same-id".into(),
                tool_name: name.into(),
                output: String::new(),
                is_error,
                exit_code: None,
                images: vec![],
            }),
        ]
    }

    #[test]
    fn files_come_from_successful_file_tools_only() {
        let path = |p: &str| serde_json::json!({"path": p});
        let mut history = turn("edit_file", path("/repo/src/a.rs"), false);
        history.extend(turn("write_file", path("failed.rs"), true));
        history.extend(turn(
            "apply_patch",
            serde_json::json!({"operations": [{"path": "./b.rs"}, {"path": "c.rs"}]}),
            false,
        ));
        history.extend(turn("read_file", path("only_read.rs"), false));
        history.extend(turn(
            "run_command",
            serde_json::json!({"command": "cat x.rs"}),
            false,
        ));
        history.extend(turn("edit_file", path("src/a.rs"), false));
        let mut carried = Carried::default();
        carried.record(&history, Path::new("/repo"));
        assert_eq!(carried.edited, ["b.rs", "c.rs", "src/a.rs"]);
        assert_eq!(carried.recent, ["b.rs", "c.rs", "only_read.rs", "src/a.rs"]);
        for i in 0..30 {
            carried.record(
                &turn("read_file", path(&format!("r{i}")), false),
                Path::new("/repo"),
            );
        }
        assert_eq!(carried.recent.len(), RECENT_FILES);
        assert_eq!(carried.edited.len(), 3);
    }

    #[test]
    fn a_long_session_stays_bounded_and_says_what_it_left_out() {
        let mut carried = Carried::default();
        let mut history = vec![Message::user("the goal")];
        history.extend((0..400).map(|i| Message::user(format!("요청 {i} {}", "가".repeat(300)))));
        history.push(Message::user(ACCEPTANCE_FAILED));
        carried.record(&history, Path::new("/repo"));
        carried.edited = (0..5_000).map(|i| format!("src/file_{i}.rs")).collect();
        carried.checkpoints = (0..40)
            .map(|i| format!("cp{i} {}", "x".repeat(3_000)))
            .collect();
        assert_eq!(carried.requests.len(), 401);
        for limit in [1_000, 8_000, 120_000] {
            let view = carried.render(limit);
            assert!(
                view.len() <= MAX_VIEW_BYTES.min(limit * 4 / 3) + 1_000,
                "{limit}"
            );
            for fact in [
                "the goal",
                "요청 399",
                "src/file_4999.rs",
                "cp39",
                "left out here",
            ] {
                assert!(view.contains(fact), "{limit} {fact}");
            }
        }
    }
}
