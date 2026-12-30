//! `pado hook` — the rules run by the harness, not by the agent's goodwill.
//!
//! A routine written in a prompt works when the agent follows it. A system must also work when
//! it does not. Claude Code calls commands at fixed points of a session; `pado hook` is what it
//! calls:
//!
//! - `session-start` prints the rules and the routine, so every session has read them whether or
//!   not it was told to;
//! - `stop` runs when the agent is about to end its turn. If the session leaves commits on a side
//!   branch that the main line lacks, or uncommitted changes, the turn is not allowed to end:
//!   the agent is sent back to `pado submit` — or to `pado submit --hold "<reason>"`, which
//!   records why the work must wait. Either way the state is decided and written down, never
//!   just left.
//!
//! `pado hook install` registers both in a Claude Code settings file.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::docs::DocsStore;

/// The agent programs whose sessions Manta can wrap.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    /// Antigravity CLI (`agy`)
    Agy,
    Opencode,
    /// Every one of the above (install only)
    All,
}

#[derive(Subcommand, Debug, Clone)]
pub enum HookCommand {
    /// Print the rules and routine for a starting session
    SessionStart {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        /// Session id, for agents that do not pass one on standard input
        #[arg(long)]
        session: Option<String>,
    },
    /// Keep a turn from ending while finished work is off the main line
    Stop {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        /// Session id, for agents that do not pass one on standard input
        #[arg(long)]
        session: Option<String>,
    },
    /// Before a file is edited: sessions share a folder, but one session per file at a time
    PreEdit {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        #[arg(long)]
        session: Option<String>,
        /// The file about to be edited, for agents that do not pass the tool call on standard input
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// After a file is read: remember it for the read-set check, and pass on news of the main line
    Read {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// The same-file rule: `off`, `warn` (only record what would be refused) or `enforce`; no argument shows the record
    Guard { mode: Option<String> },
    /// Register the hooks with Claude Code, Codex, Antigravity and OpenCode
    Install {
        /// Which agent program (default: all of them)
        #[arg(long, value_enum, default_value = "all")]
        agent: Agent,
        /// Write into this project's folder instead of the user's home configuration
        #[arg(long)]
        project: bool,
        /// Only print what would be written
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
        .context("`pado submit --hold` needs a Git repository")?;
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

/// A session's claim on a folder goes stale when it has not edited there for this long.
const SEAT_SECS: u64 = 30 * 60;

fn guard_file() -> PathBuf {
    DocsStore::open().global_dir().join("guard")
}

/// `off`, `warn` or `enforce`. Unset means `warn`: record, never refuse.
pub fn guard_mode() -> String {
    let m = std::fs::read_to_string(guard_file()).unwrap_or_default();
    match m.trim() {
        "off" | "enforce" => m.trim().to_string(),
        _ => "warn".into(),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether `session` may edit `file`, by the rule "one session per file at a time".
///
/// Sessions share a folder the way people share an office: several at work at once is normal,
/// and what must not happen is two of them writing the same sheet. A file belongs to the session
/// that last edited it; the claim is renewed by every edit and lapses after `SEAT_SECS`. Another
/// session that wants the same file is told who has it. Files outside any repository are never
/// refused. Returns the refusal message when the edit breaks the rule.
pub fn seat(file: &Path, session: &str) -> Option<String> {
    let dir = file.parent().filter(|d| d.is_dir())?;
    let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"])?);
    if session.is_empty() {
        return None;
    }
    let rel = file
        .strip_prefix(&root)
        .unwrap_or(file)
        .to_string_lossy()
        .to_string();
    let seats = DocsStore::open()
        .project_dir(&root)
        .join("seats")
        .join(slug(&root.to_string_lossy()));
    let path = seats.join(format!("{}.txt", crate::rules::fingerprint(&rel)));
    let now = unix_now();
    if let Ok(text) = std::fs::read_to_string(&path) {
        let mut it = text.lines();
        let (holder, at) = (
            it.next().unwrap_or(""),
            it.next().and_then(|t| t.parse::<u64>().ok()).unwrap_or(0),
        );
        if holder != session && now.saturating_sub(at) < SEAT_SECS {
            return Some(format!(
                "pado: another session edited `{rel}` {} minute(s) ago and may still be working on it. Two sessions must not write the same file at the same time. Read the file again now — it has probably changed since you last read it — and then either work on a different file first, or, if your change has to go into this file, take a folder of your own: `pado task start --title \"<what you are doing>\" --agent <your name>`, make the change there and `pado submit`; the two changes are then brought together in order.",
                now.saturating_sub(at) / 60
            ));
        }
    }
    let _ = std::fs::create_dir_all(&seats);
    let _ = std::fs::write(&path, format!("{session}\n{now}\n{rel}\n"));
    None
}

/// Files other sessions edited in this folder within the claim window: who else is at work here.
pub fn neighbours(root: &Path, session: &str) -> Vec<(String, String, u64)> {
    let seats = DocsStore::open()
        .project_dir(root)
        .join("seats")
        .join(slug(&root.to_string_lossy()));
    let now = unix_now();
    let mut out: Vec<(String, String, u64)> = std::fs::read_dir(seats)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| {
                    let l: Vec<&str> = t.lines().collect();
                    let at = l.get(1)?.parse::<u64>().ok()?;
                    (l[0] != session && now.saturating_sub(at) < SEAT_SECS).then(|| {
                        (
                            l[0].to_string(),
                            l.get(2).unwrap_or(&"").to_string(),
                            now.saturating_sub(at) / 60,
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|x| x.2);
    out
}

/// The files a tool call is about to change, whatever the agent calls its tools and arguments.
///
/// Each agent names things differently (`file_path`, `filePath`, `TargetFile`, a patch with
/// `*** Update File:` lines), so this looks at the shape of the call instead of a fixed schema.
/// Calls that only read are ignored.
pub fn edited_files(input: &Value, cwd: &Path) -> Vec<PathBuf> {
    let name = input["tool_name"]
        .as_str()
        .or_else(|| input["toolCall"]["name"].as_str())
        .or_else(|| input["tool"].as_str())
        .unwrap_or("")
        .to_lowercase();
    let reads = [
        "read", "view", "list", "search", "grep", "glob", "find", "fetch", "browser",
    ];
    let writes = [
        "edit",
        "write",
        "replace",
        "patch",
        "create",
        "insert",
        "delete_file",
        "multi",
    ];
    if reads.iter().any(|w| name.contains(w)) || !writes.iter().any(|w| name.contains(w)) {
        return Vec::new();
    }
    let args = if input["tool_input"].is_null() {
        if input["toolCall"]["args"].is_null() {
            &input["args"]
        } else {
            &input["toolCall"]["args"]
        }
    } else {
        &input["tool_input"]
    };
    let mut found: Vec<PathBuf> = Vec::new();
    let mut add = |p: &str| {
        let p = p.trim();
        if p.is_empty() || p.len() > 1024 || p.contains('\n') {
            return;
        }
        let path = if Path::new(p).is_absolute() {
            PathBuf::from(p)
        } else {
            cwd.join(p)
        };
        if path.parent().is_some_and(|d| d.is_dir()) && !found.contains(&path) {
            found.push(path);
        }
    };
    fn walk(v: &Value, key: &str, add: &mut dyn FnMut(&str)) {
        match v {
            Value::String(text) => {
                let k = key.to_lowercase().replace('_', "");
                if [
                    "filepath",
                    "path",
                    "notebookpath",
                    "targetfile",
                    "absolutepath",
                    "file",
                    "filename",
                ]
                .contains(&k.as_str())
                {
                    add(text);
                }
                // a patch names its files in the text
                for line in text.lines() {
                    for marker in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
                        if let Some(p) = line.strip_prefix(marker) {
                            add(p);
                        }
                    }
                }
            }
            Value::Object(map) => map.iter().for_each(|(k, v)| walk(v, k, add)),
            Value::Array(list) => list.iter().for_each(|v| walk(v, key, add)),
            _ => {}
        }
    }
    walk(args, "", &mut add);
    found
}

/// The files a tool call read: the file of a read tool, or files named in a shell command.
/// Shell commands are followed only this far — a program that opens files by itself is not seen.
pub fn read_files(input: &Value, cwd: &Path) -> Vec<PathBuf> {
    let name = input["tool_name"]
        .as_str()
        .or_else(|| input["toolCall"]["name"].as_str())
        .or_else(|| input["tool"].as_str())
        .unwrap_or("")
        .to_lowercase();
    let args = if input["tool_input"].is_null() {
        if input["toolCall"]["args"].is_null() {
            &input["args"]
        } else {
            &input["toolCall"]["args"]
        }
    } else {
        &input["tool_input"]
    };
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: &str| {
        let p = p.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`');
        if p.is_empty() || p.len() > 512 || p.starts_with('-') {
            return;
        }
        let path = if Path::new(p).is_absolute() {
            PathBuf::from(p)
        } else {
            cwd.join(p)
        };
        if path.is_file() && !out.contains(&path) && out.len() < 40 {
            out.push(path);
        }
    };
    if ["read", "view", "open"].iter().any(|w| name.contains(w)) {
        for k in [
            "file_path",
            "filePath",
            "path",
            "AbsolutePath",
            "TargetFile",
            "notebook_path",
        ] {
            if let Some(p) = args[k].as_str() {
                add(p);
            }
        }
    } else if ["bash", "shell", "exec", "command", "powershell"]
        .iter()
        .any(|w| name.contains(w))
    {
        let cmd = args["command"]
            .as_str()
            .map(str::to_string)
            .or_else(|| args["CommandLine"].as_str().map(str::to_string))
            .or_else(|| {
                args["command"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
            })
            .unwrap_or_default();
        for token in cmd.split(|c: char| {
            c.is_whitespace() || [';', '|', '&', '<', '>', '(', ')', '='].contains(&c)
        }) {
            if token.contains('.') || token.contains('/') {
                add(token);
            }
        }
    }
    out
}

fn guard_log() -> PathBuf {
    DocsStore::open().global_dir().join("guard.log")
}

/// What the working folder looked like when a session was first seen: the commit and the files
/// that already had uncommitted changes. A session answers only for what it adds to this — a
/// repository that was already behind or dirty must not make every later session pay for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Baseline {
    pub head: String,
    pub dirty: Vec<String>,
}

fn dirty_files(root: &Path) -> Vec<String> {
    git(root, &["status", "--porcelain=v1", "--untracked-files=no"])
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn current(root: &Path) -> Baseline {
    Baseline {
        head: git(root, &["rev-parse", "HEAD"]).unwrap_or_default(),
        dirty: dirty_files(root),
    }
}

fn baseline_path(root: &Path, session: &str) -> PathBuf {
    DocsStore::open()
        .project_dir(root)
        .join("sessions")
        .join(format!("{}.txt", slug(session)))
}

fn load_baseline(root: &Path, session: &str) -> Option<Baseline> {
    let text = std::fs::read_to_string(baseline_path(root, session)).ok()?;
    let mut lines = text.lines();
    Some(Baseline {
        head: lines.next()?.to_string(),
        dirty: lines.map(str::to_string).collect(),
    })
}

fn save_baseline(root: &Path, session: &str, b: &Baseline) {
    let path = baseline_path(root, session);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format!("{}\n{}\n", b.head, b.dirty.join("\n")));
}

fn home_file(session: &str) -> PathBuf {
    DocsStore::open()
        .global_dir()
        .join("sessions")
        .join(format!("{}.txt", slug(session)))
}

/// Whether `file` belongs to another project than the one `session` was started in.
///
/// A session is posted to one project — the repository of the folder it started in. Reaching
/// into a different repository is another unit's ground: the work goes to a session of that
/// project, or the person approves the crossing. Folders of the session's own tasks and files
/// outside any repository are its own ground. Returns (home, foreign project) on a crossing.
pub fn out_of_post(file: &Path, session: &str) -> Option<(String, String)> {
    if session.is_empty() {
        return None;
    }
    let root = git(file.parent()?, &["rev-parse", "--show-toplevel"])?;
    let home = std::fs::read_to_string(home_file(session)).unwrap_or_default();
    let home = home.trim();
    if home.is_empty() {
        // Started in a folder that is no project (a home or a workspace folder): the first
        // project it changes becomes its post.
        let _ = std::fs::create_dir_all(home_file(session).parent().unwrap_or(Path::new(".")));
        let _ = std::fs::write(home_file(session), &root);
        return None;
    }
    // worktrees of the home repository (task folders) share its Git directory
    let common = |dir: &str| {
        git(
            Path::new(dir),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
    };
    if root == home || common(&root) == common(home) {
        return None;
    }
    Some((home.to_string(), root))
}

/// Remembers the state a session starts from, unless it is already remembered.
pub fn remember(cwd: &Path, session: &str) {
    // The project a session starts in is its post.
    if !session.is_empty()
        && !home_file(session).exists()
        && let Some(root) = git(cwd, &["rev-parse", "--show-toplevel"])
    {
        let _ = std::fs::create_dir_all(home_file(session).parent().unwrap_or(Path::new(".")));
        let _ = std::fs::write(home_file(session), root);
    }
    // Seeing a session in a project is also how the project gets on the map.
    let _ = crate::task::Home::of(cwd);
    if let Some(root) = git(cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
        && !session.is_empty()
        && load_baseline(&root, session).is_none()
    {
        save_baseline(&root, session, &current(&root));
    }
}

/// What this session added and is about to leave behind in `cwd`, as a message for the agent.
/// `None` when it added nothing — or when the session's starting point is unknown, in which case
/// the present state is taken as the starting point from now on.
pub fn leftovers(cwd: &Path, session: &str) -> Option<String> {
    let root = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?);
    let now = current(&root);
    let Some(base_state) = load_baseline(&root, session) else {
        if !session.is_empty() {
            save_baseline(&root, session, &now);
        }
        return None;
    };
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
    let dirty = now
        .dirty
        .iter()
        .filter(|f| !base_state.dirty.contains(f))
        .count();
    let ahead: u64 = if branch.is_empty() || branch == base || now.head == base_state.head {
        0
    } else {
        git(&root, &["rev-list", "--count", &format!("{base}..HEAD")])
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    };
    if ahead == 0 && dirty == 0 {
        // Nothing owed: what is here now is the new starting point.
        if now != base_state {
            save_baseline(&root, session, &now);
        }
        return None;
    }
    let mut msg = String::from(
        "manta: this turn cannot end yet — work from this session is being left where nobody will find it.\n",
    );
    if dirty > 0 {
        msg.push_str(&format!(
            "- {dirty} file(s) you changed are uncommitted. Commit what belongs to the work.\n"
        ));
    }
    // A branch that already had its own commits before this session is someone's standing
    // decision (a release line, a long-running effort): the session must not fold it into the
    // main line on its own.
    let apart_before: u64 = git(
        &root,
        &[
            "rev-list",
            "--count",
            &format!("{base}..{}", base_state.head),
        ],
    )
    .and_then(|s| s.parse().ok())
    .unwrap_or(0);
    if ahead > 0 && apart_before > 0 {
        msg.push_str(&format!(
            "- You committed on `{branch}`, a branch that was already apart from `{base}` before this session ({apart_before} commit(s) of its own). Do NOT merge or rebase it yourself. Record what you added and that the branch stays separate: `pado submit --hold \"<what this branch is for>\"`, and tell the user.\n"
        ));
        return Some(msg);
    }
    if ahead > 0 {
        msg.push_str(&format!(
            "- You committed on `{branch}`, which has {ahead} commit(s) that `{base}` does not have. Run `pado finish -m \"<what was done>\"` now — or `pado handover -m \"...\" --next \"...\"` if it is not finished (add `--check \"<the project's test command>\"` when there is one).\n"
        ));
    }
    msg.push_str(
        "If this work must not reach the main line yet, record why with `pado submit --hold \"<reason>\"` and tell the user. Then finish your reply.",
    );
    Some(msg)
}

/// How the hooks call this program: by its full path, so they work when `manta` is not on the
/// PATH (a ZIP install keeps it under `resources\\bin`).
fn program() -> String {
    // Prefer `pado` when it sits beside the program that is running (the same commands, but a
    // small program that starts faster than the full agent).
    let exe = std::env::current_exe()
        .map(|me| {
            let name = if cfg!(windows) { "pado.exe" } else { "pado" };
            let sibling = me.with_file_name(name);
            if sibling.exists() { sibling } else { me }
        })
        .map(crate::tidy::plain)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "pado".into());
    // Hooks are run through whatever shell the agent uses (cmd, PowerShell or Git Bash on
    // Windows). Forward slashes inside quotes are the one spelling all of them accept.
    if cfg!(windows) {
        format!("\"{}\"", exe.replace('\\', "/"))
    } else if exe.contains(' ') {
        format!("\"{exe}\"")
    } else {
        exe
    }
}

/// Claude Code and Codex share one layout: `hooks` → event → groups → handlers.
fn settings_with_hooks(mut settings: Value, agent: &str, program: &str) -> Value {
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
    let mut events = vec![
        ("SessionStart", "session-start", None),
        ("Stop", "stop", None),
    ];
    match agent {
        "claude" => {
            events.push((
                "PreToolUse",
                "pre-edit",
                Some("Edit|Write|MultiEdit|NotebookEdit"),
            ));
            events.push(("PostToolUse", "read", Some("Read|Bash")));
        }
        "codex" => {
            events.push(("PreToolUse", "pre-edit", Some("apply_patch|Edit|Write")));
            events.push((
                "PostToolUse",
                "read",
                Some("shell|local_shell|exec_command|Bash|Read"),
            ));
        }
        _ => {}
    }
    for (event, sub, matcher) in events {
        let command = format!("{program} hook {sub} --agent {agent}");
        let list = hooks
            .as_object_mut()
            .unwrap()
            .entry(event)
            .or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        // Replace an entry written by an earlier install (the program may have moved).
        let mine = format!(" hook {sub} --agent ");
        let groups = list.as_array_mut().unwrap();
        groups.retain(|g| !g.to_string().contains(&mine));
        let mut group = json!({ "hooks": [{ "type": "command", "command": command }] });
        if let Some(m) = matcher {
            group["matcher"] = json!(m);
        }
        groups.push(group);
    }
    settings
}

/// Antigravity: named hooks at the top level, flat handler lists for these two events.
fn agy_hooks(mut file: Value, program: &str) -> Value {
    if !file.is_object() {
        file = json!({});
    }
    file.as_object_mut().unwrap().insert(
        "manta".into(),
        json!({
            "SessionStart": [{ "type": "command", "command": format!("{program} hook session-start --agent agy") }],
            "Stop": [{ "type": "command", "command": format!("{program} hook stop --agent agy") }],
            "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": format!("{program} hook pre-edit --agent agy") }] }],
            "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": format!("{program} hook read --agent agy") }] }],
        }),
    );
    file
}

