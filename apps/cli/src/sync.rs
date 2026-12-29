//! `pado sync` — the records of several computers, merged without conflicts.
//!
//! Each computer writes its own copy of the store. They are apart most of the time, change the
//! same things, and meet in no particular order. A merge that can conflict would need a person,
//! which is the one thing this tool exists to avoid; so every kind of record is given a rule that
//! makes merging a join — the same result whichever side is merged into which, however often,
//! in whatever order (a state-based CRDT):
//!
//! - **ledgers** (what reached the main line) only grow: the union of both sides' lines;
//! - **records and notes** are written once under a unique name: the union of the files;
//! - **tasks** only move forward: the copy further along wins (planned < active < submitted <
//!   done or dropped), then the later change; receipts are the union;
//! - **approvals**: a decision beats waiting, and of two decisions the earlier one stands;
//! - **places and holds** belong to one computer: that computer's own copy is the truth.
//!
//! What belongs to a single computer's running sessions (claims on files, session baselines) is
//! not replicated at all.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::docs::DocsStore;
use crate::res::Approval;
use crate::task::Task;

#[derive(clap::Args, Debug, Clone)]
pub struct SyncArgs {
    /// A copy of another computer's store (a folder), or `user@host` to fetch it over SSH
    pub from: String,
    /// Also hand our merged records to that computer (it merges them the same way)
    #[arg(long)]
    pub push: bool,
    /// Where the store is on the other computer (default: the usual place under its home)
    #[arg(long, default_value = ".local/share/manta/docs")]
    pub remote_path: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Merged {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    /// Files both sides changed for which no rule exists; ours is kept and the path reported.
    pub unresolved: Vec<String>,
}

fn rank(state: &str) -> u8 {
    match state {
        "planned" => 0,
        "active" => 1,
        "submitted" => 2,
        "done" | "dropped" => 3,
        _ => 0,
    }
}

/// The join of two copies of a task.
pub fn merge_task(a: &Task, b: &Task) -> Task {
    let key = |t: &Task| {
        (
            rank(&t.state),
            t.updated,
            toml::to_string(t).unwrap_or_default(),
        )
    };
    let mut out = if key(a) >= key(b) {
        a.clone()
    } else {
        b.clone()
    };
    let mut receipts = a.receipts.clone();
    for r in &b.receipts {
        if !receipts.contains(r) {
            receipts.push(r.clone());
        }
    }
    receipts.sort_by(|x, y| (x.time, &x.head).cmp(&(y.time, &y.head)));
    out.receipts = receipts;
    out
}

/// The join of two copies of an approval request.
pub fn merge_approval(a: &Approval, b: &Approval) -> Approval {
    let decided = |x: &Approval| x.state != "pending";
    match (decided(a), decided(b)) {
        (true, false) => a.clone(),
        (false, true) => b.clone(),
        (false, false) => {
            if toml::to_string(a).unwrap_or_default() >= toml::to_string(b).unwrap_or_default() {
                a.clone()
            } else {
                b.clone()
            }
        }
        (true, true) => {
            // The first decision stands; if they came at the same moment, the refusal does.
            let key = |x: &Approval| {
                (
                    x.decided,
                    x.state != "rejected",
                    toml::to_string(x).unwrap_or_default(),
                )
            };
            if key(a) <= key(b) {
                a.clone()
            } else {
                b.clone()
            }
        }
    }
}

/// The union of two logs written one record per line.
pub fn merge_lines(a: &str, b: &str) -> String {
    let set: BTreeSet<&str> = a
        .lines()
        .chain(b.lines())
        .filter(|l| !l.trim().is_empty())
        .collect();
    let mut lines: Vec<&str> = set.into_iter().collect();
    // Ledger lines are JSON with a `time`; order by it so the log reads in sequence.
    let time = |l: &str| {
        serde_json::from_str::<serde_json::Value>(l)
            .ok()
            .and_then(|v| v["time"].as_u64())
            .unwrap_or(0)
    };
    lines.sort_by(|x, y| (time(x), *x).cmp(&(time(y), *y)));
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// When a computer's own record was written: the `since` of a hold or the `released` of its end.
fn stamp(text: &str) -> u64 {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| ["since", "released"].contains(&k.trim()))
        .filter_map(|(_, v)| v.trim().parse::<u64>().ok())
        .max()
        .unwrap_or(0)
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_path_buf());
            }
        }
    }
    out.sort();
    out
}

/// What a file is, from where it sits in the store.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Log,
    Task,
    Approval,
    /// Belongs to the computer named in its path.
    Owned(String),
    /// Session-local on one computer: never replicated.
    Local,
    /// Written once under a unique name.
    Once,
    Other,
}

