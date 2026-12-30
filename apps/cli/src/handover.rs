//! Moving work from one session to the next, cheaply.
//!
//! A session that goes on reads its whole conversation again on every turn; a session that
//! stops takes what it knew with it. Both are paid in tokens. The way out is a short session
//! and a small packet: what was wanted, what was decided, where the work stands, what comes
//! next. The leaving session writes it with one command — `pado handover` when the work is
//! not finished, `pado finish` when it is — and that same command commits and puts the work
//! on the main line, so nothing waits in a folder only one session knew about. The next
//! session, in any agent program, is shown the packet when it starts.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::docs::DocsStore;
use crate::task::{Home, Task};

const DIR: &str = "handover";
/// A packet is read by every session that starts in the project: it must stay small.
const MAX_ITEMS: usize = 12;
const MAX_ITEM_CHARS: usize = 400;

#[derive(clap::Args, Debug, Clone)]
pub struct HandArgs {
    /// What was done, in one line (also the commit message when there is something to commit)
    #[arg(short = 'm', long)]
    pub message: String,
    /// What is settled from now on (repeatable). Say who decided: the user, or you
    #[arg(long)]
    pub decision: Vec<String>,
    /// What comes next (repeatable) — for `handover`, at least one
    #[arg(long)]
    pub next: Vec<String>,
    /// What is still undecided (repeatable)
    #[arg(long)]
    pub open: Vec<String>,
    /// Command that must succeed before the work is accepted (repeatable)
    #[arg(long)]
    pub check: Vec<String>,
    /// Who is writing, e.g. `claude`, `codex`
    #[arg(long, default_value = "agent")]
    pub agent: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Packet {
    /// The task id, or `main` for work done straight on the main line.
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub intent: String,
    #[serde(default)]
    pub done_when: String,
    #[serde(default)]
    pub area: Vec<String>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub workdir: String,
    /// One line per session that worked on it, oldest first.
    #[serde(default)]
    pub done: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub next: Vec<String>,
    #[serde(default)]
    pub open: Vec<String>,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub time: u64,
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

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn tidy(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|i| i.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|i| !i.is_empty())
        .map(|i| i.chars().take(MAX_ITEM_CHARS).collect())
        .collect()
}

/// Adds what is new, keeps the order, drops the oldest beyond the limit.
fn merged(old: &[String], new: &[String]) -> Vec<String> {
    let mut out: Vec<String> = old.to_vec();
    for n in tidy(new) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    let extra = out.len().saturating_sub(MAX_ITEMS);
    out.split_off(extra)
}

fn dir_for(repo: &Path) -> PathBuf {
    DocsStore::open().project_dir(repo).join(DIR)
}

fn file_for(repo: &Path, id: &str) -> PathBuf {
    let safe: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir_for(repo).join(format!("{safe}.json"))
}

pub fn load(repo: &Path, id: &str) -> Option<Packet> {
    serde_json::from_str(&std::fs::read_to_string(file_for(repo, id)).ok()?).ok()
}

pub fn load_all(repo: &Path) -> Vec<Packet> {
    let mut all: Vec<Packet> = std::fs::read_dir(dir_for(repo))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| serde_json::from_str(&t).ok())
                .collect()
        })
        .unwrap_or_default();
    all.sort_by_key(|p: &Packet| std::cmp::Reverse(p.time));
    all
}

/// The packet as the next session reads it.
pub fn render(p: &Packet) -> String {
    let mut s = format!("## {}", p.title);
    if p.id != "main" {
        s.push_str(&format!(" (task {})", p.id));
    }
    s.push('\n');
    let line = |s: &mut String, label: &str, v: &str| {
        if !v.trim().is_empty() {
            s.push_str(&format!("{label}: {}\n", v.trim()));
        }
    };
    line(&mut s, "Why", &p.intent);
    line(&mut s, "Done when", &p.done_when);
    line(&mut s, "May change", &p.area.join(", "));
    let list = |s: &mut String, label: &str, v: &[String]| {
        if !v.is_empty() {
            s.push_str(&format!("{label}:\n"));
            for i in v {
                s.push_str(&format!("- {i}\n"));
            }
        }
    };
    list(&mut s, "Decided — keep to these", &p.decisions);
    list(&mut s, "Done so far (already on the main line)", &p.done);
    list(&mut s, "Next", &p.next);
    list(&mut s, "Undecided", &p.open);
    if !p.workdir.is_empty() && Path::new(&p.workdir).is_dir() {
        s.push_str(&format!(
            "Continue in its folder: `{}` (branch `{}`).\n",
            p.workdir, p.branch
        ));
    }
    s
}

