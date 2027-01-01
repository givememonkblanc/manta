//! `pado session` — the one door sessions come through.
//!
//! A session opened anywhere, about anything, with any permission is how a project ends up with
//! twenty-six sessions nobody posted. Here a session cannot be created without saying where it
//! is posted (a project), what it is for (a task with an intent and an end state), which agent
//! it is, and what it may do. Past the person's span of control the door stays shut.
//!
//! Pado holds the session in tmux, so it can be listed, watched and spoken to from anywhere —
//! the agent program does not have to offer any of that.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde::Serialize;

use crate::task::{Home, Task};

#[path = "artifacts.rs"]
mod artifacts;
#[path = "control.rs"]
pub mod control;
#[path = "shared_session.rs"]
mod shared;
#[path = "tool_events.rs"]
mod tool_events;

/// How many live sessions one person directs before another needs a reason.
const SPAN: usize = 7;

#[derive(
    clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Claude,
    Codex,
    #[value(alias = "antigravity")]
    Agy,
    Opencode,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Read and plan only
    Plan,
    /// May edit; asks before anything else
    Build,
    /// No approval prompts at all
    Yolo,
}

/// What the person does: give an order. Sessions are pado's business.
#[derive(Subcommand, Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "One clap value per process, with all order fields kept together"
)]
pub enum OrderCommand {
    /// Give an order; pado assigns a session to it as soon as one is free
    New {
        /// The project (default: this folder)
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        title: String,
        /// Why — what is wanted
        #[arg(long)]
        intent: String,
        /// How anyone can tell it is finished
        #[arg(long)]
        done_when: String,
        /// Something that must not be done or changed (repeatable)
        #[arg(long = "not")]
        limits: Vec<String>,
        /// Files the order may change, as glob patterns (comma separated)
        #[arg(long, value_delimiter = ',')]
        area: Vec<String>,
        #[arg(long, value_enum)]
        engine: Engine,
        #[arg(long, value_enum, default_value = "build")]
        mode: Mode,
        #[arg(long)]
        yes_yolo: bool,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        due: Option<String>,
        /// Only put it in the queue; do not assign a session now
        #[arg(long)]
        hold: bool,
    },
    /// Orders by state: waiting, being carried out, waiting for the person, done
    List {
        #[arg(long)]
        json: bool,
    },
    /// Assign sessions to waiting orders (up to the span of control) and close sessions whose order is done
    Dispatch,
}

#[derive(Subcommand, Debug, Clone)]
pub enum SessionCommand {
    #[command(
        about = "Continue a shared conversation in this Git worktree using Claude, Codex, OpenCode or Antigravity"
    )]
    Turn {
        id: String,
        #[arg(long, value_enum)]
        engine: shared::Participant,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, help = "Allow edits in the working directory for this turn")]
        write: bool,
        #[command(flatten)]
        artifacts: artifacts::Options,
        #[arg(help = "Request text, or - to read the request from standard input")]
        message: String,
    },
    #[command(about = "Check declared artifact dependencies against this worktree")]
    Artifacts,
    #[command(about = "Print shared conversation turns as JSON lines")]
    History {
        id: String,
        #[arg(long, default_value_t = 0)]
        after: usize,
    },
    /// Open a session: a project, a task, an engine and a mode are all required
    Start {
        /// The project the session is posted to (default: this folder)
        #[arg(long)]
        project: Option<PathBuf>,
        /// An existing task to take (its id) — or give `--title`, `--intent` and `--done-when` for a new one
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        intent: Option<String>,
        #[arg(long)]
        done_when: Option<String>,
        /// Files the task may change, as glob patterns (comma separated)
        #[arg(long, value_delimiter = ',')]
        area: Vec<String>,
        #[arg(long, value_enum)]
        engine: Engine,
        #[arg(long, value_enum)]
        mode: Mode,
        /// Needed with `--mode yolo`: the session will act without asking
        #[arg(long)]
        yes_yolo: bool,
        /// Open it even though the span of control is already full, and say why
        #[arg(long)]
        over: Option<String>,
    },
    /// Sessions pado holds on this computer
    List {
        #[arg(long)]
        json: bool,
    },
    /// What a session's screen shows right now
    Show {
        name: String,
        #[arg(long, default_value_t = 40)]
        lines: usize,
    },
    /// Say something to a session
    Send { name: String, message: String },
    /// Close a session (its task and folder stay)
    Stop { name: String },
    /// Sit in a session: its live screen in this terminal (leave with Ctrl+B, D)
    Attach { name: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct Live {
    pub name: String,
    pub engine: String,
    pub mode: String,
    pub task: String,
    pub title: String,
    pub project: String,
    pub cwd: String,
    pub created: u64,
}

fn tmux_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PADO_TMUX") {
        return Some(PathBuf::from(p));
    }
    let local = rustcode_storage::AppPaths::resolve()
        .data_dir
        .parent()
        .map(|d| d.join("pado-tools").join("bin").join("tmux"));
    if Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(PathBuf::from("tmux"));
    }
    local.filter(|p| p.exists())
}