fn kind(rel: &Path) -> Kind {
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    let name = parts.last().map(String::as_str).unwrap_or("");
    let has = |d: &str| parts.iter().any(|p| p == d);
    if has("sessions")
        || has("seats")
        || name == "guard.log"
        || name == "guard"
        || name == "submit.lock"
    {
        return Kind::Local;
    }
    if name == "ledger.jsonl" {
        return Kind::Log;
    }
    if has("tasks") && name.ends_with(".toml") {
        return Kind::Task;
    }
    if has("approvals") && name.ends_with(".toml") {
        return Kind::Approval;
    }
    if let Some(i) = parts.iter().position(|p| p == "places") {
        return parts
            .get(i + 1)
            .map(|h| Kind::Owned(h.clone()))
            .unwrap_or(Kind::Other);
    }
    if let Some(i) = parts.iter().position(|p| p == "holds") {
        // `global/holds/<host>/…` is a computer's own; `projects/<key>/holds/…` is a branch hold.
        if parts.first().is_some_and(|p| p == "global") {
            return parts
                .get(i + 1)
                .map(|h| Kind::Owned(h.clone()))
                .unwrap_or(Kind::Other);
        }
        return Kind::Once;
    }
    if has("thoughts") || has("proposals") || has("tidy") || has("access") {
        return Kind::Once;
    }
    Kind::Other
}

/// Merges the store at `theirs` into the store at `ours`. `me` is this computer's name.
pub fn merge_store(ours: &Path, theirs: &Path, me: &str) -> Result<Merged> {
    let mut m = Merged::default();
    for rel in files(theirs) {
        let (a, b) = (ours.join(&rel), theirs.join(&rel));
        let k = kind(&rel);
        if k == Kind::Local {
            continue;
        }
        let theirs_text = std::fs::read_to_string(&b).unwrap_or_default();
        if !a.exists() {
            // Our own files are ours to delete: a hold we released must not come back.
            if matches!(&k, Kind::Owned(h) if h == me) {
                continue;
            }
            if let Some(dir) = a.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::copy(&b, &a)?;
            m.added += 1;
            continue;
        }
        let ours_text = std::fs::read_to_string(&a).unwrap_or_default();
        if ours_text == theirs_text {
            m.unchanged += 1;
            continue;
        }
        let merged = match &k {
            Kind::Log => Some(merge_lines(&ours_text, &theirs_text)),
            Kind::Task => match (
                toml::from_str::<Task>(&ours_text),
                toml::from_str::<Task>(&theirs_text),
            ) {
                (Ok(x), Ok(y)) => toml::to_string_pretty(&merge_task(&x, &y)).ok(),
                _ => None,
            },
            Kind::Approval => match (
                toml::from_str::<Approval>(&ours_text),
                toml::from_str::<Approval>(&theirs_text),
            ) {
                (Ok(x), Ok(y)) => toml::to_string_pretty(&merge_approval(&x, &y)).ok(),
                _ => None,
            },
            // The owner's copy is the truth. Between two computers that are both not the owner,
            // the copy written later is the one that came from the owner more recently.
            Kind::Owned(h) if h == me => Some(ours_text.clone()),
            Kind::Owned(_) => Some(
                std::cmp::max(
                    (stamp(&ours_text), ours_text.clone()),
                    (stamp(&theirs_text), theirs_text.clone()),
                )
                .1,
            ),
            // Two different files under one unique name should not happen; keep the larger text
            // so that the result does not depend on which side merges.
            Kind::Once => Some(std::cmp::max(ours_text.clone(), theirs_text.clone())),
            Kind::Local => None,
            Kind::Other => None,
        };
        match merged {
            Some(text) if text != ours_text => {
                std::fs::write(&a, text)?;
                m.updated += 1;
            }
            Some(_) => m.unchanged += 1,
            None => m.unresolved.push(rel.to_string_lossy().to_string()),
        }
    }
    Ok(m)
}

