//! `manta hook` — the rules run by the harness, not by the agent's goodwill.
//!
//! A routine written in a prompt works when the agent follows it. A system must also work when
//! it does not. Claude Code calls commands at fixed points of a session; `manta hook` is what it
//! calls:
//!
//! - `session-start` prints the rules and the routine, so every session has read them whether or
//!   not it was told to;
//! - `stop` runs when the agent is about to end its turn. If the session leaves commits on a side
//!   branch that the main line lacks, or uncommitted changes, the turn is not allowed to end:
//!   the agent is sent back to `manta submit` — or to `manta submit --hold "<reason>"`, which
//!   records why the work must wait. Either way the state is decided and written down, never
//!   just left.
//!
//! `manta hook install` registers both in a Claude Code settings file.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::docs::DocsStore;

#[derive(Subcommand, Debug, Clone)]
pub enum HookCommand {
    /// Print the rules and routine for a starting session (SessionStart)
    SessionStart,
    /// Keep a turn from ending while finished work is off the main line (Stop)
    Stop,
    /// Register the hooks in a Claude Code settings file
    Install {
        /// Write `.claude/settings.json` in this project instead of the user's `~/.claude/settings.json`
        #[arg(long)]
        project: bool,
        /// Only print the resulting file
        #[arg(long)]
        dry_run: bool,
    },
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn slug(branch: &str) -> String {
    branch
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn hold_path(root: &Path, branch: &str) -> PathBuf {
    DocsStore::open()
        .project_dir(root)
        .join("holds")
        .join(format!("{}.txt", slug(branch)))
}

/// Records that the work on this branch must wait, and why. The hold covers the current commit
/// and working state only: new work needs a new decision.
pub fn hold(workspace: &Path, reason: &str) -> Result<String> {
    let root = git(workspace, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .context("`manta submit --hold` needs a Git repository")?;
    let branch = git(&root, &["branch", "--show-current"]).unwrap_or_default();
    let path = hold_path(&root, &branch);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, format!("{}\n{}\n", state_id(&root), reason.trim()))?;
    DocsStore::open().commit("hold: work kept off the main line");
    Ok(branch)
}

/// The reason recorded for this branch, if it still applies to the current state.
pub fn held(root: &Path, branch: &str) -> Option<String> {
    let text = std::fs::read_to_string(hold_path(root, branch)).ok()?;
    let (id, reason) = text.split_once('\n')?;
    (id == state_id(root)).then(|| reason.trim().to_string())
}

/// Identifies what a hold was given for: the commit plus the set of uncommitted files.
fn state_id(root: &Path) -> String {
    let head = git(root, &["rev-parse", "HEAD"]).unwrap_or_default();
    let dirty =
        git(root, &["status", "--porcelain=v1", "--untracked-files=no"]).unwrap_or_default();
    format!("{head}:{}", crate::rules::fingerprint(&dirty))
}

/// What a session is leaving behind in `cwd`, as a message for the agent; `None` when nothing.
pub fn leftovers(cwd: &Path) -> Option<String> {
    let root = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?);
    let branch = git(&root, &["branch", "--show-current"]).unwrap_or_default();
    if held(&root, &branch).is_some() {
        return None;
    }
    let base = ["main", "master", "trunk", "develop"]
        .into_iter()
        .find(|n| {
            git(
                &root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{n}"),
                ],
            )
            .is_some()
        })?;
    let dirty = git(&root, &["status", "--porcelain=v1", "--untracked-files=no"])
        .map(|s| s.lines().count())
        .unwrap_or(0);
    let ahead: u64 = if branch.is_empty() || branch == base {
        0
    } else {
        git(&root, &["rev-list", "--count", &format!("{base}..HEAD")])
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    };
    if ahead == 0 && dirty == 0 {
        return None;
    }
    let mut msg = String::from(
        "manta: this turn cannot end yet — work is being left where nobody will find it.\n",
    );
    if dirty > 0 {
        msg.push_str(&format!(
            "- {dirty} file(s) have uncommitted changes. Commit what belongs to the work.\n"
        ));
    }
    if ahead > 0 {
        msg.push_str(&format!(
            "- `{branch}` has {ahead} commit(s) that `{base}` does not have. Run `manta submit` now (add `--check \"<the project's test command>\"` when there is one; on `stale base` use `--rebase`).\n"
        ));
    }
    msg.push_str(
        "If this work must not reach the main line yet, record why with `manta submit --hold \"<reason>\"` and tell the user. Then finish your reply.",
    );
    Some(msg)
}

