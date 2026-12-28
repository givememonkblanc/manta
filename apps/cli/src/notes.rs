//! `manta note` — the agent writes down how the intent moved, by itself.
//!
//! In agent-driven work the rules hardly change; what changes constantly is the intent. People
//! find out what they want by looking at results, so the direction turns many times a day, and
//! that trail is exactly what gets lost: it lives in one session's transcript and nowhere else.
//! A note is the compact record a session leaves when a piece of work is done or the direction
//! has turned — what was wanted, what was decided, what was given up, what is still open — so
//! the next session, in any agent, starts from the trail instead of from nothing.
//!
//! Notes are Markdown files in the private documents store (`thoughts/` in the project's
//! folder), in the same format Manta IDE reads and shows as a timeline.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Subcommand;

use crate::docs::DocsStore;

const NOTES_DIR: &str = "thoughts";

#[derive(Subcommand, Debug, Clone)]
pub enum NoteCommand {
    /// Record what this session wanted, decided and gave up
    Add {
        /// One short line naming the work
        #[arg(long)]
        title: String,
        /// What the user wanted (repeatable). Include how the request changed
        #[arg(long)]
        intent: Vec<String>,
        /// What is settled from now on (repeatable). Say who decided: the user, or you
        #[arg(long)]
        decision: Vec<String>,
        /// An earlier decision or direction that was given up (repeatable); append
        /// `::<id of the earlier note>` when it reverses a recorded decision
        #[arg(long)]
        reversed: Vec<String>,
        /// What exists now because of this work (repeatable)
        #[arg(long)]
        result: Vec<String>,
        /// What is still undecided or unfinished (repeatable)
        #[arg(long)]
        open: Vec<String>,
        /// Who is writing, e.g. `claude`, `codex`
        #[arg(long, default_value = "agent")]
        agent: String,
        /// Permission mode of the session, if known
        #[arg(long, default_value = "")]
        mode: String,
    },
    /// Show the recent notes (what a new session reads to pick up the trail)
    List {
        /// How many notes, newest last
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub created: String,
    pub engine: String,
    pub mode: String,
    pub branch: String,
    pub commits: Vec<String>,
    pub intent: Vec<String>,
    pub decisions: Vec<String>,
    /// `(what, id of the note it supersedes)`
    pub reversed: Vec<(String, Option<String>)>,
    pub result: Vec<String>,
    pub open: Vec<String>,
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Note {
    /// Markdown with a small front-matter block; the format shared with Manta IDE.
    pub fn to_markdown(&self) -> String {
        let mut out = format!(
            "---\nid: {}\ncreated: {}\nengine: {}\nmode: {}\nbranch: {}\ncommits: {}\n---\n\n# {}\n\n",
            self.id,
            self.created,
            one_line(&self.engine),
            one_line(&self.mode),
            one_line(&self.branch),
            self.commits.join(" "),
            if self.title.trim().is_empty() {
                "Untitled".to_string()
            } else {
                one_line(&self.title)
            },
        );
        let mut section = |heading: &str, items: Vec<String>| {
            out.push_str(&format!("## {heading}\n\n"));
            if items.is_empty() {
                out.push_str("- (none)\n");
            }
            for item in items {
                out.push_str(&format!("- {}\n", one_line(&item)));
            }
            out.push('\n');
        };
        section("Intent", self.intent.clone());
        section("Decisions", self.decisions.clone());
        section(
            "Reversed",
            self.reversed
                .iter()
                .map(|(what, id)| match id {
                    Some(id) => format!("{what} (supersedes {id})"),
                    None => what.clone(),
                })
                .collect(),
        );
        section("Result", self.result.clone());
        section("Open", self.open.clone());
        out
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.replace("\r\n", "\n");
        let rest = text.strip_prefix("---\n")?;
        let (front, body) = rest.split_once("\n---")?;
        let mut note = Note::default();
        for line in front.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim().to_string();
            match key.trim() {
                "id" => note.id = value,
                "created" => note.created = value,
                "engine" => note.engine = value,
                "mode" => note.mode = value,
                "branch" => note.branch = value,
                "commits" => note.commits = value.split_whitespace().map(String::from).collect(),
                _ => {}
            }
        }
        if note.id.is_empty() {
            return None;
        }
        let mut current = String::new();
        for line in body.lines() {
            if let Some(title) = line.strip_prefix("# ") {
                note.title = title.trim().to_string();
            } else if let Some(heading) = line.strip_prefix("## ") {
                current = heading.trim().to_ascii_lowercase();
            } else if let Some(item) = line
                .trim_start()
                .strip_prefix("- ")
                .or_else(|| line.trim_start().strip_prefix("* "))
            {
                let item = item.trim();
                if item.is_empty() || item == "(none)" {
                    continue;
                }
                match current.as_str() {
                    "intent" => note.intent.push(item.to_string()),
                    "decisions" => note.decisions.push(item.to_string()),
                    "result" => note.result.push(item.to_string()),
                    "open" => note.open.push(item.to_string()),
                    "reversed" => note.reversed.push(split_supersedes(item)),
                    _ => {}
                }
            }
        }
        Some(note)
    }
}

/// `"text (supersedes <id>)"` → `(text, Some(id))`.
fn split_supersedes(item: &str) -> (String, Option<String>) {
    if let Some(start) = item.rfind("(supersedes ")
        && item.ends_with(')')
    {
        let id = item[start + "(supersedes ".len()..item.len() - 1].trim();
        if !id.is_empty() && !id.contains(' ') {
            return (item[..start].trim().to_string(), Some(id.to_string()));
        }
    }
    (item.to_string(), None)
}

/// `"text::<id>"` as given on the command line → `(text, Some(id))`.
fn split_reversed_arg(arg: &str) -> (String, Option<String>) {
    match arg.rsplit_once("::") {
        Some((what, id)) if !id.trim().is_empty() && !id.contains(' ') => {
            (what.trim().to_string(), Some(id.trim().to_string()))
        }
        _ => (arg.trim().to_string(), None),
    }
}

/// UTC calendar fields for a Unix time, without a date library.
pub fn utc_fields(unix: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (unix / 86_400) as i64;
    let secs = (unix % 86_400) as u32;
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// `YYYYMMDD-HHMMSS-xxxx`: sorts by time, unique enough within one project.
pub fn note_id(unix: u64, salt: u32) -> String {
    let (y, mo, d, h, mi, s) = utc_fields(unix);
    format!(
        "{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{:04x}",
        salt & 0xffff
    )
}

fn iso(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_fields(unix);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.000Z")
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

pub fn load_all(dir: &Path) -> Vec<Note> {
    let mut notes: Vec<Note> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| Note::parse(&t))
                .collect()
        })
        .unwrap_or_default();
    notes.sort_by(|a, b| a.id.cmp(&b.id));
    notes
}