/// Whether this computer can hold sessions at all.
pub fn can_hold() -> bool {
    tmux_bin().is_some()
}

fn tmux(args: &[&str]) -> Result<String> {
    let bin = tmux_bin()
        .context("tmux is not installed: pado holds sessions in tmux (Linux, macOS, WSL)")?;
    let out = Command::new(bin)
        .args(args)
        .output()
        .context("failed to run tmux")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn live() -> Vec<Live> {
    let fmt = "#{session_name}\t#{@pado_engine}\t#{@pado_mode}\t#{@pado_task}\t#{@pado_title}\t#{@pado_project}\t#{pane_current_path}\t#{session_created}";
    tmux(&["list-sessions", "-F", fmt])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 8 && f[0].starts_with("pado-")).then(|| Live {
                name: f[0].to_string(),
                engine: f[1].to_string(),
                mode: f[2].to_string(),
                task: f[3].to_string(),
                title: f[4].to_string(),
                project: f[5].to_string(),
                cwd: f[6].to_string(),
                created: f[7].parse().unwrap_or(0),
            })
        })
        .collect()
}

pub fn stop(name: &str) -> Result<()> {
    tmux(&["kill-session", "-t", name]).map(|_| ())
}

pub fn screen(name: &str, lines: usize) -> Result<String> {
    let text = tmux(&["capture-pane", "-p", "-t", name, "-S", &format!("-{lines}")])?;
    Ok(text.trim_end().to_string())
}

pub fn send(name: &str, message: &str) -> Result<()> {
    if !live().iter().any(|l| l.name == name) {
        bail!("no session `{name}`");
    }
    // One line, typed literally, then Enter: agent programs submit on Enter.
    let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    tmux(&["send-keys", "-t", name, "-l", &line])?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    tmux(&["send-keys", "-t", name, "Enter"])?;
    Ok(())
}

/// Says `message` to the session pado holds in the checkout at `root`, if it holds one.
pub fn tell(root: &str, message: &str) {
    if let Some(l) = live().into_iter().find(|l| l.cwd == root) {
        let _ = send(&l.name, message);
    }
}

/// Presses one key in a session — how a person answers a permission prompt from afar.
pub fn key(name: &str, key: &str) -> Result<()> {
    if !live().iter().any(|l| l.name == name) {
        bail!("no session `{name}`");
    }
    tmux(&["send-keys", "-t", name, key])?;
    Ok(())
}

/// The program and arguments that start `engine` with the permissions of `mode`.
pub fn launch(engine: Engine, mode: Mode) -> Vec<&'static str> {
    match (engine, mode) {
        (Engine::Claude, Mode::Plan) => vec!["claude", "--permission-mode", "plan"],
        (Engine::Claude, Mode::Build) => vec!["claude", "--permission-mode", "acceptEdits"],
        (Engine::Claude, Mode::Yolo) => vec!["claude", "--dangerously-skip-permissions"],
        (Engine::Codex, Mode::Plan) => vec!["codex", "--sandbox", "read-only"],
        (Engine::Codex, Mode::Build) => vec!["codex", "--sandbox", "workspace-write"],
        (Engine::Codex, Mode::Yolo) => vec!["codex", "--dangerously-bypass-approvals-and-sandbox"],
        (Engine::Agy, Mode::Plan) => vec!["agy", "--mode", "plan"],
        (Engine::Agy, Mode::Build) => vec!["agy", "--mode", "accept-edits"],
        (Engine::Agy, Mode::Yolo) => vec!["agy", "--dangerously-skip-permissions"],
        (Engine::Opencode, _) => vec!["opencode"],
    }
}

