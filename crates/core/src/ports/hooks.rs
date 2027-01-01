use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use tokio::process::Command;

use crate::config::{HookEvent, HookRule, wildcard_match};

/// Pluggable post-edit listener invoked after `write_file` / `edit_file` succeeds.
/// Used by both shell hooks (`[[hooks]]`) and LSP diagnostics (`crates/lsp`).
#[async_trait]
pub trait PostEditListener: Send + Sync {
    async fn on_file_edited(&self, path: &Path, workspace_root: &Path) -> Option<String>;
}

/// Executes matching `post_edit` shell hooks configured in `config.toml`.
pub struct ShellHookRunner {
    rules: Vec<HookRule>,
}

impl ShellHookRunner {
    pub fn new(rules: Vec<HookRule>) -> Self {
        let filtered = rules
            .into_iter()
            .filter(|r| r.event == HookEvent::PostEdit)
            .collect();
        Self { rules: filtered }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

const MAX_HOOK_OUTPUT_BYTES: usize = 16 * 1024;

/// Safely quotes a file path for substitution into a shell command template so filenames
/// containing spaces, quotes, semicolons, or `$(...)` cannot execute arbitrary commands.
pub(crate) fn shell_quote_path(path: &str) -> String {
    if cfg!(target_os = "windows") {
        let escaped = path.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        let escaped = path.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

fn truncate_hook_output(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim();
    if trimmed.len() <= MAX_HOOK_OUTPUT_BYTES {
        return trimmed.to_string();
    }
    let cut = trimmed.floor_char_boundary(MAX_HOOK_OUTPUT_BYTES);
    format!(
        "{}\n... (hook output truncated at {} bytes)",
        &trimmed[..cut],
        MAX_HOOK_OUTPUT_BYTES
    )
}

#[async_trait]
impl PostEditListener for ShellHookRunner {
    async fn on_file_edited(&self, path: &Path, workspace_root: &Path) -> Option<String> {
        // Tools may return a canonical Windows path with a verbatim prefix,
        // even when the selected workspace uses an ordinary drive path.
        let rel = path
            .strip_prefix(workspace_root)
            .map(Path::to_owned)
            .ok()
            .or_else(|| {
                let root = workspace_root.canonicalize().ok()?;
                path.canonicalize()
                    .ok()?
                    .strip_prefix(root)
                    .ok()
                    .map(Path::to_owned)
            })
            .unwrap_or_else(|| path.to_owned())
            .display()
            .to_string();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let quoted_rel = if cfg!(windows) {
            // Expand once in cmd, after parsing the command template. Percent signs
            // in a file name must not trigger a second environment substitution.
            r#""%RUSTCODE_EDITED_PATH%""#.to_owned()
        } else {
            shell_quote_path(&rel)
        };

        let mut notes = Vec::new();
        for rule in &self.rules {
            if let Some(pat) = &rule.pattern
                && !wildcard_match(pat, &rel)
                && !wildcard_match(pat, &file_name)
            {
                continue;
            }
            let cmd_str = rule.command.replace("{path}", &quoted_rel);
            #[cfg(windows)]
            let mut cmd = {
                use std::os::windows::process::CommandExt;
                let mut c = Command::new("cmd.exe");
                // cmd parses the full string after /C, not C-style escaped argv.
                c.args(["/D", "/V:OFF", "/S", "/C"]);
                c.as_std_mut().raw_arg(format!(r#""{cmd_str}""#));
                c
            };
            #[cfg(not(windows))]
            let mut cmd = {
                let mut c = Command::new("bash");
                c.args(["-c", &cmd_str]);
                c
            };
            cmd.current_dir(workspace_root)
                .env("RUSTCODE_EDITED_PATH", &rel)
                .kill_on_drop(true);

            match tokio::time::timeout(Duration::from_secs(20), cmd.output()).await {
                Ok(Ok(out)) => {
                    let stdout = truncate_hook_output(&out.stdout);
                    let stderr = truncate_hook_output(&out.stderr);
                    if !out.status.success() || !stdout.is_empty() || !stderr.is_empty() {
                        let status_tag = if out.status.success() { "ok" } else { "failed" };
                        let mut detail = format!("[hook `{cmd_str}` -> {status_tag}]");
                        if !stdout.is_empty() {
                            detail.push('\n');
                            detail.push_str(&stdout);
                        }
                        if !stderr.is_empty() {
                            detail.push('\n');
                            detail.push_str(&stderr);
                        }
                        notes.push(detail);
                    }
                }
                Ok(Err(e)) => {
                    notes.push(format!("[hook `{cmd_str}` spawn error: {e}]"));
                }
                Err(_) => {
                    notes.push(format!("[hook `{cmd_str}` timed out after 20s]"));
                }
            }
        }

        if notes.is_empty() {
            None
        } else {
            Some(notes.join("\n"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_neutralizes_metacharacters() {
        let evil = "foo$(touch pwn)';id;.rs";
        let quoted = shell_quote_path(evil);
        if !cfg!(target_os = "windows") {
            assert_eq!(quoted, "'foo$(touch pwn)'\\'';id;.rs'");
        }
    }
}