/// The recent trail as an agent should read it: oldest first, reversals spelled out.
pub fn render(notes: &[Note], limit: usize) -> String {
    let recent = &notes[notes.len().saturating_sub(limit)..];
    let mut out = String::from(
        "Recent thought records for this project (oldest first; later ones override earlier ones, and anything under \"reversed\" is no longer true):\n",
    );
    for n in recent {
        let date = n.created.get(..10).unwrap_or("");
        out.push_str(&format!(
            "- [{}] {} ({date}, {})\n",
            n.id, n.title, n.engine
        ));
        let mut list = |label: &str, items: Vec<String>| {
            for item in items {
                out.push_str(&format!("    {label}: {item}\n"));
            }
        };
        list("intent", n.intent.clone());
        list("decided", n.decisions.clone());
        list(
            "reversed",
            n.reversed.iter().map(|(w, _)| w.clone()).collect(),
        );
        list("open", n.open.clone());
    }
    out
}

/// A section for `manta rules show`, so the trail reaches every new session automatically.
pub fn summary_for(repo: &Path) -> Option<String> {
    let dir = DocsStore::open().project_dir(repo).join(NOTES_DIR);
    let notes = load_all(&dir);
    (!notes.is_empty()).then(|| render(&notes, 3))
}

pub fn run(command: &NoteCommand, cwd: &Path) -> Result<bool> {
    let repo = PathBuf::from(
        git(cwd, &["rev-parse", "--show-toplevel"])
            .context("not inside a Git repository")?
            .trim(),
    );
    let store = DocsStore::open();
    let dir = store.project_dir(&repo).join(NOTES_DIR);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    run_in(command, &repo, &store, &dir, now)
}

/// Agents often fill a field they have nothing for with "none" in some language. That is not an
/// item.
fn meaningful(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|i| i.trim().to_string())
        .filter(|i| {
            let plain = i
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase();
            !matches!(
                plain.as_str(),
                "" | "none" | "n/a" | "na" | "nothing" | "없음" | "해당 없음" | "해당없음" | "なし"
            )
        })
        .collect()
}

