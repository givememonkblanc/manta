//! `pado claim` — sessions telling each other what they are working on.
//!
//! Several agent sessions often work on the same project at once. Each one avoids the others by
//! making its own folder or branch, which only postpones the collision: two sessions edit the
//! same file, or build the same feature twice, and nobody sees it until the merge. A claim is a
//! short note in the private documents store — which project, which area, with what intent —
//! that every other session on the project reads before it starts. Overlap is reported while it
//! is still cheap to change course.
//!
//! Besides declared claims, the other Git worktrees of the same repository are inspected
//! directly, so work by a session that never claimed anything is noticed too.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use globset::Glob;
use serde::{Deserialize, Serialize};

use crate::docs::DocsStore;

/// A claim nobody refreshed for this long is shown as stale instead of blocking anyone.
const STALE_AFTER_SECS: u64 = 12 * 60 * 60;

#[derive(Subcommand, Debug, Clone)]
pub enum ClaimCommand {
    /// Declare what this session is about to work on; reports overlap with other sessions
    Start {
        /// What you intend to achieve, in one sentence
        #[arg(long)]
        intent: String,
        /// Comma-separated files or glob patterns you expect to change
        #[arg(long, value_delimiter = ',')]
        paths: Vec<String>,
        /// Who is working, e.g. `claude`, `codex` (defaults to `agent`)
        #[arg(long)]
        agent: Option<String>,
        /// No longer needed: overlapping claims are registered with a notice
        #[arg(long)]
        force: bool,
    },
    /// Show what other sessions are doing on this project
    List,
    /// Compare the files changed here with other sessions' claims and worktrees; exits 1 on overlap
    Check,
    /// Withdraw this session's claim when the work is finished or abandoned
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub agent: String,
    pub intent: String,
    #[serde(default)]
    pub paths: Vec<String>,
    /// Files actually changed in the claiming checkout when it was last refreshed.
    #[serde(default)]
    pub files: Vec<String>,
    pub workdir: String,
    #[serde(default)]
    pub branch: String,
    pub started: u64,
    pub heartbeat: u64,
}

impl Claim {
    fn is_stale(&self, now: u64) -> bool {
        now.saturating_sub(self.heartbeat) > STALE_AFTER_SECS
    }
}

/// One overlap between this session and another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    pub who: String,
    pub intent: String,
    pub files: Vec<String>,
}

/// The part of a pattern before its first wildcard, e.g. `native/agent/` for `native/agent/**`.
fn literal_prefix(pattern: &str) -> &str {
    let end = pattern.find(['*', '?', '[', '{']).unwrap_or(pattern.len());
    &pattern[..end]
}

fn matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim();
    if pattern == path {
        return true;
    }
    // A bare folder name claims everything under it.
    let as_dir = format!("{}/", pattern.trim_end_matches('/'));
    if !pattern.contains(['*', '?', '[', '{']) && path.starts_with(&as_dir) {
        return true;
    }
    Glob::new(pattern)
        .map(|g| g.compile_matcher().is_match(path))
        .unwrap_or(false)
}

/// Two patterns can touch the same files when one's fixed part contains the other's.
fn patterns_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a == b || matches(a, b) || matches(b, a) {
        return true;
    }
    // Compare the fixed parts. A name without wildcards may be a folder, so it also stands for
    // everything beneath it.
    let fixed = |p: &str| {
        let prefix = literal_prefix(p);
        if prefix.len() == p.len() {
            format!("{}/", p.trim_end_matches('/'))
        } else {
            prefix.to_string()
        }
    };
    let (fa, fb) = (fixed(a), fixed(b));
    fa.starts_with(&fb) || fb.starts_with(&fa)
}

