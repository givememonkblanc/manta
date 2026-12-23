use std::path::{Path, PathBuf};

use base64::Engine as _;

use crate::types::{ImageAttachment, Message, Role};

const INSTRUCTION_FILENAMES: &[&str] = &["MANTA.md", "RUSTCODE.md", "AGENTS.md", "CLAUDE.md"];
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB

/// Discovers project instruction files (`MANTA.md`, `RUSTCODE.md`, `AGENTS.md`, `CLAUDE.md`)
/// walking upward from `workspace_root` to the git root (or filesystem root).
pub fn discover_instruction_files(workspace_root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut current = Some(workspace_root.to_path_buf());
    while let Some(dir) = current {
        dirs.push(dir.clone());
        if dir.join(".git").exists() {
            break;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    dirs.reverse();

    let mut found = Vec::new();
    for dir in dirs {
        for name in INSTRUCTION_FILENAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found
}

/// Loads and concatenates discovered instruction files into a single prompt section.
pub fn load_project_instructions(workspace_root: &Path) -> String {
    let files = discover_instruction_files(workspace_root);
    let mut sections = Vec::new();
    for path in files {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                sections.push(format!(
                    "# Project Instructions ({})\n{}",
                    path.display(),
                    trimmed
                ));
            }
        }
    }
    sections.join("\n\n")
}

const MAX_MEMORY_BYTES: usize = 16_000;

/// Loads persistent workspace memory from `<workspace>/.manta/memory.md` (or legacy `.rustcode/memory.md`) if present.
pub fn load_project_memory(workspace_root: &Path) -> String {
    project_memory_for(workspace_root, "")
}

pub(crate) fn project_memory_for(workspace_root: &Path, query: &str) -> String {
    use std::io::Read;

    let Ok(root) = workspace_root.canonicalize() else {
        return String::new();
    };
    let Some((rel, path)) = [".manta/memory.md", ".rustcode/memory.md"]
        .into_iter()
        .find_map(|rel| {
            let p = root.join(rel).canonicalize().ok()?;
            (p.starts_with(&root) && p.is_file()).then_some((rel, p))
        })
    else {
        return String::new();
    };
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    // Bound the scan separately from the amount admitted to the prompt.
    if file.take(1024 * 1024).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body = Focus::new([query]).excerpt(trimmed, MAX_MEMORY_BYTES);
    format!("# Project Memory ({rel})\n{body}")
}

const IGNORED_MAP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".cache",
    ".playwright-mcp",
];

/// Builds a concise, bounded repository layout map (depth <= 3, <= `max_entries` items)
/// injected into the system prompt so the agent immediately understands project structure.
pub fn build_repo_map(workspace_root: &Path, max_entries: usize) -> String {
    let mut entries = Vec::new();
    collect_repo_map(workspace_root, 0, 3, max_entries, &mut entries);
    if entries.is_empty() {
        return String::new();
    }
    let truncated = if entries.len() >= max_entries {
        "\n... (truncated; use `glob_files` or `grep_search` for more)"
    } else {
        ""
    };
    format!(
        "# Workspace Map ({})\n{}{}",
        workspace_root.display(),
        entries.join("\n"),
        truncated
    )
}

fn collect_repo_map(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    max_entries: usize,
    out: &mut Vec<String>,
) {
    if depth > max_depth || out.len() >= max_entries {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<(String, PathBuf, bool)> = read_dir
        .flatten()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_symlink() {
                return None;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = ft.is_dir();
            if is_dir && IGNORED_MAP_DIRS.contains(&name.as_str()) {
                return None;
            }
            if name.starts_with('.')
                && name != ".manta"
                && name != ".rustcode"
                && name != ".github"
            {
                return None;
            }
            Some((name, e.path(), is_dir))
        })
        .collect();
    // Directories first, then files, lexicographically.
    children.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

    let indent = "  ".repeat(depth);
    for (name, path, is_dir) in children {
        if out.len() >= max_entries {
            break;
        }
        if is_dir {
            out.push(format!("{indent}{name}/"));
            collect_repo_map(&path, depth + 1, max_depth, max_entries, out);
        } else {
            out.push(format!("{indent}{name}"));
        }
    }
}

