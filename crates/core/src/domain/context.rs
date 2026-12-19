use std::path::{Path, PathBuf};

use base64::Engine as _;

use crate::types::{ImageAttachment, Message, Role};

const INSTRUCTION_FILENAMES: &[&str] = &["RUSTCODE.md", "AGENTS.md", "CLAUDE.md"];
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB

/// Discovers project instruction files (`RUSTCODE.md`, `AGENTS.md`, `CLAUDE.md`)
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

/// Loads persistent workspace memory from `<workspace>/.rustcode/memory.md` if present.
pub fn load_project_memory(workspace_root: &Path) -> String {
    let path = workspace_root.join(".rustcode").join("memory.md");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return String::new();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body = if trimmed.len() > MAX_MEMORY_BYTES {
        let cut = trimmed.floor_char_boundary(MAX_MEMORY_BYTES);
        format!("{}\n... (memory truncated)", &trimmed[..cut])
    } else {
        trimmed.to_string()
    };
    format!("# Project Memory (.rustcode/memory.md)\n{body}")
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
            if name.starts_with('.') && name != ".rustcode" && name != ".github" {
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

/// Rough token estimator (~4 chars/token + ~512 tokens per image) for context monitoring.
pub fn estimate_messages_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| {
            let tool_chars: usize = m
                .tool_calls
                .iter()
                .map(|tc| tc.name.len() + tc.arguments.to_string().len())
                .sum();
            let tool_imgs = m.tool_result.as_ref().map(|r| r.images.len()).unwrap_or(0);
            (m.content.len() + tool_chars) / 4 + 4 + (m.images.len() + tool_imgs) * 512
        })
        .sum()
}

/// Graduated tool-output pruning (OpenCode/Claude Code micro-compaction pattern).
/// Returns a lightweight projection of `messages` for LLM transmission without mutating
/// the lossless persisted history: stale `Role::Tool` outputs older than `keep_recent_user_turns`
/// exceeding `max_stale_chars` are replaced with concise stubs, and stale tool images are dropped.
pub fn prune_stale_tool_outputs(
    messages: &[Message],
    keep_recent_user_turns: usize,
    max_stale_chars: usize,
) -> Vec<Message> {
    // Identify the start index of the verbatim recent tail (last N user turns).
    let user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == Role::User).then_some(i))
        .collect();

    let cutoff_idx = if user_indices.len() > keep_recent_user_turns {
        user_indices[user_indices.len() - keep_recent_user_turns]
    } else {
        0
    };

    messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            if idx >= cutoff_idx || msg.role != Role::Tool {
                return msg.clone();
            }
            let mut cloned = msg.clone();
            let Some(res) = cloned.tool_result.as_mut() else {
                return cloned;
            };

            let dropped_imgs = res.images.len();
            if dropped_imgs > 0 {
                res.images.clear();
            }

            if res.output.len() > max_stale_chars {
                let original_len = res.output.len();
                let preview_end = res.output.floor_char_boundary(220.min(original_len));
                let preview = res.output[..preview_end].trim_end();
                res.output = format!(
                    "{preview}\n... [pruned {original_len} bytes of stale output from `{}`; re-run if needed]",
                    res.tool_name
                );
                cloned.content = res.output.clone();
            } else if dropped_imgs > 0 {
                res.output.push_str(&format!(
                    "\n[pruned {dropped_imgs} stale image(s) from `{}`]",
                    res.tool_name
                ));
                cloned.content = res.output.clone();
            }
            cloned
        })
        .collect()
}