/// What `mine` (declared patterns and changed files) has in common with `other`.
pub fn overlap(my_paths: &[String], my_files: &[String], other: &Claim) -> Vec<String> {
    let mut hits = BTreeSet::new();
    for file in my_files {
        if other.files.iter().any(|f| f == file) || other.paths.iter().any(|p| matches(p, file)) {
            hits.insert(file.clone());
        }
    }
    for pattern in my_paths {
        for file in &other.files {
            if matches(pattern, file) {
                hits.insert(file.clone());
            }
        }
        for theirs in &other.paths {
            if patterns_overlap(pattern, theirs) {
                hits.insert(format!("{} ~ {}", pattern.trim(), theirs.trim()));
            }
        }
    }
    hits.into_iter().collect()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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

fn changed_files(workdir: &Path) -> Vec<String> {
    let raw = git(
        workdir,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .unwrap_or_default();
    crate::rules::parse_status_z(&raw, false)
        .into_iter()
        .map(|c| c.path)
        .collect()
}

fn claim_file(dir: &Path, workdir: &Path) -> PathBuf {
    // One claim per checkout: a session is identified by the folder it works in.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in workdir.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    dir.join(format!("{hash:016x}.toml"))
}

fn load_all(dir: &Path) -> Vec<Claim> {
    let mut claims: Vec<Claim> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|text| toml::from_str(&text).ok())
                .collect()
        })
        .unwrap_or_default();
    claims.sort_by_key(|c: &Claim| c.started);
    claims
}

/// Other worktrees of the same repository with uncommitted changes, as if they had claimed them.
/// This catches sessions that set up their own folder without telling anyone.
fn unclaimed_worktrees(workdir: &Path, claimed: &[Claim]) -> Vec<Claim> {
    let raw = git(workdir, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let mut out = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch = String::new();
    let mut flush = |path: &mut Option<PathBuf>, branch: &mut String| {
        if let Some(p) = path.take() {
            let same = std::fs::canonicalize(&p).ok() == std::fs::canonicalize(workdir).ok();
            let known = claimed.iter().any(|c| Path::new(&c.workdir) == p);
            if !same && !known && p.is_dir() {
                let files = changed_files(&p);
                if !files.is_empty() {
                    out.push(Claim {
                        agent: "unregistered session".into(),
                        intent: "(no claim — found uncommitted work in this folder)".into(),
                        paths: Vec::new(),
                        files,
                        workdir: p.to_string_lossy().to_string(),
                        branch: std::mem::take(branch),
                        started: 0,
                        heartbeat: now(),
                    });
                }
            }
        }
        branch.clear();
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            flush(&mut path, &mut branch);
            path = Some(PathBuf::from(rest.trim()));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            branch = rest.trim().trim_start_matches("refs/heads/").to_string();
        }
    }
    flush(&mut path, &mut branch);
    out
}

fn describe(c: &Claim, now: u64) -> String {
    let age = now.saturating_sub(c.heartbeat) / 60;
    let stale = if c.is_stale(now) {
        " — STALE, probably abandoned"
    } else {
        ""
    };
    let branch = if c.branch.is_empty() {
        String::new()
    } else {
        format!(" [{}]", c.branch)
    };
    let scope = if c.paths.is_empty() {
        format!("{} changed file(s)", c.files.len())
    } else {
        c.paths.join(", ")
    };
    format!(
        "- {} in {}{branch}: {}\n    area: {scope} (active {age} min ago{stale})",
        c.agent, c.workdir, c.intent
    )
}

/// Everything another session might collide with, declared or not, excluding this checkout.
fn others(dir: &Path, workdir: &Path) -> Vec<Claim> {
    let all = load_all(dir);
    let mut list: Vec<Claim> = all
        .iter()
        .filter(|c| Path::new(&c.workdir) != workdir)
        .cloned()
        .collect();
    list.extend(unclaimed_worktrees(workdir, &all));
    list
}