const MAX_PROMPT_IMAGES: usize = 8;

/// Scans a user prompt for `@path/to/image.(png|jpg|jpeg|webp|gif)` mentions and
/// loads existing image files as base64 `ImageAttachment`s for multimodal providers.
pub fn extract_image_attachments(workspace_root: &Path, input: &str) -> Vec<ImageAttachment> {
    let mut attachments = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for token in input.split_whitespace() {
        if attachments.len() >= MAX_PROMPT_IMAGES {
            break;
        }
        let Some(raw) = token.strip_prefix('@') else {
            continue;
        };
        let cleaned = raw.trim_matches(|c: char| {
            matches!(
                c,
                ',' | ';' | ')' | ']' | '}' | '"' | '\'' | '.' | '?' | '!' | ':'
            )
        });
        let Some(mime_type) = image_mime_for_path(cleaned) else {
            continue;
        };

        let path = if Path::new(cleaned).is_absolute() {
            PathBuf::from(cleaned)
        } else {
            workspace_root.join(cleaned)
        };

        let Ok(canon) = path.canonicalize() else {
            continue;
        };
        if !seen.insert(canon.clone()) {
            continue;
        }

        let Ok(meta) = std::fs::metadata(&canon) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&canon) {
            let base64_data = base64::engine::general_purpose::STANDARD.encode(bytes);
            attachments.push(ImageAttachment {
                label: cleaned.to_string(),
                mime_type: mime_type.to_string(),
                base64_data,
            });
        }
    }
    attachments
}

fn image_mime_for_path(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// Approximate input cost in UTF-8 bytes / 4, plus framing and image allowances.
/// Count the provider-facing tool output once, even if mirrored in Message.content.
pub fn estimate_messages_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| {
            let calls: usize = m
                .tool_calls
                .iter()
                .map(|tc| tc.id.len() + tc.name.len() + tc.arguments.to_string().len() + 16)
                .sum();
            let (text, images) = m.tool_result.as_ref().map_or((m.content.len(), 0), |r| {
                (r.tool_call_id.len() + r.output.len(), r.images.len())
            });
            (text + calls).div_ceil(4) + 4 + (m.images.len() + images) * 512
        })
        .sum()
}

/// Search only the caller's session. Keep the query bounded even for pasted source.
#[derive(Default)]
pub(crate) struct Focus(Vec<String>);

impl Focus {
    pub(crate) fn new<'a>(prompts: impl IntoIterator<Item = &'a str>) -> Self {
        let mut terms = Vec::new();
        for term in prompts
            .into_iter()
            .flat_map(|p| p.split(|c: char| !c.is_alphanumeric() && c != '_'))
        {
            if !(3..=96).contains(&term.len()) {
                continue;
            }
            let term = term.to_ascii_lowercase();
            if !terms.contains(&term) {
                terms.push(term);
            }
            if terms.len() == 16 {
                break;
            }
        }
        Self(terms)
    }

    // Distinct query matches, weighted toward specific identifiers over short words.
    fn hits(&self, text: &str) -> (usize, usize) {
        let text = text.to_ascii_lowercase();
        let mut best = (0, 0);
        let mut score = 0;
        for term in &self.0 {
            if let Some(pos) = text.find(term) {
                score += term.len();
                if term.len() > best.0 {
                    best = (term.len(), pos);
                }
            }
        }
        (score, best.1)
    }

    pub(crate) fn score(&self, text: &str) -> usize {
        self.hits(text).0
    }

    /// Keep provenance at the head, a matching window and the final diagnostic.
    pub(crate) fn excerpt(&self, text: &str, bytes: usize) -> String {
        if text.len() <= bytes {
            return text.to_owned();
        }
        if bytes < 128 {
            return text[..text.floor_char_boundary(bytes)].to_owned();
        }
        let mut best = (0, 0);
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            let (score, pos) = self.hits(line);
            if score > best.0 {
                best = (score, offset + pos);
            }
            offset += line.len();
        }
        let marker = format!("\n... [pruned {} bytes to excerpts] ...\n", text.len());
        let available = bytes.saturating_sub(2 * marker.len());
        let head = text.floor_char_boundary(available / 4);
        let tail = text.ceil_char_boundary(text.len() - available / 4);
        let mid = available / 2;
        let start =
            text.floor_char_boundary(best.1.saturating_sub(mid / 3).clamp(head, tail - mid));
        let end = text.floor_char_boundary(start + mid);
        let mut out = text[..head].to_owned();
        if start > head {
            out.push_str(&marker);
        }
        out.push_str(&text[start..end]);
        if end < tail {
            out.push_str(&marker);
        }
        out.push_str(&text[tail..]);
        out
    }
}

