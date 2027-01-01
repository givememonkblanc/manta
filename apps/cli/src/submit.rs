//! `pado submit` — hand finished work back to the main line, now.
//!
//! Parallel sessions each work on their own branch or worktree, and that is fine. What goes wrong
//! is that the branches are never brought back: weeks later one version is shipped and the work
//! in the others is missing. The cure is not better merging but never letting work stay apart for
//! long. One rule does it:
//!
//! - a project has exactly one accepted head (the main line);
//! - a session submits each finished piece of work as soon as it is done;
//! - a submission is accepted only if it was built on the current head;
//! - a session whose base went stale re-applies its work on the new head and submits again.
//!
//! `pado submit` is that rule as a command any agent can run: it refuses a stale base (or
//! rebases with `--rebase`), runs the checks, and fast-forwards the main line. It never rewrites
//! the main line; a branch that has been apart for long catches up by merging the main line into
//! itself first, and is then accepted the same way.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::docs::DocsStore;

/// A lock left by a submission that died is ignored after this long.
const LOCK_STALE: Duration = Duration::from_secs(15 * 60);

#[derive(clap::Args, Debug, Clone)]
pub struct SubmitArgs {
    /// The main line to submit to (default: `main`, then `master`)
    #[arg(long)]
    pub base: Option<String>,
    /// When the base is stale, re-apply this branch on the new head instead of stopping
    #[arg(long)]
    pub rebase: bool,
    /// Command that must succeed before the work is accepted (repeatable), e.g. `--check "cargo test"`
    #[arg(long)]
    pub check: Vec<String>,
    /// Skip the read-set check (what this work relied on may have changed)
    #[arg(long)]
    pub no_reads: bool,
    /// Skip `pado rules check`
    #[arg(long)]
    pub no_rules: bool,
    /// Do not submit: record why this work must stay off the main line for now
    #[arg(long, value_name = "REASON")]
    pub hold: Option<String>,
    /// The task is finished: after acceptance close it and remove its folder and branch
    #[arg(long)]
    pub done: bool,
    /// After acceptance, delete this branch (and its worktree, when run from another folder)
    #[arg(long)]
    pub cleanup: bool,
}

/// How a submission ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Accepted {
        base: String,
        commits: u64,
        branch: String,
        head: String,
        changed: Vec<String>,
    },
    NothingToSubmit(String),
    Dirty(Vec<String>),
    /// A file the session relied on changed on the main line in a way its own files use.
    StaleRead(Vec<crate::reads::Stale>),
    StaleBase {
        base: String,
        behind: u64,
        files: Vec<String>,
    },
    Conflict {
        base: String,
        files: Vec<String>,
    },
    CheckFailed {
        command: String,
        output: String,
    },
    BaseBusy(String),
    Locked(String),
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .context("failed to run git")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn lines(s: &str) -> Vec<String> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn detect_base(root: &Path) -> Option<String> {
    ["main", "master", "trunk", "develop"]
        .into_iter()
        .find(|n| {
            git(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{n}"),
                ],
            )
            .is_ok()
        })
        .map(str::to_string)
}

/// The folder where `branch` is checked out, if any worktree has it.
fn checkout_of(root: &Path, branch: &str) -> Option<PathBuf> {
    let raw = git(root, &["worktree", "list", "--porcelain"]).ok()?;
    raw.split("\n\n").find_map(|block| {
        let mut path = None;
        let mut hit = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if line.strip_prefix("branch refs/heads/") == Some(branch) {
                hit = true;
            }
        }
        path.filter(|_| hit)
    })
}

/// One submission at a time per project, across worktrees and sessions.
struct Lock(PathBuf);