/// OpenCode has no command hooks; a small plugin calls the same two commands.
const OPENCODE_PLUGIN: &str = r#"// Installed by `pado hook install`. Puts the Manta rules into every session and keeps a turn
// from ending while finished work is off the main line. Remove this file to turn it off.
const PADO = __PADO__
const nudged = new Set()
const rulesBySession = new Map()

async function pado($, cwd, args) {
  try {
    return (await $`${PADO} ${args}`.cwd(cwd).quiet().nothrow().text()).trim()
  } catch {
    return ""
  }
}

export const Manta = async ({ client, $, directory }) => ({
  "experimental.chat.system.transform": async (_input, output) => {
    const id = (_input && _input.sessionID) || "opencode"
    // The system prompt is rebuilt for every model call; ask Manta once per session.
    if (!rulesBySession.has(id)) {
      rulesBySession.set(id, await pado($, directory, ["hook", "session-start", "--agent", "opencode", "--session", id]))
    }
    const rules = rulesBySession.get(id)
    if (rules) output.system.push(rules)
  },
  "tool.execute.before": async (input, output) => {
    const file = output && output.args && (output.args.filePath || output.args.file_path || output.args.path)
    if (!file || !/edit|write|patch/i.test(input.tool || "")) return
    const refusal = await pado($, directory, ["hook", "pre-edit", "--agent", "opencode", "--session", input.sessionID, "--file", String(file)])
    if (refusal) throw new Error(refusal)
  },
  "tool.execute.after": async (input, output) => {
    const a = (output && output.args) || {}
    const file = a.filePath || a.file_path || a.path
    if (!file || !/read/i.test(input.tool || "")) return
    await pado($, directory, ["hook", "read", "--agent", "opencode", "--session", input.sessionID, "--file", String(file)])
  },
  "chat.message": async (input) => {
    if (input && input.sessionID) nudged.delete(input.sessionID)
  },
  event: async ({ event }) => {
    if (event.type !== "session.idle") return
    const id = event.properties.sessionID
    if (nudged.has(id)) return
    const reason = await pado($, directory, ["hook", "stop", "--agent", "opencode", "--session", id])
    if (!reason) return
    nudged.add(id)
    await client.session.prompt({ path: { id }, body: { parts: [{ type: "text", text: reason }] } })
  },
})
"#;

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .context("cannot find the home folder")
}

