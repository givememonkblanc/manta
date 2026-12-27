//! Locating external CLIs (`codex`, `agy`, `npx`, language servers) on `PATH`.
//!
//! On Windows many CLIs are installed by npm as `name.cmd` wrappers. `CreateProcess` only tries
//! `name.exe`, so spawning the bare name fails with "program not found" even though the same
//! name works in a shell. Resolving the full path first lets `std::process::Command` run the
//! wrapper (it routes `.cmd`/`.bat` through `cmd.exe` with safe argument escaping).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Extensions tried for a bare program name, in order of preference.
pub const WINDOWS_PROGRAM_EXTS: &[&str] = &["exe", "com", "cmd", "bat"];

fn is_bare_name(program: &str) -> bool {
    !program.is_empty() && !program.contains(['/', '\\']) && Path::new(program).extension().is_none()
}

/// Searches `path_var` for `program`. With `windows` set, a bare name also matches
/// `program.exe|.com|.cmd|.bat`.
pub fn find_program_in(program: &str, path_var: &OsStr, windows: bool) -> Option<PathBuf> {
    if program.is_empty() || program.contains(['/', '\\']) {
        return None;
    }
    let bare = is_bare_name(program);
    for dir in std::env::split_paths(path_var) {
        if windows && bare {
            for ext in WINDOWS_PROGRAM_EXTS {
                let candidate = dir.join(format!("{program}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        // An extensionless file is not runnable by `CreateProcess`; only accept it off Windows
        // or when the caller already named the extension.
        if !(windows && bare) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Finds `program` on the current `PATH`.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    find_program_in(program, &path_var, cfg!(windows))
}

/// What to hand to `Command::new`: on Windows the resolved full path (so `.cmd` wrappers start),
/// elsewhere — or when nothing was found — the name unchanged, so the OS reports the error.
pub fn resolve_program(program: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(found) = find_program(program)
    {
        return found;
    }
    PathBuf::from(program)
}

/// One line explaining a failed spawn of `program`, naming what was looked for.
pub fn program_not_found_hint(program: &str) -> String {
    if cfg!(windows) && is_bare_name(program) {
        let names = WINDOWS_PROGRAM_EXTS
            .iter()
            .map(|ext| format!("{program}.{ext}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("`{program}` was not found on PATH (looked for {names}). Install it or add its folder to PATH, then restart Manta.")
    } else {
        format!("`{program}` was not found on PATH. Install it or add its folder to PATH, then restart Manta.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("manta-program-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn windows_lookup_finds_npm_cmd_wrapper_and_prefers_exe() {
        let dir = temp_dir("win");
        std::fs::write(dir.join("codex.cmd"), "@echo off").unwrap();
        std::fs::write(dir.join("codex"), "#!/bin/sh").unwrap(); // npm's extensionless sh shim
        let path = dir.as_os_str();
        assert_eq!(find_program_in("codex", path, true), Some(dir.join("codex.cmd")));
        std::fs::write(dir.join("codex.exe"), "MZ").unwrap();
        assert_eq!(find_program_in("codex", path, true), Some(dir.join("codex.exe")));
        assert_eq!(find_program_in("codex.cmd", path, true), Some(dir.join("codex.cmd")));
        assert_eq!(find_program_in("missing", path, true), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unix_lookup_matches_the_exact_name_only() {
        let dir = temp_dir("unix");
        std::fs::write(dir.join("codex.cmd"), "@echo off").unwrap();
        assert_eq!(find_program_in("codex", dir.as_os_str(), false), None);
        std::fs::write(dir.join("codex"), "#!/bin/sh").unwrap();
        assert_eq!(find_program_in("codex", dir.as_os_str(), false), Some(dir.join("codex")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_are_never_searched_and_resolve_keeps_unknown_names() {
        let dir = temp_dir("path");
        assert_eq!(find_program_in("./codex", dir.as_os_str(), true), None);
        assert_eq!(find_program_in("", dir.as_os_str(), true), None);
        assert_eq!(resolve_program("definitely-not-installed-xyz"), PathBuf::from("definitely-not-installed-xyz"));
        assert!(program_not_found_hint("codex").contains("codex"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