/// This checkout's claim and everyone else's, for viewers (Manta IDE).
pub fn snapshot_json(repo: &Path) -> serde_json::Value {
    let dir = DocsStore::open().project_dir(repo).join("claims");
    let t = now();
    let to_json = |c: &Claim| {
        serde_json::json!({
            "agent": c.agent,
            "intent": c.intent,
            "paths": c.paths,
            "files": c.files,
            "workdir": c.workdir,
            "branch": c.branch,
            "idleMinutes": t.saturating_sub(c.heartbeat) / 60,
            "stale": c.is_stale(t),
            "registered": c.started != 0,
        })
    };
    let own = std::fs::read_to_string(claim_file(&dir, repo))
        .ok()
        .and_then(|text| toml::from_str::<Claim>(&text).ok());
    serde_json::json!({
        "own": own.as_ref().map(to_json),
        "others": others(&dir, repo).iter().map(to_json).collect::<Vec<_>>(),
    })
}

/// A short section for `pado rules show`, so an agent sees other sessions without being asked.
pub fn summary_for(repo: &Path) -> Option<String> {
    let dir = DocsStore::open().project_dir(repo).join("claims");
    let list = others(&dir, repo);
    if list.is_empty() {
        return None;
    }
    let t = now();
    let mut out = String::from("Other sessions working on this project right now:\n");
    for c in &list {
        out.push_str(&describe(c, t));
        out.push('\n');
    }
    out.push_str(
        "Before you edit, declare your own work with `pado claim start --intent \"...\" --paths \"...\"`. If it \
         reports an overlap, stop and tell the user instead of working around it in a separate folder.\n",
    );
    Some(out)
}

pub fn run(command: &ClaimCommand, cwd: &Path) -> Result<bool> {
    let repo = PathBuf::from(
        git(cwd, &["rev-parse", "--show-toplevel"])
            .context("not inside a Git repository")?
            .trim(),
    );
    let store = DocsStore::open();
    let dir = store.project_dir(&repo).join("claims");
    run_in(command, &repo, &store, &dir)
}