pub fn run_in(
    command: &NoteCommand,
    repo: &Path,
    store: &DocsStore,
    dir: &Path,
    now: u64,
) -> Result<bool> {
    match command {
        NoteCommand::Add {
            title,
            intent,
            decision,
            reversed,
            result,
            open,
            agent,
            mode,
        } => {
            let (intent, decision, reversed, result, open) = (
                &meaningful(intent),
                &meaningful(decision),
                &meaningful(reversed),
                &meaningful(result),
                &meaningful(open),
            );
            if intent.is_empty()
                && decision.is_empty()
                && reversed.is_empty()
                && result.is_empty()
                && open.is_empty()
            {
                bail!(
                    "a note needs at least one of --intent, --decision, --reversed, --result or --open"
                );
            }
            let earlier = load_all(dir);
            // Commits made since the previous note are what this note is about.
            let since = earlier
                .last()
                .map(|n| n.created.clone())
                .filter(|c| !c.is_empty());
            let mut log_args = vec!["log", "--no-color", "-n", "30", "--format=%h"];
            let since_arg;
            if let Some(ts) = &since {
                since_arg = format!("--since={ts}");
                log_args.push(&since_arg);
            } else {
                log_args.push("--since=24 hours ago");
            }
            let mut commits: Vec<String> = git(repo, &log_args)
                .unwrap_or_default()
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            commits.reverse();

            let reversed: Vec<(String, Option<String>)> =
                reversed.iter().map(|r| split_reversed_arg(r)).collect();
            for (_, id) in &reversed {
                if let Some(id) = id
                    && !earlier.iter().any(|n| &n.id == id)
                {
                    bail!(
                        "--reversed refers to `{id}`, which is not an existing note (see `manta note list`)"
                    );
                }
            }
            let note = Note {
                id: note_id(now, std::process::id()),
                title: title.clone(),
                created: iso(now),
                engine: agent.clone(),
                mode: mode.clone(),
                branch: git(repo, &["branch", "--show-current"])
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                commits,
                intent: intent.clone(),
                decisions: decision.clone(),
                reversed,
                result: result.clone(),
                open: open.clone(),
            };
            std::fs::create_dir_all(dir)?;
            std::fs::write(dir.join(format!("{}.md", note.id)), note.to_markdown())?;
            store.commit(&format!("note: {}", one_line(title)));
            println!(
                "manta note: recorded {} (private store, not in the project).",
                note.id
            );
            Ok(true)
        }
        NoteCommand::List { limit } => {
            let notes = load_all(dir);
            if notes.is_empty() {
                println!("No thought records for this project yet.");
            } else {
                print!("{}", render(&notes, (*limit).max(1)));
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("manta-note-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ids_and_timestamps_come_out_in_utc() {
        // 2026-12-29 01:02:03 UTC
        let t = 1_798_506_123;
        assert_eq!(utc_fields(t), (2026, 12, 29, 1, 2, 3));
        assert_eq!(note_id(t, 0x1_8000), "20261229-010203-8000");
        assert_eq!(iso(t), "2026-12-29T01:02:03.000Z");
        assert_eq!(utc_fields(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_fields(951_782_400), (2000, 2, 29, 0, 0, 0)); // leap day
    }

    #[test]
    fn a_note_round_trips_and_matches_the_format_the_ide_reads() {
        let note = Note {
            id: "20261229-010203-00aa".into(),
            title: "보증 판정\n추가".into(),
            created: "2026-12-29T01:02:03.000Z".into(),
            engine: "claude".into(),
            mode: "build".into(),
            branch: "as-mvp".into(),
            commits: vec!["9f0e1d2".into(), "a1b2c3d".into()],
            intent: vec!["보증 기간으로 유상/무상을 자동 판정한다".into()],
            decisions: vec!["상태 흐름은 접수 → 배정 → 방문완료 → 종결 (사용자 결정)".into()],
            reversed: vec![
                (
                    "상태 흐름을 셋으로 둔다".into(),
                    Some("20261229-000000-0001".into()),
                ),
                ("임의 비밀번호 출력".into(), None),
            ],
            result: vec![],
            open: vec!["장비 등록 화면".into()],
        };
        let text = note.to_markdown();
        assert!(text.starts_with(
            "---\nid: 20261229-010203-00aa\ncreated: 2026-12-29T01:02:03.000Z\nengine: claude\n"
        ));
        assert!(
            text.contains("\n# 보증 판정 추가\n"),
            "titles are kept on one line: {text}"
        );
        assert!(text.contains("## Reversed\n\n- 상태 흐름을 셋으로 둔다 (supersedes 20261229-000000-0001)\n- 임의 비밀번호 출력\n"));
        assert!(text.contains("## Result\n\n- (none)\n"));
        let back = Note::parse(&text).unwrap();
        assert_eq!(
            back,
            Note {
                title: "보증 판정 추가".into(),
                ..note
            }
        );
        assert!(Note::parse("no front matter").is_none());
    }

    #[test]
    fn reversal_arguments_carry_the_note_they_supersede() {
        assert_eq!(
            split_reversed_arg("셋으로 두던 흐름::20261229-000000-0001"),
            (
                "셋으로 두던 흐름".into(),
                Some("20261229-000000-0001".into())
            )
        );
        assert_eq!(
            split_reversed_arg("multiply를 넣으려던 계획"),
            ("multiply를 넣으려던 계획".into(), None)
        );
        assert_eq!(
            split_reversed_arg("uses std::fs directly"),
            ("uses std::fs directly".into(), None),
            "ordinary `::` is not an id"
        );
    }

    #[test]
    fn notes_are_written_privately_and_read_back_as_a_trail() {
        let base = temp("e2e");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        git(&repo, &["config", "user.name", "t"]).unwrap();
        git(&repo, &["config", "user.email", "t@e"]).unwrap();
        std::fs::write(repo.join("a.txt"), "1").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();
        let store = DocsStore::at(base.join("store"));
        let dir = store.project_dir(&repo).join(NOTES_DIR);
        let add = |title: &str, decision: &str, reversed: Vec<String>| NoteCommand::Add {
            title: title.into(),
            intent: vec!["최소판을 만든다".into()],
            decision: vec![decision.into()],
            reversed,
            result: vec![],
            open: vec![],
            agent: "codex".into(),
            mode: "build".into(),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        assert!(
            run_in(
                &add("첫 작업", "상태는 셋", vec![]),
                &repo,
                &store,
                &dir,
                now - 10
            )
            .unwrap()
        );
        let first = load_all(&dir);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].commits.len(),
            1,
            "the commit made before the note is attached"
        );

        // A reversal must point at a real note.
        let bad = add("둘째", "상태는 넷", vec!["상태는 셋::nonexistent".into()]);
        assert!(run_in(&bad, &repo, &store, &dir, now).is_err());
        let good = add(
            "둘째",
            "상태는 넷",
            vec![format!("상태는 셋::{}", first[0].id)],
        );
        assert!(run_in(&good, &repo, &store, &dir, now).unwrap());

        let trail = render(&load_all(&dir), 5);
        assert!(
            trail.find("첫 작업").unwrap() < trail.find("둘째").unwrap(),
            "oldest first"
        );
        assert!(trail.contains("    reversed: 상태는 셋"));
        assert!(trail.contains("    decided: 상태는 넷"));
        // Nothing in the project; everything in the store's history.
        assert_eq!(git(&repo, &["status", "--porcelain"]).unwrap().trim(), "");
        assert!(!dir.starts_with(&repo));
        assert!(
            git(store.root(), &["log", "--format=%s"])
                .unwrap()
                .contains("note: 둘째")
        );

        // "none" in a field is not an item.
        let filler = NoteCommand::Add {
            title: "셋째".into(),
            intent: vec!["곱셈 함수 추가".into()],
            decision: vec![],
            reversed: vec!["없음".into(), "None".into()],
            result: vec![],
            open: vec!["(none)".into(), "N/A".into()],
            agent: "codex".into(),
            mode: String::new(),
        };
        assert!(run_in(&filler, &repo, &store, &dir, now + 5).unwrap());
        let third = load_all(&dir).pop().unwrap();
        assert!(
            third.reversed.is_empty() && third.open.is_empty(),
            "{third:?}"
        );

        // An empty note is refused.
        let empty = NoteCommand::Add {
            title: "x".into(),
            intent: vec![],
            decision: vec![],
            reversed: vec![],
            result: vec![],
            open: vec![],
            agent: "a".into(),
            mode: String::new(),
        };
        assert!(run_in(&empty, &repo, &store, &dir, now).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
