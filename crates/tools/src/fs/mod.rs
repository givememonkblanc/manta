mod patch;
mod read;
pub mod search;
mod write;

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use similar::TextDiff;

pub use patch::ApplyPatchTool;
pub use read::{ListDirTool, ReadFileTool, ReadImageTool, ReadSkillTool};
pub use search::{GlobFilesTool, GrepSearchTool};
pub use write::{EditFileTool, WriteFileTool};

/// Normalizes a path and resolves existing/symlinked ancestors, ensuring the final target stays
/// strictly inside `root` (blocking `..` traversal, symlink escapes, and dangling symlinks).
pub fn resolve_safe_path(root: &Path, requested: &str) -> Result<PathBuf> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("Workspace root '{}' cannot be resolved", root.display()))?;
    let candidate = if Path::new(requested).is_absolute() {
        PathBuf::from(requested)
    } else {
        canonical_root.join(requested)
    };

    let normalized = normalize_lexical(&candidate);
    if !normalized.starts_with(&canonical_root) {
        bail!(
            "Access denied: path '{}' escapes workspace root '{}'",
            requested,
            canonical_root.display()
        );
    }

    let mut probe = normalized.clone();
    let mut tail: Vec<OsString> = Vec::new();
    let resolved = loop {
        match probe.canonicalize() {
            Ok(canon) => {
                let mut out = canon;
                for seg in tail.into_iter().rev() {
                    out.push(seg);
                }
                break out;
            }
            Err(_) => {
                if let Ok(meta) = std::fs::symlink_metadata(&probe)
                    && meta.file_type().is_symlink()
                {
                    bail!(
                        "Access denied: path '{}' traverses a dangling symlink",
                        requested
                    );
                }
                let Some(name) = probe.file_name().map(|n| n.to_os_string()) else {
                    bail!(
                        "Access denied: path '{}' cannot be resolved inside '{}'",
                        requested,
                        canonical_root.display()
                    );
                };
                tail.push(name);
                probe.pop();
            }
        }
    };

    if !resolved.starts_with(&canonical_root) {
        bail!(
            "Access denied: path '{}' resolves outside workspace root '{}'",
            requested,
            canonical_root.display()
        );
    }
    Ok(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn make_unified_diff(path_label: &str, old: &str, new: &str) -> String {
    let diff = TextDiff::from_lines(old, new);
    let unified = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path_label}"), &format!("b/{path_label}"))
        .to_string();
    if unified.is_empty() {
        "(no changes)".to_string()
    } else {
        unified
    }
}