/// Where each agent reads its hooks, at user level or inside the project.
fn target(agent: Agent, cwd: &Path, project: bool) -> Result<PathBuf> {
    let h = home()?;
    let at = |base: &Path, parts: &[&str]| parts.iter().fold(base.to_path_buf(), |p, x| p.join(x));
    Ok(match (agent, project) {
        (Agent::Claude, false) => at(&h, &[".claude", "settings.json"]),
        (Agent::Claude, true) => at(cwd, &[".claude", "settings.json"]),
        (Agent::Codex, false) => std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| h.join(".codex"))
            .join("hooks.json"),
        (Agent::Codex, true) => at(cwd, &[".codex", "hooks.json"]),
        (Agent::Agy, false) => at(&h, &[".gemini", "config", "hooks.json"]),
        (Agent::Agy, true) => at(cwd, &[".agents", "hooks.json"]),
        (Agent::Opencode, false) => at(&h, &[".config", "opencode", "plugins", "manta.js"]),
        (Agent::Opencode, true) => at(cwd, &[".opencode", "plugins", "manta.js"]),
        (Agent::All, _) => unreachable!("expanded by the caller"),
    })
}

fn install_one(agent: Agent, cwd: &Path, project: bool, dry_run: bool) -> Result<()> {
    let path = target(agent, cwd, project)?;
    let existing = || -> Value {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| json!({}))
    };
    let program = program();
    let text = match agent {
        Agent::Claude => {
            serde_json::to_string_pretty(&settings_with_hooks(existing(), "claude", &program))?
                + "\n"
        }
        Agent::Codex => {
            serde_json::to_string_pretty(&settings_with_hooks(existing(), "codex", &program))?
                + "\n"
        }
        Agent::Agy => serde_json::to_string_pretty(&agy_hooks(existing(), &program))? + "\n",
        // The plugin runs the program without a shell, so it takes the bare path.
        Agent::Opencode => OPENCODE_PLUGIN.replace(
            "__PADO__",
            &serde_json::to_string(program.trim_matches('"'))?,
        ),
        Agent::All => unreachable!(),
    };
    if dry_run {
        println!("--- {}\n{text}", path.display());
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, text)?;
    println!("{agent:?}: {}", path.display());
    Ok(())
}