/// What a starting session is shown: the work that was handed over in this project.
pub fn summary_for(repo: &Path) -> Option<String> {
    let all = load_all(repo);
    if all.is_empty() {
        return None;
    }
    let mut s = String::from(
        "Handed over to you. This is work in progress from an earlier session: continue it from here — do not start over, and do not re-read what is already settled below.\n",
    );
    for p in all.iter().take(4) {
        s.push('\n');
        s.push_str(&render(p));
    }
    if all.len() > 4 {
        s.push_str(&format!(
            "\n({} more: `pado handover-list`)\n",
            all.len() - 4
        ));
    }
    Some(s)
}

fn current_task(repo: &Path, branch: &str) -> Option<Task> {
    Home::of(repo)
        .load()
        .into_iter()
        .find(|t| t.branch == branch && !matches!(t.state.as_str(), "done" | "dropped"))
}

/// `pado handover` (`done == false`) and `pado finish` (`done == true`).
pub fn run(args: &HandArgs, cwd: &Path, done: bool) -> Result<bool> {
    let root = PathBuf::from(
        git(cwd, &["rev-parse", "--show-toplevel"]).context("not inside a Git repository")?,
    );
    let message = args
        .message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if message.is_empty() {
        bail!("say what was done: `-m \"<one line>\"`");
    }
    if !done && tidy(&args.next).is_empty() {
        bail!(
            "a handover says what comes next: add `--next \"<the next step>\"` (or use `pado finish` when nothing is left)"
        );
    }
    let branch = git(&root, &["branch", "--show-current"]).unwrap_or_default();
    let task = current_task(&root, &branch);
    // The main checkout outlives the task folder, which `finish` removes.
    let main = git(
        &root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map(PathBuf::from)
    .and_then(|p| p.parent().map(Path::to_path_buf))
    .unwrap_or_else(|| root.clone());

    // 1. Nothing stays uncommitted: what one session leaves in a folder, the next cannot see.
    let dirty = git(&root, &["status", "--porcelain"]).unwrap_or_default();
    if !dirty.is_empty() {
        let _ = git(&root, &["add", "-A"]);
        let committed = Command::new("git")
            .args(["commit", "-q", "-m", &message])
            .current_dir(&root)
            .status()
            .is_ok_and(|s| s.success());
        if !committed {
            bail!(
                "could not commit (a hook or the Git identity refused it); commit by hand and run this again"
            );
        }
        println!("Committed: {message}");
    }

    // 2. The main line gets it.
    if task.is_some() {
        let submit = crate::submit::SubmitArgs {
            base: None,
            rebase: true,
            check: args.check.clone(),
            no_reads: false,
            no_rules: false,
            hold: None,
            done,
            cleanup: false,
        };
        if !crate::submit::run(&submit, &root)? {
            println!(
                "Not handed over yet: the work is not on the main line. Fix what is reported above and run the same command again."
            );
            return Ok(false);
        }
    }

    // 3. The packet.
    let id = task
        .as_ref()
        .map(|t| t.id.clone())
        .unwrap_or_else(|| "main".into());
    let old = load(&main, &id).unwrap_or_default();
    let file = file_for(&main, &id);
    let decisions = merged(&old.decisions, &args.decision);
    let all_done = merged(&old.done, std::slice::from_ref(&message));
    if done {
        // The task is closed; what was decided outlives it as a record of the project.
        let _ = std::fs::remove_file(&file);
        let open = tidy(&args.open);
        if !decisions.is_empty() || !open.is_empty() {
            let note = crate::notes::NoteCommand::Add {
                title: task
                    .as_ref()
                    .map(|t| t.title.clone())
                    .unwrap_or_else(|| message.clone()),
                intent: task
                    .as_ref()
                    .map(|t| vec![t.intent.clone()])
                    .unwrap_or_default(),
                decision: decisions,
                reversed: Vec::new(),
                result: all_done,
                open,
                agent: args.agent.clone(),
                mode: String::new(),
            };
            crate::notes::run(&note, &main)?;
        }
        println!("Finished. Nothing is left for the next session to pick up.");
    } else {
        let p = Packet {
            id: id.clone(),
            title: task
                .as_ref()
                .map(|t| t.title.clone())
                .unwrap_or_else(|| old.title.clone()),
            intent: task
                .as_ref()
                .map(|t| t.intent.clone())
                .unwrap_or(old.intent),
            done_when: task
                .as_ref()
                .map(|t| t.done_when.clone())
                .unwrap_or(old.done_when),
            area: task.as_ref().map(|t| t.area.clone()).unwrap_or(old.area),
            branch: task.as_ref().map(|t| t.branch.clone()).unwrap_or(branch),
            workdir: task.as_ref().map(|t| t.workdir.clone()).unwrap_or_default(),
            done: all_done,
            decisions,
            next: tidy(&args.next),
            open: merged(&[], &args.open),
            by: args.agent.clone(),
            time: now(),
        };
        let p = Packet {
            title: if p.title.is_empty() {
                message.clone()
            } else {
                p.title
            },
            ..p
        };
        std::fs::create_dir_all(dir_for(&main))?;
        std::fs::write(&file, serde_json::to_string_pretty(&p)?)?;
        println!(
            "Handed over. The next session in this project starts from this, in any agent program:\n\n{}",
            render(&p)
        );
        println!("Tell the user to continue in a new session; this one can stop here.");
    }
    Ok(true)
}

/// `pado handover-list`: every packet of the project, as a starting session would read them.
pub fn list(cwd: &Path) -> Result<bool> {
    let root = PathBuf::from(
        git(cwd, &["rev-parse", "--show-toplevel"]).context("not inside a Git repository")?,
    );
    let all = load_all(&root);
    if all.is_empty() {
        println!("Nothing is handed over in this project.");
    }
    for p in all {
        println!("{}", render(&p));
    }
    Ok(true)
}

/// How many tokens the conversation carries, read from the end of a Claude Code transcript.
/// Every turn reads this much again.
pub fn context_tokens(transcript: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(transcript).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(400_000))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let text = String::from_utf8_lossy(&tail);
    text.lines().rev().find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        let u = &v["message"]["usage"];
        let n = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .filter_map(|k| u[k].as_u64())
        .sum::<u64>();
        (v["type"] == "assistant" && n > 0).then_some(n)
    })
}