impl Lock {
    fn take(path: PathBuf) -> std::result::Result<Self, String> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let stale = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > LOCK_STALE);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Self(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(std::fs::read_to_string(&path).unwrap_or_default())
            }
            // The store is not writable here (a sandboxed agent): go on without the lock
            // rather than refuse the submission.
            Err(_) => Ok(Self(PathBuf::new())),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn shell(dir: &Path, command: &str) -> std::result::Result<(), String> {
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    match c.current_dir(dir).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let tail: Vec<&str> = text.lines().rev().take(25).collect();
            Err(tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Runs the submission in `workspace`. `lock_path` is where the per-project lock lives.
pub fn submit(workspace: &Path, args: &SubmitArgs, lock_path: PathBuf) -> Result<Outcome> {
    let root = git(workspace, &["rev-parse", "--show-toplevel"])
        .map(|s| PathBuf::from(s.trim()))
        .context("`pado submit` needs a Git repository")?;
    let branch = git(&root, &["branch", "--show-current"])?
        .trim()
        .to_string();
    let Some(base) = args.base.clone().or_else(|| detect_base(&root)) else {
        return Ok(Outcome::NothingToSubmit(
            "this repository has no main line (`main` or `master`) to submit to".into(),
        ));
    };
    if branch.is_empty() {
        return Ok(Outcome::NothingToSubmit(
            "HEAD is detached: create a branch for this work first (`git switch -c <name>`)".into(),
        ));
    }
    let dirty = lines(&git(
        &root,
        &["status", "--porcelain=v1", "--untracked-files=no"],
    )?);
    if !dirty.is_empty() {
        return Ok(Outcome::Dirty(dirty));
    }
    if branch == base {
        return Ok(Outcome::NothingToSubmit(format!(
            "you are on `{base}`, the main line: committed work here is already accepted"
        )));
    }
    let range = format!("{base}..HEAD");
    let ahead: u64 = git(&root, &["rev-list", "--count", &range])?
        .trim()
        .parse()
        .unwrap_or(0);
    if ahead == 0 {
        return Ok(Outcome::NothingToSubmit(format!(
            "`{branch}` has no commits that `{base}` lacks"
        )));
    }
    let _lock = match Lock::take(lock_path.clone()) {
        Ok(l) => l,
        Err(holder) => return Ok(Outcome::Locked(holder)),
    };
    let _ = std::fs::write(&lock_path, format!("{branch} in {}", root.display()));

    // The base must be an ancestor: the work has to be built on the current accepted head.
    if git(&root, &["merge-base", "--is-ancestor", &base, "HEAD"]).is_err() {
        let behind: u64 = git(&root, &["rev-list", "--count", &format!("HEAD..{base}")])?
            .trim()
            .parse()
            .unwrap_or(0);
        if !args.rebase {
            let mb = git(&root, &["merge-base", &base, "HEAD"])?
                .trim()
                .to_string();
            let theirs = lines(&git(&root, &["diff", "--name-only", &mb, &base])?);
            let ours = lines(&git(&root, &["diff", "--name-only", &mb, "HEAD"])?);
            let files = ours.into_iter().filter(|f| theirs.contains(f)).collect();
            return Ok(Outcome::StaleBase {
                base,
                behind,
                files,
            });
        }
        if git(&root, &["rebase", &base]).is_err() {
            let files =
                lines(&git(&root, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default());
            let _ = git(&root, &["rebase", "--abort"]);
            return Ok(Outcome::Conflict { base, files });
        }
    }

    // The read set: what this work relied on must still be what the main line says.
    let stale = crate::reads::validate(&root, &base);
    for x in &stale {
        let kind = match (&x.level, x.reverse) {
            (crate::reads::Level::Must, true) => "must-reverse",
            (crate::reads::Level::Must, false) => "must",
            _ => "note",
        };
        crate::reads::log(&root, kind, &branch, &x.file, &x.symbols);
    }
    // `PADO_NO_READS=1` records what the check finds without refusing: the control arm of a measurement.
    let observe_only = args.no_reads || std::env::var_os("PADO_NO_READS").is_some();
    if stale.iter().any(|x| x.level == crate::reads::Level::Must) && !observe_only {
        return Ok(Outcome::StaleRead(stale));
    }
    for x in stale
        .iter()
        .filter(|x| x.level == crate::reads::Level::Note)
    {
        println!(
            "note: `{}` changed on `{base}` since you read it{}",
            x.file,
            if x.symbols.is_empty() {
                String::new()
            } else {
                format!(" ({})", x.symbols.join(", "))
            }
        );
    }
    let changed: Vec<String> =
        lines(&git(&root, &["diff", "--name-only", &format!("{base}..HEAD")]).unwrap_or_default());
    if !args.no_rules
        && let Ok(exe) = std::env::current_exe()
        && let Ok(o) = Command::new(exe)
            .args(["rules", "check"])
            .current_dir(&root)
            .output()
        && !o.status.success()
    {
        return Ok(Outcome::CheckFailed {
            command: "pado rules check".into(),
            output: String::from_utf8_lossy(&o.stdout).trim().to_string(),
        });
    }
    for command in &args.check {
        if let Err(output) = shell(&root, command) {
            return Ok(Outcome::CheckFailed {
                command: command.clone(),
                output,
            });
        }
    }

    // Accept: move the main line forward to this work, never anything but a fast-forward.
    let commits: u64 = git(&root, &["rev-list", "--count", &format!("{base}..HEAD")])?
        .trim()
        .parse()
        .unwrap_or(0);
    match checkout_of(&root, &base) {
        Some(dir) => {
            if let Err(e) = git(&dir, &["merge", "--ff-only", &branch]) {
                return Ok(Outcome::BaseBusy(format!("{}: {e}", dir.display())));
            }
        }
        None => {
            git(&root, &["fetch", ".", &format!("{branch}:{base}")])?;
        }
    }
    let head = git(&root, &["rev-parse", "HEAD"])?.trim().to_string();
    Ok(Outcome::Accepted {
        base,
        commits,
        branch,
        head,
        changed,
    })
}

/// Deletes a merged branch and its worktree; only possible from another checkout.
fn remove_branch(workspace: &Path, base: &str, branch: &str) {
    let Ok(root) =
        git(workspace, &["rev-parse", "--show-toplevel"]).map(|s| PathBuf::from(s.trim()))
    else {
        return;
    };
    if let Some(main_dir) = checkout_of(&root, base).filter(|d| *d != root) {
        let _ = git(&main_dir, &["worktree", "remove", &root.to_string_lossy()]);
        let _ = git(&main_dir, &["branch", "-d", branch]);
    }
}

/// Prints the outcome with what to do next. Exit code: 0 accepted or nothing to do, 2 stale base
/// or conflict (re-apply and submit again), 1 anything else.
pub fn run(args: &SubmitArgs, workspace: &Path) -> Result<bool> {
    if let Some(reason) = &args.hold {
        let branch = crate::hook::hold(workspace, reason)?;
        println!("Held: `{branch}` stays off the main line for now — {reason}");
        println!(
            "This covers the current state only; new work needs `pado submit` or a new hold. Tell the user."
        );
        return Ok(true);
    }
    let lock = DocsStore::open().project_dir(workspace).join("submit.lock");
    let code = match submit(workspace, args, lock)? {
        Outcome::Accepted {
            base,
            commits,
            branch,
            head,
            changed,
        } => {
            println!("Accepted: `{base}` now includes this work ({commits} commit(s)).");
            // Sessions that had read what this changed are told now, not when they submit.
            if let Ok(root) = git(workspace, &["rev-parse", "--show-toplevel"]) {
                let root = PathBuf::from(root.trim());
                let main = checkout_of(&root, &base).unwrap_or_else(|| root.clone());
                for (session, their_root, msg) in
                    crate::reads::notify(&main, &root, &changed, &branch)
                {
                    println!(
                        "Told session {} ({}) that files it read have changed.",
                        &session[..session.len().min(8)],
                        their_root
                    );
                    crate::session::tell(&their_root, &msg);
                }
            }
            // The record of what was accepted is written here, not by the agent.
            let home = crate::task::Home::of(workspace);
            let task = crate::task::accepted(
                &home,
                workspace,
                &branch,
                &base,
                &head,
                commits,
                &args.check,
                args.done,
            );
            match (&task, args.done) {
                (Some(t), true) => {
                    if crate::task::folder_gone(t) {
                        println!(
                            "Task {} is done; its folder and branch were removed. Go back to the project folder for anything further.",
                            t.id
                        );
                    } else {
                        println!(
                            "Task {} is done and its branch was removed. Its folder could not be deleted because a program is still standing in it (this shell): leave it, go back to the project folder, and `pado task gc` will remove it.\n  {}",
                            t.id, t.workdir
                        );
                    }
                }
                (Some(t), false) => {
                    println!(
                        "Task {} stays open in its folder. When nothing more is coming, `pado submit --done`.",
                        t.id
                    );
                }
                (None, _) => {
                    if args.cleanup || args.done {
                        remove_branch(workspace, &base, &branch);
                        println!(
                            "The branch and its worktree were removed where that was possible from here."
                        );
                    } else {
                        println!(
                            "This branch has served its purpose: remove it (and its worktree) or keep working and submit again."
                        );
                    }
                }
            }
            println!("If the project has a remote, push `{base}`.");
            0
        }
        Outcome::NothingToSubmit(why) => {
            println!("Nothing to submit: {why}.");
            0
        }
        Outcome::Dirty(files) => {
            println!(
                "Not submitted: {} file(s) have uncommitted changes. Commit what belongs to this work first.",
                files.len()
            );
            files.iter().take(10).for_each(|f| println!("  {f}"));
            1
        }
        Outcome::StaleRead(items) => {
            println!(
                "Not accepted: what this work relied on has changed on the main line since you read it."
            );
            for x in items
                .iter()
                .filter(|x| x.level == crate::reads::Level::Must)
            {
                let quoted = |v: &[String]| {
                    v.iter()
                        .map(|s| format!("`{s}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if x.reverse {
                    println!(
                        "  `{}` reached the main line while you worked and uses {}, which you changed in {}.",
                        x.file,
                        quoted(&x.symbols),
                        quoted(&x.used_in)
                    );
                } else {
                    println!(
                        "  `{}`: {} changed, and your {} relies on it.",
                        x.file,
                        quoted(&x.symbols),
                        quoted(&x.used_in)
                    );
                }
            }
            println!(
                "Read those files again now, check that your change still does what was asked with the new definitions, fix it if not, commit, and `pado submit` again. Reading them is what clears this."
            );
            2
        }
        Outcome::StaleBase {
            base,
            behind,
            files,
        } => {
            println!(
                "Not accepted: stale base. `{base}` moved on by {behind} commit(s) since this work started."
            );
            if files.is_empty() {
                println!("No file was changed on both sides, so re-applying should be clean.");
            } else {
                println!("Changed on both sides: {}", files.join(", "));
            }
            println!(
                "Re-apply this work on the new head and submit again: `pado submit --rebase`."
            );
            println!("Do not start over and do not copy files across: the commits are the work.");
            2
        }
        Outcome::Conflict { base, files } => {
            println!(
                "Not accepted: re-applying on `{base}` conflicts, first in {} file(s): {}",
                files.len(),
                files.join(", ")
            );
            println!(
                "Nothing was changed. Bring `{base}` into this branch yourself: `git merge {base}` (one round of conflicts — the right choice when the branch has been apart for long) or `git rebase {base}` (a short branch)."
            );
            println!(
                "Resolve each conflict keeping what both sides intended, run the checks, then `pado submit` again. If the two intents cannot both hold, ask the user."
            );
            2
        }
        Outcome::CheckFailed { command, output } => {
            println!("Not accepted: `{command}` failed.\n{output}");
            1
        }
        Outcome::BaseBusy(why) => {
            println!(
                "Not accepted: the main line's own checkout could not be moved forward ({why})."
            );
            println!(
                "Someone has uncommitted work there that this submission would touch. Tell the user."
            );
            1
        }
        Outcome::Locked(holder) => {
            println!("Another submission is in progress ({holder}). Try again in a moment.");
            1
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(true)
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
    fn temp(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("manta-submit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(crate::tidy::plain(dir.canonicalize().unwrap()))
    }
    fn sh(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn commit(dir: &Path, file: &str, text: &str, msg: &str) {
        std::fs::write(dir.join(file), text).unwrap();
        sh(dir, &["add", "."]);
        sh(dir, &["commit", "-q", "-m", msg]);
    }
    /// A main checkout with one commit, and a worktree `wt` on branch `feature`.
    fn project(t: &Temp) -> (PathBuf, PathBuf) {
        let repo = t.0.join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("core.autocrlf", "false"),
            ("commit.gpgsign", "false"),
        ] {
            sh(&repo, &["config", k, v]);
        }
        commit(&repo, "a.txt", "one\n", "first");
        let wt = t.0.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt.to_str().unwrap(),
            ],
        );
        (repo, wt)
    }
    fn args() -> SubmitArgs {
        SubmitArgs {
            base: None,
            rebase: false,
            check: vec![],
            no_rules: true,
            hold: None,
            no_reads: false,
            done: false,
            cleanup: false,
        }
    }
    fn go(dir: &Path, a: &SubmitArgs, t: &Temp) -> Outcome {
        submit(dir, a, t.0.join("lock")).unwrap()
    }

    #[test]
    fn fresh_work_is_accepted_and_the_main_checkout_moves_forward() {
        let t = temp("ok");
        let (repo, wt) = project(&t);
        commit(&wt, "b.txt", "feature\n", "feature work");
        assert!(matches!(
            go(&wt, &args(), &t),
            Outcome::Accepted { commits: 1, .. }
        ));
        assert!(
            repo.join("b.txt").exists(),
            "the main checkout has the file, not just the ref"
        );
        assert!(matches!(go(&wt, &args(), &t), Outcome::NothingToSubmit(_)));
        assert!(!t.0.join("lock").exists(), "the lock is released");
    }

    #[test]
    fn stale_base_is_refused_then_rebased() {
        let t = temp("stale");
        let (repo, wt) = project(&t);
        commit(&wt, "b.txt", "feature\n", "feature work");
        commit(&repo, "c.txt", "main\n", "main moved");
        assert_eq!(
            go(&wt, &args(), &t),
            Outcome::StaleBase {
                base: "main".into(),
                behind: 1,
                files: vec![]
            }
        );
        assert!(!repo.join("b.txt").exists());
        let a = SubmitArgs {
            rebase: true,
            ..args()
        };
        assert!(matches!(
            go(&wt, &a, &t),
            Outcome::Accepted { commits: 1, .. }
        ));
        assert!(repo.join("b.txt").exists() && repo.join("c.txt").exists());
        let log = git(&repo, &["log", "--format=%s"]).unwrap();
        assert_eq!(
            lines(&log),
            ["feature work", "main moved", "first"],
            "linear history, no merge commit"
        );
    }

    #[test]
    fn conflicts_are_reported_and_nothing_changes() {
        let t = temp("conflict");
        let (repo, wt) = project(&t);
        commit(&wt, "a.txt", "feature version\n", "feature edits a");
        commit(&repo, "a.txt", "main version\n", "main edits a");
        let before = git(&wt, &["rev-parse", "HEAD"]).unwrap();
        match go(&wt, &args(), &t) {
            Outcome::StaleBase { files, .. } => assert_eq!(files, ["a.txt"]),
            o => panic!("{o:?}"),
        }
        let a = SubmitArgs {
            rebase: true,
            ..args()
        };
        assert_eq!(
            go(&wt, &a, &t),
            Outcome::Conflict {
                base: "main".into(),
                files: vec!["a.txt".into()]
            }
        );
        assert_eq!(
            git(&wt, &["rev-parse", "HEAD"]).unwrap(),
            before,
            "the rebase was aborted"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "main version\n"
        );
    }

    #[test]
    fn failing_check_dirty_tree_and_lock_block_acceptance() {
        let t = temp("block");
        let (repo, wt) = project(&t);
        commit(&wt, "b.txt", "feature\n", "feature work");
        let a = SubmitArgs {
            check: vec!["exit 3".into()],
            ..args()
        };
        assert!(matches!(go(&wt, &a, &t), Outcome::CheckFailed { .. }));
        assert!(!repo.join("b.txt").exists());
        std::fs::write(wt.join("a.txt"), "edited\n").unwrap();
        assert!(matches!(go(&wt, &args(), &t), Outcome::Dirty(_)));
        sh(&wt, &["checkout", "-q", "a.txt"]);
        std::fs::write(t.0.join("lock"), "someone").unwrap();
        assert_eq!(go(&wt, &args(), &t), Outcome::Locked("someone".into()));
        std::fs::remove_file(t.0.join("lock")).unwrap();
        // uncommitted work in the main checkout that the submission would overwrite
        std::fs::write(repo.join("b.txt"), "local\n").unwrap();
        assert!(matches!(go(&wt, &args(), &t), Outcome::BaseBusy(_)));
        std::fs::remove_file(repo.join("b.txt")).unwrap();
        let a = SubmitArgs {
            check: vec!["exit 0".into()],
            ..args()
        };
        assert!(matches!(go(&wt, &a, &t), Outcome::Accepted { .. }));
    }

    #[test]
    fn a_plain_branch_without_a_worktree_is_accepted_too() {
        let t = temp("branch");
        let (repo, _wt) = project(&t);
        sh(&repo, &["checkout", "-q", "-b", "topic"]);
        commit(&repo, "d.txt", "topic\n", "topic work");
        assert!(matches!(
            go(&repo, &args(), &t),
            Outcome::Accepted { commits: 1, .. }
        ));
        assert_eq!(
            git(&repo, &["rev-parse", "main"]).unwrap(),
            git(&repo, &["rev-parse", "topic"]).unwrap()
        );
    }
}