/// Everything that must be true before a session may exist. Returns what is missing.
#[allow(clippy::too_many_arguments)]
pub fn refusal(
    is_project: bool,
    task: &Option<String>,
    title: &Option<String>,
    intent: &Option<String>,
    done_when: &Option<String>,
    mode: Mode,
    yes_yolo: bool,
    open: usize,
    over: &Option<String>,
) -> Option<String> {
    let blank = |o: &Option<String>| o.as_deref().is_none_or(|s| s.trim().is_empty());
    if !is_project {
        return Some("a session is posted to a project: start it in a Git repository (or give `--project <folder>`), not in a home or workspace folder".into());
    }
    if blank(task) && (blank(title) || blank(intent) || blank(done_when)) {
        return Some("a session needs an order: give `--task <id>` of a planned task, or `--title`, `--intent` (why) and `--done-when` (how anyone can tell it is finished)".into());
    }
    if mode == Mode::Yolo && !yes_yolo {
        return Some("`--mode yolo` lets the session act without asking; add `--yes-yolo` if that is what you mean".into());
    }
    if open >= SPAN && blank(over) {
        return Some(format!(
            "{open} sessions are already open, which is as many as one person directs ({SPAN}). Close one (`pado session list`), or add `--over \"<why one more>\"`"
        ));
    }
    None
}

fn name_for(task: &Task) -> String {
    format!("pado-{}", task.id)
}

#[allow(clippy::too_many_arguments)]
pub fn start(
    cwd: &Path,
    task: &Option<String>,
    title: &Option<String>,
    intent: &Option<String>,
    done_when: &Option<String>,
    area: &[String],
    engine: Engine,
    mode: Mode,
    yes_yolo: bool,
    over: &Option<String>,
) -> Result<Live> {
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    if let Some(why) = refusal(
        root.is_some(),
        task,
        title,
        intent,
        done_when,
        mode,
        yes_yolo,
        live().len(),
        over,
    ) {
        bail!("{why}");
    }
    let root = root.unwrap();
    let home = Home::of(&root);
    let engine_name = format!("{engine:?}").to_lowercase();
    let mut t = match task {
        Some(id) => {
            let t = home.find(id)?;
            match t.state.as_str() {
                "planned" => crate::task::start(&home, &root, "", "", &engine_name, &[], Some(t))?,
                "active" | "submitted" => t,
                s => bail!("task {} is {s}", t.id),
            }
        }
        None => crate::task::start(
            &home,
            &root,
            title.as_deref().unwrap_or(""),
            intent.as_deref().unwrap_or(""),
            &engine_name,
            &[],
            None,
        )?,
    };
    if let Some(d) = done_when.as_deref().filter(|d| !d.trim().is_empty()) {
        t.done_when = d.trim().to_string();
    }
    if !area.is_empty() {
        t.area = area
            .iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
    }
    t.agent = engine_name.clone();
    home.save(&t)?;
    let name = name_for(&t);
    if live().iter().any(|l| l.name == name) {
        bail!(
            "task {} already has a session (`{name}`): one session per task",
            t.id
        );
    }
    let program = launch(engine, mode);
    let mut args = vec![
        "new-session",
        "-d",
        "-s",
        &name,
        "-c",
        &t.workdir,
        "-x",
        "200",
        "-y",
        "50",
    ];
    args.extend(program.iter());
    tmux(&args)?;
    let mode_name = format!("{mode:?}").to_lowercase();
    let project = root.to_string_lossy().to_string();
    for (k, v) in [
        ("@pado_engine", engine_name.as_str()),
        ("@pado_mode", mode_name.as_str()),
        ("@pado_task", t.id.as_str()),
        ("@pado_title", t.title.as_str()),
        ("@pado_project", project.as_str()),
    ] {
        let _ = tmux(&["set-option", "-t", &name, k, v]);
    }
    // The agent program needs a moment to come up; then it is handed its order.
    let order = format!(
        "You are assigned pado task {} — {}. {} Work only in this folder. Follow the pado routine: end with `pado finish`, or `pado handover` if you must stop before it is finished.",
        t.id,
        t.title,
        crate::task::order(&t)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    );
    let target = name.clone();
    // Wait for the agent program to come up. A folder it has not seen makes Claude Code ask
    // whether to trust it, with "no" preselected; the person opened this session in this
    // project through pado, which is that decision, so answer yes.
    let mut answered = false;
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let Ok(view) = screen(&target, 40) else { break };
        if !answered && view.contains("Trust this ") {
            let _ = tmux(&["send-keys", "-t", &target, "Down"]);
            let _ = tmux(&["send-keys", "-t", &target, "Enter"]);
            answered = true;
            continue;
        }
        if !view.trim().is_empty() && !view.contains("Trust this ") {
            std::thread::sleep(std::time::Duration::from_secs(2));
            break;
        }
    }
    if !live().iter().any(|l| l.name == name) {
        bail!(
            "the {engine_name} program closed right after starting; run it once by hand in {} to see why",
            t.workdir
        );
    }
    send(&target, &order)?;
    live()
        .into_iter()
        .find(|l| l.name == name)
        .context("the session did not stay up")
}