pub fn run_in(command: &ClaimCommand, repo: &Path, store: &DocsStore, dir: &Path) -> Result<bool> {
    let mine = claim_file(dir, repo);
    let t = now();
    match command {
        ClaimCommand::Start {
            intent,
            paths,
            agent,
            force,
        } => {
            let paths: Vec<String> = paths
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            let files = changed_files(repo);
            let conflicts: Vec<Overlap> = others(dir, repo)
                .iter()
                .filter(|c| !c.is_stale(t))
                .filter_map(|c| {
                    let hit = overlap(&paths, &files, c);
                    (!hit.is_empty()).then(|| Overlap {
                        who: format!("{} in {}", c.agent, c.workdir),
                        intent: c.intent.clone(),
                        files: hit,
                    })
                })
                .collect();
            // Overlap is reported, not refused: sessions do work side by side, and `pado submit`
            // is where the two pieces of work meet. `--force` is kept so old instructions still run.
            let _ = force;
            if !conflicts.is_empty() {
                println!(
                    "pado claim: {} other session(s) are working on the same files",
                    conflicts.len()
                );
                for o in &conflicts {
                    println!(
                        "  {} — {}\n    shared: {}",
                        o.who,
                        o.intent,
                        o.files.join(", ")
                    );
                }
                println!(
                    "Carry on in your own branch or worktree, keep the change small, and `pado submit` as soon as a piece is done. Whoever submits second re-applies on top of the first (`pado submit --rebase`); read what they did to the shared files before you resolve anything."
                );
            }
            let started = std::fs::read_to_string(&mine)
                .ok()
                .and_then(|t| toml::from_str::<Claim>(&t).ok())
                .map(|c| c.started)
                .unwrap_or(t);
            let claim = Claim {
                agent: agent.clone().unwrap_or_else(|| "agent".into()),
                intent: intent.trim().to_string(),
                paths,
                files,
                workdir: repo.to_string_lossy().to_string(),
                branch: git(repo, &["branch", "--show-current"])
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                started,
                heartbeat: t,
            };
            std::fs::create_dir_all(dir)?;
            std::fs::write(&mine, toml::to_string_pretty(&claim)?)?;
            store.commit("claim: start");
            println!("pado claim: registered. Run `pado claim done` when you finish.");
            Ok(true)
        }
        ClaimCommand::List => {
            let list = others(dir, repo);
            if let Some(own) = std::fs::read_to_string(&mine)
                .ok()
                .and_then(|t| toml::from_str::<Claim>(&t).ok())
            {
                println!("This session:\n{}", describe(&own, t));
            }
            if list.is_empty() {
                println!("No other session is working on this project.");
            } else {
                println!("Other sessions:");
                for c in &list {
                    println!("{}", describe(c, t));
                }
            }
            Ok(true)
        }
        ClaimCommand::Check => {
            let files = changed_files(repo);
            // Keep our own claim current, so others see what we really touched.
            let own = std::fs::read_to_string(&mine)
                .ok()
                .and_then(|t| toml::from_str::<Claim>(&t).ok());
            let my_paths = own.as_ref().map(|c| c.paths.clone()).unwrap_or_default();
            if let Some(mut c) = own {
                c.files = files.clone();
                c.heartbeat = t;
                let _ = std::fs::write(&mine, toml::to_string_pretty(&c)?);
            }
            let conflicts: Vec<(Claim, Vec<String>)> = others(dir, repo)
                .into_iter()
                .filter(|c| !c.is_stale(t))
                .filter_map(|c| {
                    let hit = overlap(&my_paths, &files, &c);
                    (!hit.is_empty()).then_some((c, hit))
                })
                .collect();
            if conflicts.is_empty() {
                println!(
                    "pado claim: ok ({} changed file(s), no overlap with other sessions)",
                    files.len()
                );
                return Ok(true);
            }
            println!(
                "pado claim: overlap with {} other session(s)",
                conflicts.len()
            );
            for (c, hit) in &conflicts {
                println!(
                    "  {} in {} — {}\n    shared: {}",
                    c.agent,
                    c.workdir,
                    c.intent,
                    hit.join(", ")
                );
            }
            println!(
                "Tell the user before going further; these changes will conflict when merged."
            );
            Ok(false)
        }
        ClaimCommand::Done => {
            if mine.exists() {
                std::fs::remove_file(&mine)?;
                store.commit("claim: done");
                println!("pado claim: withdrawn.");
            } else {
                println!("pado claim: this session had no claim.");
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("manta-claim-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn claim(paths: &[&str], files: &[&str]) -> Claim {
        Claim {
            agent: "codex".into(),
            intent: "add engines".into(),
            paths: paths.iter().map(|s| s.to_string()).collect(),
            files: files.iter().map(|s| s.to_string()).collect(),
            workdir: "/elsewhere".into(),
            branch: "feat/engines".into(),
            started: 1,
            heartbeat: now(),
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The situation that prompted this: two sessions, separate folders, the same two files.
    #[test]
    fn two_sessions_editing_the_same_files_are_reported() {
        let other = claim(
            &[],
            &[
                "native/agent/mod.rs",
                "native/agent/runtime.rs",
                "src/web/App.tsx",
            ],
        );
        let mine = strs(&[
            "native/agent/mod.rs",
            "native/agent/runtime.rs",
            "native/agent/ledger.rs",
        ]);
        assert_eq!(
            overlap(&[], &mine, &other),
            strs(&["native/agent/mod.rs", "native/agent/runtime.rs"])
        );
        assert!(overlap(&[], &strs(&["docs/readme.md"]), &other).is_empty());
    }

    #[test]
    fn declared_areas_overlap_before_any_file_is_changed() {
        let other = claim(&["native/agent/**", "src/shared/types.ts"], &[]);
        // My pattern against their pattern.
        assert!(!overlap(&strs(&["native/agent/runtime.rs"]), &[], &other).is_empty());
        assert!(!overlap(&strs(&["native/**"]), &[], &other).is_empty());
        assert!(!overlap(&strs(&["src/shared/types.ts"]), &[], &other).is_empty());
        // A bare folder name claims what is under it.
        assert!(!overlap(&strs(&["native/agent"]), &[], &other).is_empty());
        // Different areas do not.
        assert!(overlap(&strs(&["apps/cli/**", "README.md"]), &[], &other).is_empty());
        assert!(overlap(&strs(&["native/http/**"]), &[], &other).is_empty());
        // My changed file against their declared area.
        assert_eq!(
            overlap(&[], &strs(&["native/agent/x.rs"]), &other),
            strs(&["native/agent/x.rs"])
        );
    }

    #[test]
    fn a_claim_nobody_refreshed_goes_stale() {
        let mut old = claim(&["src/**"], &[]);
        old.heartbeat = now() - STALE_AFTER_SECS - 60;
        assert!(old.is_stale(now()));
        assert!(describe(&old, now()).contains("STALE"));
        assert!(!claim(&["src/**"], &[]).is_stale(now()));
    }

    fn init_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]).unwrap();
        git(dir, &["config", "user.name", "t"]).unwrap();
        git(dir, &["config", "user.email", "t@e"]).unwrap();
        std::fs::create_dir_all(dir.join("native/agent")).unwrap();
        std::fs::write(dir.join("native/agent/mod.rs"), "v1").unwrap();
        std::fs::write(dir.join("README.md"), "readme").unwrap();
        git(dir, &["add", "-A"]).unwrap();
        git(dir, &["commit", "-qm", "init"]).unwrap();
    }

    /// End to end with real folders: a second session is stopped, and an unregistered worktree
    /// with uncommitted work is noticed even though it never claimed anything.
    #[test]
    fn a_second_session_is_stopped_and_unregistered_worktrees_are_noticed() {
        let base = temp("e2e");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let store = DocsStore::at(base.join("store"));
        let dir = store.project_dir(&repo).join("claims");

        // Session A claims the agent module.
        let start = |intent: &str, paths: &[&str], force: bool| ClaimCommand::Start {
            intent: intent.into(),
            paths: paths.iter().map(|s| s.to_string()).collect(),
            agent: Some("claude".into()),
            force,
        };
        assert!(
            run_in(
                &start("add engine selection", &["native/agent/**"], false),
                &repo,
                &store,
                &dir
            )
            .unwrap()
        );

        // Session B works in its own worktree, as agents like to do.
        let wt = base.join("wt-b");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/ledger",
                wt.to_str().unwrap(),
            ],
        )
        .unwrap();
        let refused = run_in(
            &start(
                "report results at turn end",
                &["native/agent/runtime.rs"],
                false,
            ),
            &wt,
            &store,
            &dir,
        )
        .unwrap();
        assert!(
            refused,
            "overlap is reported, and the claim is still registered"
        );
        assert_eq!(load_all(&dir).len(), 2);

        // A different area is fine, and both are then visible to each other.
        assert!(
            run_in(
                &start("update the readme", &["README.md"], false),
                &wt,
                &store,
                &dir
            )
            .unwrap()
        );
        assert_eq!(load_all(&dir).len(), 2);

        // B edits a file in A's area anyway: `check` catches it from the real changes.
        std::fs::write(wt.join("native/agent/mod.rs"), "v2 by B").unwrap();
        assert!(!run_in(&ClaimCommand::Check, &wt, &store, &dir).unwrap());

        // A third session that never claimed anything, in yet another worktree.
        let wt_c = base.join("wt-c");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/other",
                wt_c.to_str().unwrap(),
            ],
        )
        .unwrap();
        std::fs::write(wt_c.join("README.md"), "changed by C without a claim").unwrap();
        let seen = others(&dir, &wt);
        assert!(
            seen.iter()
                .any(|c| c.agent == "unregistered session" && c.files == strs(&["README.md"])),
            "{seen:?}"
        );

        // Finishing withdraws the claim.
        assert!(run_in(&ClaimCommand::Done, &repo, &store, &dir).unwrap());
        assert_eq!(load_all(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }
}