fn run_ok(program: &str, args: &[&str]) -> Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("failed to run {program}"))?;
    if !out.status.success() {
        bail!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

pub fn run(args: &SyncArgs, _cwd: &Path) -> Result<bool> {
    let store = DocsStore::open();
    store.ensure()?;
    let me = crate::res::host();
    let local = Path::new(&args.from);
    let (theirs, remote) = if local.is_dir() {
        (local.to_path_buf(), None)
    } else if args.from.contains('@') || !args.from.contains('/') {
        // Fetch a copy over SSH; nothing on the other computer is changed by this.
        let tmp = std::env::temp_dir().join(format!(
            "pado-sync-{}-{}",
            std::process::id(),
            args.from.replace(['@', ':', '/'], "_")
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        let src = format!("{}:{}/", args.from, args.remote_path.trim_end_matches('/'));
        run_ok(
            "rsync",
            &[
                "-a",
                "--exclude",
                ".git",
                "--exclude",
                "sessions",
                "--exclude",
                "seats",
                &src,
                &format!("{}/", tmp.display()),
            ],
        )
        .with_context(|| format!("could not fetch the store from {}", args.from))?;
        (tmp, Some(args.from.clone()))
    } else {
        bail!("`{}` is neither a folder nor `user@host`", args.from);
    };
    let m = merge_store(store.root(), &theirs, &me)?;
    store.commit("sync: merged another computer's records");
    println!(
        "Merged: {} new, {} updated, {} already the same.",
        m.added, m.updated, m.unchanged
    );
    for p in &m.unresolved {
        println!("  kept ours (no merge rule for this file): {p}");
    }
    if args.push {
        let Some(host) = remote else {
            bail!("`--push` needs `user@host`");
        };
        // Hand over a copy and let the other side merge it by the same rules.
        let inbox = format!(".cache/pado-inbox/{me}");
        run_ok("ssh", &[&host, "mkdir", "-p", &inbox])?;
        run_ok(
            "rsync",
            &[
                "-a",
                "--delete",
                "--exclude",
                ".git",
                "--exclude",
                "sessions",
                "--exclude",
                "seats",
                &format!("{}/", store.root().display()),
                &format!("{host}:{inbox}/"),
            ],
        )?;
        match run_ok("ssh", &[&host, "pado", "sync", &inbox]) {
            Ok(()) => println!("{host} merged our records."),
            Err(e) => println!(
                "Our records are waiting on {host} in ~/{inbox}; run `pado sync ~/{inbox}` there ({e})."
            ),
        }
    }
    if remote_is_tmp(&theirs) {
        let _ = std::fs::remove_dir_all(&theirs);
    }
    Ok(true)
}

fn remote_is_tmp(p: &Path) -> bool {
    p.starts_with(std::env::temp_dir())
        && p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("pado-sync-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Receipt;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn temp(tag: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("manta-sync-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Temp(d)
    }
    fn put(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    fn task(state: &str, updated: u64, receipts: &[u64]) -> Task {
        Task {
            id: "t1".into(),
            title: "ship".into(),
            intent: String::new(),
            state: state.into(),
            branch: String::new(),
            workdir: String::new(),
            host: "a".into(),
            agent: String::new(),
            created: 1,
            updated,
            note: String::new(),
            receipts: receipts
                .iter()
                .map(|t| Receipt {
                    time: *t,
                    head: format!("h{t}"),
                    commits: 1,
                    checks: vec![],
                })
                .collect(),
            parent: String::new(),
            owner: String::new(),
            due: String::new(),
            done_when: String::new(),
            limits: vec![],
            area: vec![],
            engine: String::new(),
            mode: String::new(),
        }
    }
    fn approval(state: &str, decided: u64) -> Approval {
        Approval {
            id: "a1".into(),
            title: "install".into(),
            detail: String::new(),
            agent: "claude".into(),
            host: "a".into(),
            place: String::new(),
            created: 1,
            state: state.into(),
            comment: String::new(),
            decided,
        }
    }

    #[test]
    fn task_merge_is_a_join() {
        let cases = [
            task("planned", 5, &[]),
            task("active", 3, &[10]),
            task("done", 2, &[10, 20]),
            task("active", 9, &[30]),
            task("dropped", 2, &[]),
        ];
        for a in &cases {
            assert_eq!(&merge_task(a, a), a, "idempotent");
            for b in &cases {
                assert_eq!(merge_task(a, b), merge_task(b, a), "commutative");
                for c in &cases {
                    assert_eq!(
                        merge_task(&merge_task(a, b), c),
                        merge_task(a, &merge_task(b, c)),
                        "associative"
                    );
                }
            }
        }
        // further along wins even when it was written earlier, and no receipt is lost
        let m = merge_task(&task("active", 9, &[30]), &task("done", 2, &[10, 20]));
        assert_eq!((m.state.as_str(), m.receipts.len()), ("done", 3));
    }

    #[test]
    fn approval_merge_is_a_join_and_the_first_decision_stands() {
        let cases = [
            approval("pending", 0),
            approval("approved", 50),
            approval("rejected", 40),
            approval("rejected", 50),
            approval("approved", 70),
        ];
        for a in &cases {
            assert_eq!(&merge_approval(a, a), a);
            for b in &cases {
                assert_eq!(merge_approval(a, b), merge_approval(b, a));
                for c in &cases {
                    assert_eq!(
                        merge_approval(&merge_approval(a, b), c),
                        merge_approval(a, &merge_approval(b, c))
                    );
                }
            }
        }
        assert_eq!(
            merge_approval(&approval("pending", 0), &approval("approved", 50)).state,
            "approved"
        );
        assert_eq!(
            merge_approval(&approval("approved", 70), &approval("rejected", 40)).state,
            "rejected"
        );
        assert_eq!(
            merge_approval(&approval("approved", 50), &approval("rejected", 50)).state,
            "rejected"
        );
    }

    #[test]
    fn two_computers_converge_whatever_the_order() {
        let (a, b) = (temp("a"), temp("b"));
        // computer a: gave an order, accepted one piece of work, holds a board
        put(
            &a.0,
            "projects/p/tasks/t1.toml",
            &toml::to_string_pretty(&task("active", 5, &[10])).unwrap(),
        );
        put(
            &a.0,
            "projects/p/ledger.jsonl",
            "{\"time\":10,\"branch\":\"x\"}\n",
        );
        put(&a.0, "projects/p/places/a", "/home/a/p");
        put(
            &a.0,
            "global/holds/a/ttyUSB0.toml",
            "name = \"/dev/ttyUSB0\"",
        );
        put(
            &a.0,
            "global/approvals/a1.toml",
            &toml::to_string_pretty(&approval("pending", 0)).unwrap(),
        );
        put(&a.0, "projects/p/sessions/s1.txt", "local only");
        // computer b: finished the same task, accepted another piece, decided the approval
        put(
            &b.0,
            "projects/p/tasks/t1.toml",
            &toml::to_string_pretty(&task("done", 4, &[20])).unwrap(),
        );
        put(
            &b.0,
            "projects/p/ledger.jsonl",
            "{\"time\":20,\"branch\":\"y\"}\n",
        );
        put(&b.0, "projects/p/places/b", "C:/p");
        put(&b.0, "projects/p/thoughts/n1.md", "# note from b");
        put(
            &b.0,
            "global/approvals/a1.toml",
            &toml::to_string_pretty(&approval("approved", 50)).unwrap(),
        );

        // a pulls b, then b pulls a — and once more each way, which must change nothing
        merge_store(&a.0, &b.0, "a").unwrap();
        merge_store(&b.0, &a.0, "b").unwrap();
        let again_a = merge_store(&a.0, &b.0, "a").unwrap();
        let again_b = merge_store(&b.0, &a.0, "b").unwrap();
        assert_eq!(
            (
                again_a.added,
                again_a.updated,
                again_b.added,
                again_b.updated
            ),
            (0, 0, 0, 0)
        );

        for rel in [
            "projects/p/tasks/t1.toml",
            "projects/p/ledger.jsonl",
            "global/approvals/a1.toml",
            "projects/p/places/a",
            "projects/p/places/b",
            "projects/p/thoughts/n1.md",
            "global/holds/a/ttyUSB0.toml",
        ] {
            assert_eq!(
                std::fs::read_to_string(a.0.join(rel)).unwrap(),
                std::fs::read_to_string(b.0.join(rel)).unwrap(),
                "{rel} is the same on both"
            );
        }
        let t: Task =
            toml::from_str(&std::fs::read_to_string(a.0.join("projects/p/tasks/t1.toml")).unwrap())
                .unwrap();
        assert_eq!((t.state.as_str(), t.receipts.len()), ("done", 2));
        assert_eq!(
            std::fs::read_to_string(a.0.join("projects/p/ledger.jsonl"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert!(
            std::fs::read_to_string(a.0.join("global/approvals/a1.toml"))
                .unwrap()
                .contains("approved")
        );
        assert!(
            !b.0.join("projects/p/sessions/s1.txt").exists(),
            "session-local files stay where they are"
        );

        // a releases its board (marked released, not deleted): b learns of it, and a third
        // computer that only ever talks to b learns of it from b
        put(&a.0, "global/holds/a/ttyUSB0.toml", "released = 99\n");
        let c = temp("c");
        put(
            &c.0,
            "global/holds/a/ttyUSB0.toml",
            "name = \"/dev/ttyUSB0\"\nsince = 5\n",
        );
        merge_store(&b.0, &a.0, "b").unwrap();
        merge_store(&c.0, &b.0, "c").unwrap();
        merge_store(&a.0, &c.0, "a").unwrap();
        for s in [&a, &b, &c] {
            assert_eq!(
                std::fs::read_to_string(s.0.join("global/holds/a/ttyUSB0.toml")).unwrap(),
                "released = 99\n"
            );
        }
    }
}