/// Keep recent turns verbatim and retrieve excerpts from older tool results.
pub fn prune_stale_tool_outputs(
    messages: &[Message],
    keep_recent_user_turns: usize,
    max_stale_chars: usize,
) -> Vec<Message> {
    let focus = Focus::new(
        messages
            .iter()
            .rev()
            .filter(|m| m.role == Role::User)
            .take(1)
            .map(|m| m.content.as_str()),
    );
    project_history(messages, keep_recent_user_turns, max_stale_chars, &focus)
}

pub(crate) fn project_history(
    messages: &[Message],
    keep: usize,
    max_bytes: usize,
    focus: &Focus,
) -> Vec<Message> {
    let cutoff = if keep == 0 {
        messages.len()
    } else {
        messages
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, m)| m.role == Role::User)
            .nth(keep - 1)
            .map_or(0, |(i, _)| i)
    };
    let mut projected = messages.to_vec();
    // Only replace identical successful reads. Keep every call/result pair and the newest body.
    let mut seen = std::collections::HashSet::new();
    for (i, m) in projected.iter_mut().enumerate().rev() {
        // Turns can be evicted independently, so never point across a turn boundary.
        if m.role == Role::User {
            seen.clear();
        }
        let Some(r) = m.tool_result.as_mut() else {
            continue;
        };
        let stale = i < cutoff;
        let duplicate = r.tool_name == "read_file"
            && !r.is_error
            && r.exit_code.is_none_or(|code| code == 0)
            && r.images.is_empty()
            && r.output.len() > 512
            && !seen.insert(messages[i].tool_result.as_ref().unwrap().output.as_str());
        if duplicate {
            r.output = "[Identical read_file output appears later in this request]".into();
        } else if stale && r.output.len() > max_bytes {
            r.output = focus.excerpt(&r.output, 768.min(max_bytes));
        }
        if stale && !r.images.is_empty() {
            r.output
                .push_str(&format!("\n[pruned {} stale image(s)]", r.images.len()));
            r.images.clear();
        }
        m.content.clone_from(&r.output);
    }
    projected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_retrieves_matching_section_and_reflects_edits_and_removal() {
        let root = std::env::temp_dir().join(format!("manta-memory-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let file = root.join(".rustcode/memory.md");
        let pad = "무관한 기록\n".repeat(2_000);
        std::fs::write(&file, format!("{pad}RELEASE_PORT = 8086\n{pad}")).unwrap();
        let memory = project_memory_for(&root, "release_port");
        assert!(memory.contains("RELEASE_PORT = 8086") && memory.len() <= MAX_MEMORY_BYTES + 50);
        std::fs::write(&file, "changed").unwrap();
        assert!(load_project_memory(&root).ends_with("changed"));
        std::fs::remove_file(&file).unwrap();
        assert!(load_project_memory(&root).is_empty());
        #[cfg(unix)]
        {
            let outside = root.join("other");
            std::fs::write(&outside, "private").unwrap();
            let child = root.join("child");
            std::fs::create_dir_all(child.join(".rustcode")).unwrap();
            std::os::unix::fs::symlink(&outside, child.join(".rustcode/memory.md")).unwrap();
            assert!(load_project_memory(&child).is_empty());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