/// What the agent told the hook: its JSON input, the folder it works in, and the session id.
fn context(agent: Agent, cwd: &Path, session: &Option<String>) -> (Value, PathBuf, String) {
    let mut raw = String::new();
    if agent != Agent::Opencode {
        let _ = std::io::stdin().read_to_string(&mut raw);
    }
    let input: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    // Antigravity runs hooks in the folder of `hooks.json`, so the folder must come from the input.
    let dir = input["cwd"]
        .as_str()
        .or_else(|| input["workspacePaths"][0].as_str())
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.to_path_buf());
    let id = session
        .clone()
        .or_else(|| input["session_id"].as_str().map(str::to_string))
        .or_else(|| input["conversationId"].as_str().map(str::to_string))
        .unwrap_or_default();
    (input, dir, id)
}

pub fn run(command: &HookCommand, cwd: &Path) -> Result<bool> {
    match command {
        HookCommand::SessionStart { agent, session } => {
            let (input, dir, id) = context(*agent, cwd, session);
            let _ = input;
            remember(&dir, &id);
            let here = git(&dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
            let others = here
                .as_deref()
                .map(|r| neighbours(r, &id))
                .unwrap_or_default();
            let mut around = String::new();
            if !others.is_empty() {
                let who: std::collections::BTreeSet<&str> =
                    others.iter().map(|o| o.0.as_str()).collect();
                around = format!(
                    "Other sessions are at work in this folder right now ({}). That is normal — share the folder. Files they are editing: {}. If your work needs one of those files, do not wait and do not ask: run `pado task start --title \"<what you are doing>\"`, do the work in the folder it prints and finish with `pado submit --done`; the changes are brought together in order. For any other file, work here. Commit only the files you changed yourself (name them in `git add`), never `git add -A`.\n",
                    who.len(),
                    others
                        .iter()
                        .take(12)
                        .map(|o| format!("{} ({}m ago)", o.1, o.2))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            // How this project is run comes first: it frames everything below.
            let method = crate::res::method(&dir);
            if *agent != Agent::Agy {
                println!("{}\n{around}", method.2);
                // Plain output is added to the session's context (Claude Code, Codex), or
                // collected by the OpenCode plugin.
                return crate::rules::run(&crate::rules::RulesCommand::Show, &dir);
            }
            // Antigravity wants a JSON step; get the same text from ourselves.
            let text = std::env::current_exe()
                .ok()
                .and_then(|exe| {
                    Command::new(exe)
                        .args(["rules", "show"])
                        .current_dir(&dir)
                        .output()
                        .ok()
                })
                .map(|o| {
                    format!(
                        "{}\n{around}\n{}",
                        method.2,
                        String::from_utf8_lossy(&o.stdout)
                    )
                })
                .unwrap_or_default();
            println!(
                "{}",
                json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
            );
            Ok(true)
        }
        HookCommand::Stop { agent, session } => {
            let (input, dir, id) = context(*agent, cwd, session);
            // One reminder per turn: if the agent was already sent back and still leaves work
            // behind, do not hold the turn forever.
            let again = input["stop_hook_active"].as_bool() == Some(true)
                || input["continuationActive"].as_bool() == Some(true);
            let news = git(&dir, &["rev-parse", "--show-toplevel"])
                .and_then(|r| crate::reads::take_notices(Path::new(&r), &id));
            let reason = if again { None } else { leftovers(&dir, &id) };
            // A conversation that has grown long is read again in full on every turn: say so once.
            let long = if again {
                None
            } else {
                input["transcript_path"]
                    .as_str()
                    .and_then(|t| crate::handover::too_long(Path::new(t), &id))
            };
            let reason = match (reason, long) {
                (Some(r), Some(l)) => Some(format!("{r}\n{l}")),
                (None, l) => l,
                (r, None) => r,
            };
            let reason = match (reason, news) {
                (Some(r), Some(n)) => Some(format!("{n}\n{r}")),
                (None, Some(n)) if !again => Some(n),
                (r, _) => r,
            };
            match (agent, reason) {
                (Agent::Opencode, Some(r)) => println!("{r}"),
                (Agent::Agy, Some(r)) => {
                    println!("{}", json!({ "decision": "continue", "reason": r }))
                }
                (Agent::Agy, None) => println!("{{}}"),
                (_, Some(r)) => println!("{}", json!({ "decision": "block", "reason": r })),
                (_, None) => {}
            }
            Ok(true)
        }
        HookCommand::PreEdit {
            agent,
            session,
            file,
        } => {
            let (input, dir, id) = context(*agent, cwd, session);
            let mode = guard_mode();
            let files: Vec<PathBuf> = match file {
                Some(f) => vec![if f.is_absolute() {
                    f.clone()
                } else {
                    dir.join(f)
                }],
                None => edited_files(&input, &dir),
            };
            let reason = if mode == "off" {
                None
            } else {
                files.iter().find_map(|f| {
                    seat(f, &id).inspect(|_| {
                        use std::io::Write;
                        if let Ok(mut log) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(guard_log())
                        {
                            let _ = writeln!(log, "{}\t{mode}\t{id}\t{}", unix_now(), f.display());
                        }
                    })
                })
            };
            // A session posted to one project may not change another project on its own.
            let reason = reason.or_else(|| {
                if mode == "off" {
                    return None;
                }
                files.iter().find_map(|f| {
                    let (home, other) = out_of_post(f, &id)?;
                    use std::io::Write;
                    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(guard_log()) {
                        let _ = writeln!(log, "{}\t{mode}\t{id}\t{}", unix_now(), f.display());
                    }
                    Some(format!(
                        "pado: this session is posted to {home}; `{}` belongs to another project ({other}). Do not change another project's files from here. Hand it over: tell the user which session or project should make this change and what exactly, or ask for the crossing with `pado approval request`.",
                        f.display()
                    ))
                })
            });
            // A task with an area may not reach outside it without the person's approval.
            let reason = reason.or_else(|| {
                if mode == "off" {
                    return None;
                }
                files.iter().find_map(|f| {
                    let (task, rel) = crate::task::outside_area(f)?;
                    use std::io::Write;
                    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(guard_log()) {
                        let _ = writeln!(log, "{}\t{mode}\t{id}\t{}", unix_now(), f.display());
                    }
                    Some(format!(
                        "pado: `{rel}` is outside the area of task {} ({}): {}. Crossing the boundary needs the person's approval: `pado approval request --title \"...\" --detail \"why this file must change\"`, then wait for `pado approval show <id>` to say approved.",
                        task.id,
                        task.title,
                        task.area.join(", ")
                    ))
                })
            });
            let refuse = reason.filter(|_| mode == "enforce");
            match (agent, refuse) {
                (Agent::Opencode, Some(r)) => println!("{r}"),
                (Agent::Agy, Some(r)) => println!("{}", json!({ "decision": "deny", "reason": r })),
                (Agent::Agy, None) => println!("{{}}"),
                (_, Some(r)) => println!(
                    "{}",
                    json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": r } })
                ),
                (_, None) => {}
            }
            Ok(true)
        }
        HookCommand::Read {
            agent,
            session,
            file,
        } => {
            let (input, dir, id) = context(*agent, cwd, session);
            let files: Vec<PathBuf> = match file {
                Some(f) => vec![if f.is_absolute() {
                    f.clone()
                } else {
                    dir.join(f)
                }],
                None => read_files(&input, &dir),
            };
            let root = files
                .first()
                .and_then(|f| f.parent())
                .and_then(|d| git(d, &["rev-parse", "--show-toplevel"]))
                .or_else(|| git(&dir, &["rev-parse", "--show-toplevel"]))
                .map(PathBuf::from);
            let mut news = None;
            if let Some(root) = &root {
                crate::reads::record(root, &id, &files);
                news = crate::reads::take_notices(root, &id);
            }
            match (agent, news) {
                (Agent::Agy, _) => println!("{{}}"),
                (Agent::Opencode, Some(n)) => println!("{n}"),
                (Agent::Claude | Agent::Codex, Some(n)) => println!(
                    "{}",
                    json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": n } })
                ),
                _ => {}
            }
            Ok(true)
        }
        HookCommand::Guard { mode } => {
            if let Some(m) = mode {
                if !["off", "warn", "enforce"].contains(&m.as_str()) {
                    anyhow::bail!("use off, warn or enforce");
                }
                if let Some(dir) = guard_file().parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(guard_file(), m)?;
            }
            let log = std::fs::read_to_string(guard_log()).unwrap_or_default();
            let week = unix_now().saturating_sub(7 * 86_400);
            let mut by_folder: std::collections::BTreeMap<
                String,
                (u64, std::collections::BTreeSet<String>),
            > = Default::default();
            for line in log.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() < 4 || f[0].parse::<u64>().unwrap_or(0) < week {
                    continue;
                }
                let folder = Path::new(f[3])
                    .parent()
                    .and_then(|d| git(d, &["rev-parse", "--show-toplevel"]))
                    .unwrap_or_else(|| f[3].to_string());
                let e = by_folder.entry(folder).or_default();
                e.0 += 1;
                e.1.insert(f[2].to_string());
            }
            println!(
                "Same-file rule: {} (sessions share a folder; one session per file at a time)",
                guard_mode()
            );
            if by_folder.is_empty() {
                println!("Nothing would have been refused in the last 7 days.");
            }
            for (folder, (n, who)) in by_folder {
                println!(
                    "  {n:>5} edit(s) by {} session(s) of a file another session was working on, in {folder}",
                    who.len()
                );
            }
            Ok(true)
        }
        HookCommand::Install {
            agent,
            project,
            dry_run,
        } => {
            let agents: &[Agent] = match agent {
                Agent::All => &[Agent::Claude, Agent::Codex, Agent::Agy, Agent::Opencode],
                one => std::slice::from_ref(one),
            };
            for a in agents {
                install_one(*a, cwd, *project, *dry_run)?;
            }
            if !dry_run {
                println!(
                    "Sessions of these agents now get the rules at start and are checked for leftover work before a turn ends.\nCodex asks you to trust new hooks once: open Codex and run `/hooks`."
                );
            }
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

    /// Points the private store at the test folder, so baselines are written there.
    fn store(t: &Temp) -> DocsStore {
        DocsStore::at(t.0.join(".store"))
    }

    #[test]
    fn a_session_answers_only_for_what_it_added() {
        let t = repo("mine");
        let root = &t.0;
        // The repository was already dirty and already on a side branch that is ahead.
        sh(root, &["checkout", "-q", "-b", "old-feature"]);
        std::fs::write(root.join("b.txt"), "old\n").unwrap();
        sh(root, &["add", "."]);
        sh(root, &["commit", "-q", "-m", "old work"]);
        std::fs::write(root.join("a.txt"), "dirty before the session\n").unwrap();
        let start = current(root);
        let owed = |now: &Baseline| {
            let dirty = now
                .dirty
                .iter()
                .filter(|f| !start.dirty.contains(f))
                .count();
            (dirty, now.head != start.head)
        };
        assert_eq!(
            owed(&current(root)),
            (0, false),
            "inherited state is not this session's debt"
        );
        std::fs::write(root.join("b.txt"), "changed in the session\n").unwrap();
        assert_eq!(owed(&current(root)), (1, false));
        sh(root, &["commit", "-q", "-m", "session work", "b.txt"]);
        assert_eq!(
            owed(&current(root)),
            (0, true),
            "a commit made in the session is owed to the main line"
        );
        let _ = store(&t);
    }

    #[test]
    fn every_engine_gets_the_edit_guard_in_its_own_form() {
        let c = settings_with_hooks(json!({}), "claude", "pado");
        assert_eq!(
            c["hooks"]["PreToolUse"][0]["matcher"],
            "Edit|Write|MultiEdit|NotebookEdit"
        );
        assert_eq!(
            c["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "pado hook pre-edit --agent claude"
        );
        let x = settings_with_hooks(json!({}), "codex", "pado");
        assert_eq!(
            x["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "pado hook pre-edit --agent codex"
        );
        assert_eq!(
            agy_hooks(json!({}), "pado")["manta"]["PreToolUse"][0]["matcher"],
            "*"
        );
        assert!(OPENCODE_PLUGIN.contains("tool.execute.before"));
        // the files of a call are found whatever the agent calls them
        let dir = std::env::temp_dir();
        let f = |v: Value| {
            edited_files(&v, &dir)
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            f(json!({"tool_name": "Edit", "tool_input": {"file_path": "a.rs"}})),
            ["a.rs"]
        );
        assert_eq!(
            f(
                json!({"toolCall": {"name": "replace_file_content", "args": {"TargetFile": "b.py"}}})
            ),
            ["b.py"]
        );
        assert_eq!(
            f(
                json!({"tool_name": "apply_patch", "tool_input": {"input": "*** Begin Patch
*** Update File: c.ts
@@
*** Add File: d.ts
"}})
            ),
            ["c.ts", "d.ts"]
        );
        assert!(f(json!({"tool_name": "Read", "tool_input": {"file_path": "a.rs"}})).is_empty());
        assert!(
            f(json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "ls"}}}))
                .is_empty()
        );
    }

    #[test]
    fn hooks_are_added_once_and_other_settings_kept() {
        let s = settings_with_hooks(
            json!({"model": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "other"}]}]}}),
            "claude",
            "/old/manta",
        );
        assert_eq!(s["model"], "x");
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 2);
        // installing again from another place replaces our entry and keeps the foreign one
        let again = settings_with_hooks(s, "claude", "\"C:\\Program Files\\manta.exe\"");
        let stop = again["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "other");
        assert_eq!(
            stop[1]["hooks"][0]["command"],
            "\"C:\\Program Files\\manta.exe\" hook stop --agent claude"
        );
        let agy = agy_hooks(json!({"lint": {"Stop": []}}), "pado");
        assert!(agy["lint"].is_object(), "other named hooks are kept");
        assert_eq!(
            agy["manta"]["Stop"][0]["command"],
            "pado hook stop --agent agy"
        );
    }
}