fn settings_with_hooks(mut settings: Value) -> Value {
    if !settings.is_object() {
        settings = json!({});
    }
    let hooks = settings
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    for (event, command) in [
        ("SessionStart", "manta hook session-start"),
        ("Stop", "manta hook stop"),
    ] {
        let list = hooks
            .as_object_mut()
            .unwrap()
            .entry(event)
            .or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        let present = list.to_string().contains(command);
        if !present {
            list.as_array_mut()
                .unwrap()
                .push(json!({ "hooks": [{ "type": "command", "command": command }] }));
        }
    }
    settings
}

pub fn run(command: &HookCommand, cwd: &Path) -> Result<bool> {
    match command {
        HookCommand::SessionStart => {
            // Plain output of a SessionStart hook is added to the session's context.
            crate::rules::run(&crate::rules::RulesCommand::Show, cwd)
        }
        HookCommand::Stop => {
            let mut raw = String::new();
            let _ = std::io::stdin().read_to_string(&mut raw);
            let input: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            // One reminder per stop: if the agent was already sent back and still leaves work
            // behind, do not hold the turn forever.
            if input["stop_hook_active"].as_bool() == Some(true) {
                return Ok(true);
            }
            let dir = input["cwd"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| cwd.to_path_buf());
            if let Some(reason) = leftovers(&dir) {
                println!("{}", json!({ "decision": "block", "reason": reason }));
            }
            Ok(true)
        }
        HookCommand::Install { project, dry_run } => {
            let path = if *project {
                cwd.join(".claude").join("settings.json")
            } else {
                let home = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .context("cannot find the home folder")?;
                PathBuf::from(home).join(".claude").join("settings.json")
            };
            let existing = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_else(|| json!({}));
            let text = serde_json::to_string_pretty(&settings_with_hooks(existing))?;
            if *dry_run {
                println!("{}:\n{text}", path.display());
                return Ok(true);
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, format!("{text}\n"))?;
            println!(
                "Claude Code will now read the rules at session start and check for leftover work before a turn ends ({}).",
                path.display()
            );
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn sh(dir: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap()
                .status
                .success(),
            "{args:?}"
        );
    }
    fn repo(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("manta-hook-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        sh(&dir, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            sh(&dir, &["config", k, v]);
        }
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-q", "-m", "first"]);
        Temp(dir)
    }

    #[test]
    fn nothing_left_means_no_message() {
        let t = repo("clean");
        assert_eq!(leftovers(&t.0), None);
        std::fs::write(t.0.join("untracked.txt"), "x").unwrap();
        assert_eq!(
            leftovers(&t.0),
            None,
            "untracked files alone do not hold a turn"
        );
    }

    #[test]
    fn side_branch_commits_and_uncommitted_changes_are_reported() {
        let t = repo("left");
        std::fs::write(t.0.join("a.txt"), "edited\n").unwrap();
        assert!(
            leftovers(&t.0)
                .unwrap()
                .contains("1 file(s) have uncommitted changes")
        );
        sh(&t.0, &["checkout", "-q", "-b", "feature"]);
        sh(&t.0, &["commit", "-q", "-am", "feature work"]);
        let msg = leftovers(&t.0).unwrap();
        assert!(msg.contains("`feature` has 1 commit(s) that `main` does not have"));
        assert!(msg.contains("manta submit --hold"));
        sh(&t.0, &["checkout", "-q", "main"]);
        sh(&t.0, &["merge", "-q", "--ff-only", "feature"]);
        sh(&t.0, &["checkout", "-q", "feature"]);
        assert_eq!(
            leftovers(&t.0),
            None,
            "once the main line has it, the turn may end"
        );
    }

    #[test]
    fn hooks_are_added_once_and_other_settings_kept() {
        let s = settings_with_hooks(
            json!({"model": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "other"}]}]}}),
        );
        assert_eq!(s["model"], "x");
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(
            s["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "manta hook session-start"
        );
        let again = settings_with_hooks(s.clone());
        assert_eq!(again, s);
    }
}