/// When a session has grown past the limit: what to tell it, once per step of growth.
pub fn too_long(transcript: &Path, session: &str) -> Option<String> {
    let limit: u64 = std::env::var("PADO_CONTEXT_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150_000);
    if limit == 0 {
        return None;
    }
    let n = context_tokens(transcript)?;
    if n < limit {
        return None;
    }
    // Say it again only after the conversation has grown by another third of the limit.
    let mark = rustcode_storage::AppPaths::resolve()
        .data_dir
        .join("cache")
        .join("context")
        .join(format!(
            "{}.txt",
            session
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect::<String>()
        ));
    let last: u64 = std::fs::read_to_string(&mark)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    if last > 0 && n < last + limit / 3 {
        return None;
    }
    if let Some(d) = mark.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&mark, n.to_string());
    Some(format!(
        "pado: this conversation now carries about {}k tokens, and every further turn reads all of it again. Finish the step you are on, then hand over: `pado handover -m \"<what is done>\" --next \"<what comes next>\" --decision \"<what is settled>\"`, and tell the user to continue in a new session — it starts from the handover, not from this conversation. (If the user wants to stay in this session, say so and go on.)",
        n / 1000
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> String {
        x.to_string()
    }

    #[test]
    fn decisions_accumulate_without_repeats_and_stay_bounded() {
        let a = merged(
            &[s("VAT is included")],
            &[s("VAT  is included"), s("floor to 10 won")],
        );
        assert_eq!(a, vec![s("VAT is included"), s("floor to 10 won")]);
        let many: Vec<String> = (0..30).map(|i| format!("d{i}")).collect();
        let kept = merged(&[], &many);
        assert_eq!(kept.len(), MAX_ITEMS);
        assert_eq!(kept.last().unwrap(), "d29");
    }

    #[test]
    fn a_packet_reads_as_instructions_and_skips_empty_parts() {
        let p = Packet {
            id: s("t1"),
            title: s("Invoices"),
            intent: s("customers need totals"),
            decisions: vec![s("prices include VAT (user)")],
            done: vec![s("line_total, discount, vat")],
            next: vec![s("invoice_total")],
            ..Default::default()
        };
        let text = render(&p);
        assert!(text.contains("## Invoices (task t1)"));
        assert!(text.contains("Decided — keep to these:\n- prices include VAT (user)"));
        assert!(text.contains("Next:\n- invoice_total"));
        assert!(!text.contains("Undecided") && !text.contains("May change"));
    }

    #[test]
    fn the_context_size_is_read_from_the_last_answer() {
        let dir = std::env::temp_dir().join(format!("pado-ctx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.jsonl");
        std::fs::write(
            &f,
            "{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":5,\"cache_read_input_tokens\":100}}}\n\
             {\"type\":\"user\",\"message\":{}}\n\
             {\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":200000,\"cache_creation_input_tokens\":3}}}\n\
             {\"type\":\"user\",\"message\":{}}\n",
        )
        .unwrap();
        assert_eq!(context_tokens(&f), Some(200_010));
        assert_eq!(context_tokens(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