fn parse_engine(s: &str) -> Option<Engine> {
    match s {
        "claude" => Some(Engine::Claude),
        "codex" => Some(Engine::Codex),
        "agy" => Some(Engine::Agy),
        "opencode" => Some(Engine::Opencode),
        _ => None,
    }
}

fn parse_mode(s: &str) -> Mode {
    match s {
        "plan" => Mode::Plan,
        "yolo" => Mode::Yolo,
        _ => Mode::Build,
    }
}

/// Whether a session's screen shows it waiting for the person (a permission prompt).
pub fn waiting(view: &str) -> bool {
    [
        "Do you want to proceed?",
        "Do you want to make this edit",
        "Allow this",
        "Approve?",
        "waiting for approval",
    ]
    .iter()
    .any(|m| view.contains(m))
}

/// Registered projects with a folder on this computer.
pub fn projects() -> Vec<PathBuf> {
    let host = crate::res::host();
    let root = crate::docs::DocsStore::open().root().join("projects");
    std::fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path().join("places").join(&host)).ok())
                .map(|p| PathBuf::from(p.trim()))
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Gives waiting orders a session, oldest first, while the span of control has room; closes the
/// sessions of orders that are finished. Returns (started, closed).
pub fn dispatch() -> (Vec<String>, Vec<String>) {
    let (mut started, mut closed) = (Vec::new(), Vec::new());
    let mut waiting_orders: Vec<(PathBuf, Task)> = Vec::new();
    for root in projects() {
        let home = Home::of(&root);
        for t in home.load() {
            let name = name_for(&t);
            let has = live().iter().any(|l| l.name == name);
            match t.state.as_str() {
                "done" | "dropped" if has => {
                    let _ = tmux(&["kill-session", "-t", &name]);
                    closed.push(name);
                }
                "planned" if !t.engine.is_empty() && t.mode != "queued-hold" => {
                    waiting_orders.push((root.clone(), t))
                }
                _ => {}
            }
        }
    }
    waiting_orders.sort_by_key(|(_, t)| t.created);
    for (root, t) in waiting_orders {
        if live().len() >= SPAN {
            break;
        }
        let Some(engine) = parse_engine(&t.engine) else {
            continue;
        };
        let mode = parse_mode(&t.mode);
        if start(
            &root,
            &Some(t.id.clone()),
            &None,
            &None,
            &None,
            &[],
            engine,
            mode,
            true,
            &None,
        )
        .is_ok()
        {
            started.push(name_for(&t));
        }
    }
    (started, closed)
}

/// Records an order. Returns the task.
#[allow(clippy::too_many_arguments)]
pub fn order(
    dir: &Path,
    title: &str,
    intent: &str,
    done_when: &str,
    limits: &[String],
    area: &[String],
    engine: &str,
    mode: &str,
    owner: &str,
    due: &str,
) -> Result<Task> {
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .context("an order belongs to a project: give a folder that is a Git repository")?;
    for (what, v) in [
        ("a title", title),
        ("an intent (why)", intent),
        (
            "an end state (how anyone can tell it is finished)",
            done_when,
        ),
    ] {
        if v.trim().is_empty() {
            bail!("an order needs {what}");
        }
    }
    if parse_engine(engine).is_none() {
        bail!("an order names the agent that carries it out: claude, codex, agy or opencode");
    }
    let home = Home::of(&root);
    let clean = |l: &[String]| {
        l.iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
    };
    let t = crate::task::plan(
        &home,
        title,
        intent,
        "",
        if owner.is_empty() { engine } else { owner },
        due,
        done_when,
        &clean(limits),
        &clean(area),
        engine,
        mode,
    )?;
    Ok(t)
}

