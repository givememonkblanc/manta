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

/// Remembers the state a session starts from, unless it is already remembered.
pub fn remember(cwd: &Path, session: &str) {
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
            "- You committed on `{branch}`, which has {ahead} commit(s) that `{base}` does not have. Run `pado submit` now (add `--check \"<the project's test command>\"` when there is one; on `stale base` use `--rebase`).\n"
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
    if agent == "claude" {
        events.push((
            "PreToolUse",
            "pre-edit",
            Some("Edit|Write|MultiEdit|NotebookEdit"),
        ));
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
                    "Other sessions are at work in this folder right now ({}). That is fine — share the folder, but do not edit a file one of them is editing: {}. Commit only the files you changed yourself (name them in `git add`), never `git add -A`.\n",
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
            let reason = if again { None } else { leftovers(&dir, &id) };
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
        HookCommand::PreEdit { agent, session } => {
            let (input, _dir, id) = context(*agent, cwd, session);
            let mode = guard_mode();
            let file = input["tool_input"]["file_path"]
                .as_str()
                .or_else(|| input["tool_input"]["notebook_path"].as_str())
                .map(PathBuf::from);
            let (Some(file), false) = (file, mode == "off") else {
                return Ok(true);
            };
            if let Some(reason) = seat(&file, &id) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(guard_log())
                {
                    let _ = writeln!(f, "{}\t{mode}\t{id}\t{}", unix_now(), file.display());
                }
                if mode == "enforce" {
                    println!(
                        "{}",
                        json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } })
                    );
                }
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
    fn claude_gets_the_edit_guard_and_codex_does_not() {
        let c = settings_with_hooks(json!({}), "claude", "pado");
        assert_eq!(
            c["hooks"]["PreToolUse"][0]["matcher"],
            "Edit|Write|MultiEdit|NotebookEdit"
        );
        assert_eq!(
            c["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "pado hook pre-edit --agent claude"
        );
        assert!(settings_with_hooks(json!({}), "codex", "pado")["hooks"]["PreToolUse"].is_null());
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