pub fn run_order(command: &OrderCommand, cwd: &Path) -> Result<bool> {
    match command {
        OrderCommand::New {
            project,
            title,
            intent,
            done_when,
            limits,
            area,
            engine,
            mode,
            yes_yolo,
            owner,
            due,
            hold,
        } => {
            if *mode == Mode::Yolo && !yes_yolo {
                bail!(
                    "`--mode yolo` lets the session act without asking; add `--yes-yolo` if that is what you mean"
                );
            }
            let dir = project.clone().unwrap_or_else(|| cwd.to_path_buf());
            let t = order(
                &dir,
                title,
                intent,
                done_when,
                limits,
                area,
                &format!("{engine:?}").to_lowercase(),
                &format!("{mode:?}").to_lowercase(),
                owner.as_deref().unwrap_or(""),
                due.as_deref().unwrap_or(""),
            )?;
            println!("Order {} given: {}", t.id, t.title);
            print!("{}", crate::task::order(&t));
            if *hold {
                println!("In the queue. `pado order dispatch` assigns sessions.");
            } else {
                let (started, _) = dispatch();
                if started.iter().any(|n| *n == name_for(&t)) {
                    println!(
                        "A {} session is carrying it out: `pado session show {}`",
                        t.engine,
                        name_for(&t)
                    );
                } else {
                    println!(
                        "Waiting for a free session ({} open, {SPAN} at most).",
                        live().len()
                    );
                }
            }
            Ok(true)
        }
        OrderCommand::List { json } => {
            let sessions = live();
            let mut rows = Vec::new();
            for root in projects() {
                for t in Home::of(&root).load() {
                    if t.engine.is_empty() {
                        continue;
                    }
                    let name = name_for(&t);
                    let held = sessions.iter().any(|l| l.name == name);
                    let stuck = held && screen(&name, 30).map(|v| waiting(&v)).unwrap_or(false);
                    let state = match (t.state.as_str(), held, stuck) {
                        ("planned", _, _) => "waiting",
                        ("active" | "submitted", true, true) => "needs you",
                        ("active" | "submitted", true, false) => "running",
                        ("active" | "submitted", false, _) => "no session",
                        (s, _, _) => s,
                    }
                    .to_string();
                    rows.push((state, root.clone(), t));
                }
            }
            if *json {
                let v: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|(s, r, t)| serde_json::json!({"state": s, "project": r, "task": t}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(true);
            }
            if rows.is_empty() {
                println!("No orders. Give one with `pado order new`.");
            }
            for (state, root, t) in rows {
                println!(
                    "{:<8} {:<11} {:<8} {}  — {}",
                    t.id,
                    state,
                    t.engine,
                    root.display(),
                    t.title
                );
            }
            Ok(true)
        }
        OrderCommand::Dispatch => {
            let (started, closed) = dispatch();
            println!("started {}: {}", started.len(), started.join(", "));
            println!("closed {}: {}", closed.len(), closed.join(", "));
            Ok(true)
        }
    }
}

pub fn run(command: &SessionCommand, cwd: &Path) -> Result<bool> {
    match command {
        SessionCommand::Turn {
            id,
            engine,
            model,
            write,
            artifacts,
            message,
        } => {
            shared::turn(
                cwd,
                id,
                *engine,
                model.as_deref(),
                *write,
                message,
                artifacts,
                control::Intent::Turn,
            )?;
            Ok(true)
        }
        SessionCommand::Artifacts => {
            let (root, path) = shared::location(cwd, "index")?;
            artifacts::list(&root, path.parent().unwrap())?;
            Ok(true)
        }
        SessionCommand::History { id, after } => {
            shared::history(cwd, id, *after)?;
            Ok(true)
        }
        SessionCommand::Start {
            project,
            task,
            title,
            intent,
            done_when,
            area,
            engine,
            mode,
            yes_yolo,
            over,
        } => {
            let dir = project.clone().unwrap_or_else(|| cwd.to_path_buf());
            let s = start(
                &dir, task, title, intent, done_when, area, *engine, *mode, *yes_yolo, over,
            )?;
            println!(
                "Session {} is open: {} ({}, {}) on task {} — {}",
                s.name, s.project, s.engine, s.mode, s.task, s.title
            );
            println!(
                "Watch: `pado session show {}` · speak: `pado session send {} \"...\"` · sit in: `tmux attach -t {}`",
                s.name, s.name, s.name
            );
            Ok(true)
        }
        SessionCommand::List { json } => {
            let all = live();
            if *json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            } else if all.is_empty() {
                println!("No sessions are open through pado.");
            } else {
                for s in &all {
                    println!(
                        "{:<14} {:<9} {:<6} {}  — {}",
                        s.name, s.engine, s.mode, s.project, s.title
                    );
                }
                println!("{} of {} (the span one person directs)", all.len(), SPAN);
            }
            Ok(true)
        }
        SessionCommand::Show { name, lines } => {
            println!("{}", screen(name, *lines)?);
            Ok(true)
        }
        SessionCommand::Send { name, message } => {
            send(name, message)?;
            println!("Sent to {name}.");
            Ok(true)
        }
        SessionCommand::Attach { name } => {
            let bin = tmux_bin().context(
                "tmux is not installed: pado holds sessions in tmux (Linux, macOS, WSL)",
            )?;
            // The screen belongs to the agent: no status line under it.
            let _ = tmux(&["set-option", "-t", &format!("={name}"), "status", "off"]);
            // `=name` is an exact match; without it tmux takes any session the name prefixes.
            let status = Command::new(bin)
                .args(["attach-session", "-t", &format!("={name}")])
                .status()
                .context("failed to run tmux")?;
            Ok(status.success())
        }
        SessionCommand::Stop { name } => {
            stop(name)?;
            println!("Closed {name}. Its task and folder are untouched.");
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Option<String> {
        Some(x.to_string())
    }

    #[test]
    fn a_session_is_refused_until_everything_is_said() {
        let ok = |project,
                  task: &Option<String>,
                  title: &Option<String>,
                  intent: &Option<String>,
                  done: &Option<String>,
                  mode,
                  yolo,
                  open,
                  over: &Option<String>| {
            refusal(project, task, title, intent, done, mode, yolo, open, over)
        };
        let none = None;
        assert!(
            ok(
                false,
                &s("t1"),
                &none,
                &none,
                &none,
                Mode::Build,
                false,
                0,
                &none
            )
            .unwrap()
            .contains("posted to a project")
        );
        assert!(
            ok(
                true,
                &none,
                &s("fix"),
                &none,
                &none,
                Mode::Build,
                false,
                0,
                &none
            )
            .unwrap()
            .contains("needs an order")
        );
        assert!(
            ok(
                true,
                &none,
                &s("fix"),
                &s("why"),
                &s(" "),
                Mode::Build,
                false,
                0,
                &none
            )
            .unwrap()
            .contains("needs an order")
        );
        assert!(
            ok(
                true,
                &s("t1"),
                &none,
                &none,
                &none,
                Mode::Yolo,
                false,
                0,
                &none
            )
            .unwrap()
            .contains("--yes-yolo")
        );
        assert!(
            ok(
                true,
                &s("t1"),
                &none,
                &none,
                &none,
                Mode::Build,
                false,
                SPAN,
                &none
            )
            .unwrap()
            .contains("as many as one person directs")
        );
        assert_eq!(
            ok(
                true,
                &s("t1"),
                &none,
                &none,
                &none,
                Mode::Build,
                false,
                SPAN,
                &s("urgent review")
            ),
            None
        );
        assert_eq!(
            ok(
                true,
                &none,
                &s("fix"),
                &s("why"),
                &s("tests pass"),
                Mode::Yolo,
                true,
                3,
                &none
            ),
            None
        );
    }

    #[test]
    fn each_engine_starts_with_the_permissions_of_the_mode() {
        assert_eq!(
            launch(Engine::Claude, Mode::Plan),
            ["claude", "--permission-mode", "plan"]
        );
        assert!(
            launch(Engine::Codex, Mode::Yolo)
                .contains(&"--dangerously-bypass-approvals-and-sandbox")
        );
        assert!(
            !launch(Engine::Agy, Mode::Build)
                .iter()
                .any(|a| a.contains("dangerously"))
        );
    }
}
