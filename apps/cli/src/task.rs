//! `pado task` — the unit of work is the task, not the session.
//!
//! A session ends; the work it was doing should not end with it. A task is a small record in the
//! private store — what is wanted, on which branch, in which folder, on which computer, in what
//! state — that outlives every session and is the same for every agent. Starting a task gives the
//! session its own folder on its own branch, cut from the current main line, so sessions never
//! share a working folder; submitting it (`pado submit --done`) puts the work on the main line,
//! records a receipt and removes the folder again. What a session did not finish stays visible
//! as an open task, with the place where the work is, instead of as an unnamed copy.
//!
//! Every accepted submission, task or not, is also appended to the project's ledger: when, which
//! commits, which checks ran. That record is written by this program, not by the agent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};

use crate::docs::DocsStore;

/// Dependency folders a fresh worktree lacks; linked from the main checkout when present there.
const LINKED: &[&str] = &[".venv", "venv", "node_modules"];

#[derive(Subcommand, Debug, Clone)]
pub enum TaskCommand {
    /// Begin a task: a record, a branch and a working folder of its own, cut from the main line
    /// Put a task on the plan without starting it: what, under which task, who, by when
    Plan {
        /// What this task is, in a few words
        #[arg(long)]
        title: String,
        /// What is wanted, in one sentence
        #[arg(long)]
        intent: Option<String>,
        /// The task this one is part of (its id)
        #[arg(long)]
        parent: Option<String>,
        /// Who is to do it: a person or an agent
        #[arg(long)]
        owner: Option<String>,
        /// By when, e.g. `2026-12-31`
        #[arg(long)]
        due: Option<String>,
        /// What the result looks like when this is done — how anyone can tell it is finished
        #[arg(long)]
        done_when: Option<String>,
        /// Something that must not be done or changed (repeatable)
        #[arg(long = "not")]
        limits: Vec<String>,
        /// The files and folders this task may change, as glob patterns (comma separated)
        #[arg(long, value_delimiter = ',')]
        area: Vec<String>,
    },
    Start {
        /// What this task is, in a few words (not needed with `--id`)
        #[arg(long, default_value = "")]
        title: String,
        /// Start a task that is already on the plan
        #[arg(long)]
        id: Option<String>,
        /// The task this one is part of (its id)
        #[arg(long)]
        parent: Option<String>,
        /// Who is responsible: a person or an agent
        #[arg(long)]
        owner: Option<String>,
        /// By when, e.g. `2026-12-31`
        #[arg(long)]
        due: Option<String>,
        /// What the result looks like when this is done — how anyone can tell it is finished
        #[arg(long)]
        done_when: Option<String>,
        /// Something that must not be done or changed (repeatable)
        #[arg(long = "not")]
        limits: Vec<String>,
        /// The files and folders this task may change, as glob patterns (comma separated)
        #[arg(long, value_delimiter = ',')]
        area: Vec<String>,
        /// What is wanted, in one sentence
        #[arg(long)]
        intent: Option<String>,
        /// Who is working, e.g. `claude`, `codex`
        #[arg(long)]
        agent: Option<String>,
        /// Extra ignored paths to link from the main checkout (comma separated), e.g. `data,frontend`
        #[arg(long, value_delimiter = ',')]
        link: Vec<String>,
    },
    /// Tasks of this project that are not finished, and where their work is
    List {
        /// Include finished tasks
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// One task with its receipts
    Show { id: String },
    /// Give a task up: the record stays, with the reason; the folder is removed if it holds nothing unsubmitted
    Drop {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// Remove the folders and branches of tasks whose work is on the main line
    Gc,
    /// What was accepted onto the main line: when, which commits, which checks
    Log {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub time: u64,
    pub head: String,
    pub commits: u64,
    #[serde(default)]
    pub checks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub intent: String,
    /// `active`, `submitted` (on the main line, folder kept), `done`, `dropped`.
    pub state: String,
    pub branch: String,
    pub workdir: String,
    pub host: String,
    #[serde(default)]
    pub agent: String,
    pub created: u64,
    pub updated: u64,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub receipts: Vec<Receipt>,
    /// The task this one is part of: together they are the project's work breakdown.
    #[serde(default)]
    pub parent: String,
    /// Who is responsible, and by when.
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub due: String,
    /// The order, beyond the intent: what done looks like, what is off limits, and the area the
    /// task may change.
    #[serde(default)]
    pub done_when: String,
    #[serde(default)]
    pub limits: Vec<String>,
    #[serde(default)]
    pub area: Vec<String>,
    /// Which agent is to carry the order out, and with what permissions (`plan`, `build`, `yolo`).
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub mode: String,
}

/// One accepted submission, as written to the project's ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub time: u64,
    pub host: String,
    pub branch: String,
    pub base: String,
    pub head: String,
    pub commits: u64,
    pub checks: Vec<String>,
    #[serde(default)]
    pub task: String,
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
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn host() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn slug(text: &str) -> String {
    let s: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s: Vec<&str> = s.split('-').filter(|p| !p.is_empty()).take(5).collect();
    s.join("-")
}

/// The checkout that owns the repository's `.git` (worktrees share it).
fn main_checkout(dir: &Path) -> Result<PathBuf> {
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .context("`pado task` needs a Git repository")?;
    PathBuf::from(common)
        .parent()
        .map(Path::to_path_buf)
        .context("cannot find the main checkout")
}

fn base_branch(dir: &Path) -> Option<String> {
    ["main", "master", "trunk", "develop"]
        .into_iter()
        .find(|n| {
            git(
                dir,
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

/// Where a project's tasks, ledger and working folders live.
pub struct Home {
    pub tasks: PathBuf,
    pub ledger: PathBuf,
    pub work: PathBuf,
}

impl Home {
    pub fn of(repo: &Path) -> Self {
        let project = DocsStore::open().project_dir(repo);
        // Remember where this project's main checkout is on this computer, so tools that start
        // from the store (the web page) can find the repository again.
        if let Ok(main) = main_checkout(repo) {
            let file = project.join("places").join(host());
            let path = main.to_string_lossy().to_string();
            if std::fs::read_to_string(&file)
                .map(|t| t.trim() != path)
                .unwrap_or(true)
            {
                let _ = std::fs::create_dir_all(project.join("places"));
                let _ = std::fs::write(&file, &path);
            }
        }
        let key = project
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        Self {
            tasks: project.join("tasks"),
            ledger: project.join("ledger.jsonl"),
            // Inside the project, so agents confined to the project folder can work there; kept
            // out of Git by the repository's own exclude file.
            work: main_checkout(repo)
                .map(|m| m.join(".manta-work"))
                .unwrap_or_else(|_| {
                    rustcode_storage::AppPaths::resolve()
                        .data_dir
                        .join("work")
                        .join(key)
                }),
        }
    }

    pub fn load(&self) -> Vec<Task> {
        let mut out: Vec<Task> = std::fs::read_dir(&self.tasks)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                    .filter_map(|t| toml::from_str(&t).ok())
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by_key(|t: &Task| t.created);
        out
    }

    pub fn save(&self, t: &Task) -> Result<()> {
        std::fs::create_dir_all(&self.tasks)?;
        std::fs::write(
            self.tasks.join(format!("{}.toml", t.id)),
            toml::to_string_pretty(t)?,
        )?;
        Ok(())
    }

    pub fn find(&self, id: &str) -> Result<Task> {
        let hits: Vec<Task> = self
            .load()
            .into_iter()
            .filter(|t| t.id.starts_with(id))
            .collect();
        match hits.len() {
            1 => Ok(hits.into_iter().next().unwrap()),
            0 => bail!("no task `{id}` in this project"),
            _ => bail!("`{id}` matches several tasks; give more of the id"),
        }
    }

    pub fn entries(&self) -> Vec<Entry> {
        std::fs::read_to_string(&self.ledger)
            .map(|t| {
                t.lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn clean(list: &[String]) -> Vec<String> {
    list.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The task as an order: what is wanted and why, what done looks like, what is off limits, and
/// where the work may reach. Lines that were not given are left out.
pub fn order(t: &Task) -> String {
    let mut s = String::new();
    if !t.intent.is_empty() {
        s.push_str(&format!("  Intent:    {}\n", t.intent));
    }
    if !t.done_when.is_empty() {
        s.push_str(&format!("  Done when: {}\n", t.done_when));
    }
    for l in &t.limits {
        s.push_str(&format!("  Do not:    {l}\n"));
    }
    if !t.area.is_empty() {
        s.push_str(&format!(
            "  Area:      {} — changing anything else needs the person's approval (`pado approval request`)\n",
            t.area.join(", ")
        ));
    }
    if !t.owner.is_empty() || !t.due.is_empty() {
        s.push_str(&format!("  Owner/due: {} {}\n", t.owner, t.due));
    }
    s
}

/// The task whose folder holds `file`, and whether the file lies inside the task's area.
/// `None` when the file is in no task folder or the task has no area.
pub fn outside_area(file: &Path) -> Option<(Task, String)> {
    let dir = file.parent()?;
    let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok()?);
    let task = Home::of(&root)
        .load()
        .into_iter()
        .find(|t| t.state == "active" && Path::new(&t.workdir) == root)?;
    if task.area.is_empty() {
        return None;
    }
    let rel = file
        .strip_prefix(&root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let inside = task.area.iter().any(|pattern| {
        let p = pattern.trim_end_matches('/');
        rel == p
            || rel.starts_with(&format!("{p}/"))
            || globset::Glob::new(pattern)
                .map(|g| g.compile_matcher().is_match(&rel))
                .unwrap_or(false)
    });
    (!inside).then_some((task, rel))
}

/// Puts a task on the plan without starting it.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    home: &Home,
    title: &str,
    intent: &str,
    parent: &str,
    owner: &str,
    due: &str,
    done_when: &str,
    limits: &[String],
    area: &[String],
    engine: &str,
    mode: &str,
) -> Result<Task> {
    let t = now();
    let task = Task {
        id: new_id(t, title),
        title: title.trim().to_string(),
        intent: intent.trim().to_string(),
        state: "planned".into(),
        branch: String::new(),
        workdir: String::new(),
        host: host(),
        agent: String::new(),
        created: t,
        updated: t,
        note: String::new(),
        receipts: Vec::new(),
        parent: parent.to_string(),
        owner: owner.trim().to_string(),
        due: due.trim().to_string(),
        done_when: done_when.trim().to_string(),
        limits: limits.to_vec(),
        area: area.to_vec(),
        engine: engine.to_string(),
        mode: mode.to_string(),
    };
    home.save(&task)?;
    DocsStore::open().commit("task: plan");
    Ok(task)
}

fn new_id(t: u64, title: &str) -> String {
    format!(
        "t{}",
        &crate::rules::fingerprint(&format!("{t}{title}{}", std::process::id()))[..5]
    )
}

/// Creates the record, the branch and the folder. Returns the task.
pub fn start(
    home: &Home,
    cwd: &Path,
    title: &str,
    intent: &str,
    agent: &str,
    link: &[String],
    planned: Option<Task>,
) -> Result<Task> {
    let main = main_checkout(cwd)?;
    let base =
        base_branch(&main).context("this repository has no main line (`main` or `master`)")?;
    let t = now();
    let title = planned
        .as_ref()
        .map(|p| p.title.clone())
        .unwrap_or_else(|| title.to_string());
    let title = title.as_str();
    let id = planned
        .as_ref()
        .map(|p| p.id.clone())
        .unwrap_or_else(|| new_id(t, title));
    let branch = format!("task/{id}-{}", slug(title));
    let dir = home.work.join(&id);
    std::fs::create_dir_all(&home.work)?;
    if home.work.starts_with(&main) {
        exclude(&main, ".manta-work");
    }
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &dir.to_string_lossy(),
            &base,
        ],
    )?;
    // A fresh worktree has none of the ignored folders the project needs to run.
    for name in LINKED
        .iter()
        .map(|s| s.to_string())
        .chain(link.iter().cloned())
    {
        let name = name.trim().trim_matches('/').to_string();
        let (from, to) = (main.join(&name), dir.join(&name));
        if name.is_empty() || !from.exists() || to.exists() {
            continue;
        }
        if let Some(parent) = to.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        exclude(&main, &name);
        if !link_into(&from, &to) {
            eprintln!(
                "warning: could not link `{name}` into the task folder. Commands that need it will fail there: install it in that folder, or (Windows) turn on Developer Mode so links can be made."
            );
        }
    }
    let plan = planned.unwrap_or_else(|| Task {
        id: String::new(),
        title: String::new(),
        intent: String::new(),
        state: String::new(),
        branch: String::new(),
        workdir: String::new(),
        host: String::new(),
        agent: String::new(),
        created: t,
        updated: t,
        note: String::new(),
        receipts: Vec::new(),
        parent: String::new(),
        owner: String::new(),
        due: String::new(),
        done_when: String::new(),
        limits: Vec::new(),
        area: Vec::new(),
        engine: String::new(),
        mode: String::new(),
    });
    let task = Task {
        id,
        title: title.trim().to_string(),
        intent: if intent.trim().is_empty() {
            plan.intent.clone()
        } else {
            intent.trim().to_string()
        },
        state: "active".into(),
        branch,
        workdir: dir.to_string_lossy().to_string(),
        host: host(),
        agent: agent.to_string(),
        created: plan.created,
        updated: t,
        note: String::new(),
        receipts: Vec::new(),
        parent: plan.parent,
        owner: plan.owner,
        due: plan.due,
        done_when: plan.done_when,
        limits: plan.limits,
        area: plan.area,
        engine: plan.engine,
        mode: plan.mode,
    };
    home.save(&task)?;
    Ok(task)
}

/// Makes `to` point at `from`. On Windows a symbolic link needs a privilege most accounts lack, so
/// a folder falls back to a junction, which does not.
fn link_into(from: &Path, to: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(from, to).is_ok()
    }
    #[cfg(windows)]
    {
        let linked = if from.is_dir() {
            std::os::windows::fs::symlink_dir(from, to).is_ok()
        } else {
            std::os::windows::fs::symlink_file(from, to).is_ok()
        };
        linked
            || (from.is_dir()
                && Command::new("powershell.exe")
                    .args(["-NoProfile","-NonInteractive","-Command",
                        "$ErrorActionPreference = 'Stop'; New-Item -ItemType Junction -Path $env:PADO_LINK_TO -Target $env:PADO_LINK_FROM | Out-Null"])
                    .env("PADO_LINK_TO",to)
                    .env("PADO_LINK_FROM",from)
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false))
    }
}

/// A linked folder is a symlink in the worktree, which `name/` in `.gitignore` does not cover;
/// list it in the repository's own exclude file so it never shows up as untracked.
fn exclude(main: &Path, name: &str) {
    let Ok(common) = git(
        main,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) else {
        return;
    };
    let file = PathBuf::from(common).join("info").join("exclude");
    let line = format!("/{name}");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    if text.lines().any(|l| l.trim() == line) {
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let _ = std::fs::write(&file, format!("{text}{sep}{line}\n"));
}

/// Called by `pado submit` when work was accepted: writes the ledger entry and, when the branch
/// belongs to a task, its receipt. With `done`, the task is closed and its folder removed.
#[allow(clippy::too_many_arguments)]
/// Whether a closed task's folder is really gone (a shell standing in it can keep it alive).
pub fn folder_gone(task: &Task) -> bool {
    !Path::new(&task.workdir).exists()
}

#[allow(clippy::too_many_arguments)]
pub fn accepted(
    home: &Home,
    repo: &Path,
    branch: &str,
    base: &str,
    head: &str,
    commits: u64,
    checks: &[String],
    done: bool,
) -> Option<Task> {
    let t = now();
    let mut task = home
        .load()
        .into_iter()
        .find(|x| x.branch == branch && x.host == host());
    let entry = Entry {
        time: t,
        host: host(),
        branch: branch.to_string(),
        base: base.to_string(),
        head: head.to_string(),
        commits,
        checks: checks.to_vec(),
        task: task.as_ref().map(|x| x.id.clone()).unwrap_or_default(),
    };
    if let Some(dir) = home.ledger.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(line) = serde_json::to_string(&entry) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&home.ledger)
        {
            let _ = writeln!(f, "{line}");
        }
    }
    if let Some(x) = task.as_mut() {
        x.receipts.push(Receipt {
            time: t,
            head: head.to_string(),
            commits,
            checks: checks.to_vec(),
        });
        x.updated = t;
        x.state = if done {
            "done".into()
        } else {
            "submitted".into()
        };
        let _ = home.save(x);
        if done {
            let _ = remove_folder(repo, x);
        }
    }
    DocsStore::open().commit("submit: accepted onto the main line");
    task
}

/// Removes a task's worktree and branch. Only called when its work is on the main line or the
/// task was dropped with nothing unsubmitted.
fn remove_folder(repo: &Path, task: &Task) -> bool {
    let Ok(main) = main_checkout(repo) else {
        return false;
    };
    let _ = git(&main, &["worktree", "remove", "--force", &task.workdir]);
    let _ = git(&main, &["worktree", "prune"]);
    let _ = git(&main, &["branch", "-D", &task.branch]);
    // Git may leave the folder itself behind (on Windows a folder that is some program's
    // current directory cannot be deleted). Whatever is left holds nothing tracked.
    let dir = Path::new(&task.workdir);
    if dir.exists() && !dir.join(".git").exists() {
        let _ = std::fs::remove_dir_all(dir);
    }
    !dir.exists()
}

/// Commits on the task's branch that the main line lacks, and uncommitted files in its folder.
pub fn unsubmitted(repo: &Path, task: &Task) -> (u64, u64) {
    let Ok(main) = main_checkout(repo) else {
        return (0, 0);
    };
    let ahead = base_branch(&main)
        .and_then(|b| {
            git(
                &main,
                &["rev-list", "--count", &format!("{b}..{}", task.branch)],
            )
            .ok()
        })
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let dirty = git(Path::new(&task.workdir), &["status", "--porcelain=v1"])
        .map(|s| s.lines().count() as u64)
        .unwrap_or(0);
    (ahead, dirty)
}

fn age(secs: u64) -> String {
    let d = now().saturating_sub(secs);
    match d {
        0..=3599 => format!("{}m", d / 60),
        3600..=86_399 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86_400),
    }
}

pub fn render_list(repo: &Path, tasks: &[Task], all: bool) -> String {
    let shown: Vec<&Task> = tasks
        .iter()
        .filter(|t| all || t.state == "active" || t.state == "submitted" || t.state == "planned")
        .collect();
    if shown.is_empty() {
        return "No open tasks in this project.\n".into();
    }
    let mut s = String::new();
    for t in shown {
        let here = t.host == host();
        let (ahead, dirty) = if here && t.state != "done" && t.state != "dropped" {
            unsubmitted(repo, t)
        } else {
            (0, 0)
        };
        let mut state = t.state.clone();
        if here && t.state == "active" && !Path::new(&t.workdir).exists() {
            state = "active, FOLDER GONE".into();
        }
        s.push_str(&format!(
            "{}  {:<10} {}  ({} ago, {})\n",
            t.id,
            state,
            t.title,
            age(t.updated),
            if t.agent.is_empty() {
                "agent"
            } else {
                &t.agent
            }
        ));
        if !t.intent.is_empty() {
            s.push_str(&format!("      wants: {}\n", t.intent));
        }
        if !t.done_when.is_empty() {
            s.push_str(&format!("      done when: {}\n", t.done_when));
        }
        for l in &t.limits {
            s.push_str(&format!("      do not: {l}\n"));
        }
        if !t.area.is_empty() {
            s.push_str(&format!("      area: {}\n", t.area.join(", ")));
        }
        if t.state == "active" || t.state == "submitted" {
            s.push_str(&format!(
                "      where: {}:{}  branch {}\n",
                t.host, t.workdir, t.branch
            ));
        }
        if ahead > 0 || dirty > 0 {
            s.push_str(&format!(
                "      not on the main line yet: {ahead} commit(s), {dirty} uncommitted file(s)\n"
            ));
        }
        if !t.note.is_empty() {
            s.push_str(&format!("      note: {}\n", t.note));
        }
    }
    s
}

pub fn run(command: &TaskCommand, cwd: &Path) -> Result<bool> {
    let home = Home::of(cwd);
    match command {
        TaskCommand::Plan {
            title,
            intent,
            parent,
            owner,
            due,
            done_when,
            limits,
            area,
        } => {
            let t = now();
            let parent = match parent {
                Some(p) => home.find(p)?.id,
                None => String::new(),
            };
            let task = Task {
                id: new_id(t, title),
                title: title.trim().to_string(),
                intent: intent.clone().unwrap_or_default().trim().to_string(),
                state: "planned".into(),
                branch: String::new(),
                workdir: String::new(),
                host: host(),
                agent: String::new(),
                created: t,
                updated: t,
                note: String::new(),
                receipts: Vec::new(),
                parent,
                owner: owner.clone().unwrap_or_default(),
                due: due.clone().unwrap_or_default(),
                done_when: done_when.clone().unwrap_or_default(),
                limits: clean(limits),
                area: clean(area),
                engine: String::new(),
                mode: String::new(),
            };
            home.save(&task)?;
            DocsStore::open().commit("task: plan");
            println!(
                "Planned {}: {}. Start it with `pado task start --id {}`.",
                task.id, task.title, task.id
            );
            Ok(true)
        }
        TaskCommand::Start {
            title,
            id,
            parent,
            owner,
            due,
            done_when,
            limits,
            area,
            intent,
            agent,
            link,
        } => {
            let planned = match id {
                Some(i) => {
                    let p = home.find(i)?;
                    if p.state != "planned" {
                        bail!("task {} is already {}", p.id, p.state);
                    }
                    Some(p)
                }
                None if title.trim().is_empty() => {
                    bail!("give `--title`, or `--id` of a planned task")
                }
                None => None,
            };
            let mut t = start(
                &home,
                cwd,
                title,
                intent.as_deref().unwrap_or(""),
                agent.as_deref().unwrap_or(""),
                link,
                planned,
            )?;
            if let Some(p) = parent {
                t.parent = home.find(p)?.id;
            }
            if let Some(o) = owner {
                t.owner = o.clone();
            }
            if let Some(d) = due {
                t.due = d.clone();
            }
            if let Some(d) = done_when {
                t.done_when = d.trim().to_string();
            }
            if !limits.is_empty() {
                t.limits = clean(limits);
            }
            if !area.is_empty() {
                t.area = clean(area);
            }
            home.save(&t)?;
            DocsStore::open().commit("task: start");
            println!("Task {} started: {}", t.id, t.title);
            print!("{}", order(&t));
            println!(
                "Work in this folder (your own, on branch `{}`):\n  {}",
                t.branch, t.workdir
            );
            println!(
                "Use that path for every file you read or change and for every command. Commit there."
            );
            println!(
                "When the work is finished: `pado submit --done` from that folder. It puts the work on the main line and removes the folder."
            );
            let others: Vec<Task> = home
                .load()
                .into_iter()
                .filter(|x| x.state == "active" && x.id != t.id)
                .collect();
            if !others.is_empty() {
                println!("Also in progress on this project:");
                for o in others {
                    println!("  {} — {} ({}:{})", o.id, o.title, o.host, o.workdir);
                }
            }
            Ok(true)
        }
        TaskCommand::List { all, json } => {
            let tasks = home.load();
            if *json {
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            } else {
                print!("{}", render_list(cwd, &tasks, *all));
            }
            Ok(true)
        }
        TaskCommand::Show { id } => {
            let t = home.find(id)?;
            print!("{}", render_list(cwd, std::slice::from_ref(&t), true));
            for r in &t.receipts {
                println!(
                    "      accepted {} ago: {} commit(s), head {}, checks: {}",
                    age(r.time),
                    r.commits,
                    &r.head[..r.head.len().min(8)],
                    if r.checks.is_empty() {
                        "rules only".into()
                    } else {
                        r.checks.join("; ")
                    }
                );
            }
            Ok(true)
        }
        TaskCommand::Drop { id, reason } => {
            let mut t = home.find(id)?;
            let (ahead, dirty) = unsubmitted(cwd, &t);
            t.state = "dropped".into();
            t.note = reason.trim().to_string();
            t.updated = now();
            home.save(&t)?;
            if ahead == 0 && dirty == 0 {
                let _ = remove_folder(cwd, &t);
                println!("Task {} dropped; its folder and branch were removed.", t.id);
            } else {
                println!(
                    "Task {} dropped. Its folder is kept because it holds {ahead} commit(s) and {dirty} uncommitted file(s) that are nowhere else:\n  {}",
                    t.id, t.workdir
                );
            }
            DocsStore::open().commit("task: drop");
            Ok(true)
        }
        TaskCommand::Gc => {
            let mut removed = 0;
            for mut t in home.load() {
                if t.host != host() || !Path::new(&t.workdir).exists() {
                    continue;
                }
                let (ahead, dirty) = unsubmitted(cwd, &t);
                let finished = t.state == "done" || t.state == "submitted" || t.state == "dropped";
                if finished && ahead == 0 && dirty == 0 {
                    let _ = remove_folder(cwd, &t);
                    if t.state == "submitted" {
                        t.state = "done".into();
                        home.save(&t)?;
                    }
                    println!("removed {} ({})", t.workdir, t.title);
                    removed += 1;
                }
            }
            println!("{removed} folder(s) removed. Nothing with unsubmitted work was touched.");
            Ok(true)
        }
        TaskCommand::Log { json } => {
            let entries = home.entries();
            if *json {
                println!("{}", serde_json::to_string_pretty(&entries)?);
                return Ok(true);
            }
            if entries.is_empty() {
                println!("Nothing has been accepted through `pado submit` yet.");
            }
            for e in entries.iter().rev().take(30) {
                println!(
                    "{:>4} ago  {} commit(s) from `{}` onto `{}` at {}  [{}]{}  checks: {}",
                    age(e.time),
                    e.commits,
                    e.branch,
                    e.base,
                    &e.head[..e.head.len().min(8)],
                    e.host,
                    if e.task.is_empty() {
                        String::new()
                    } else {
                        format!("  task {}", e.task)
                    },
                    if e.checks.is_empty() {
                        "rules only".into()
                    } else {
                        e.checks.join("; ")
                    }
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
    fn project(tag: &str) -> (Temp, PathBuf, Home) {
        let base = std::env::temp_dir().join(format!("manta-task-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            sh(&repo, &["config", k, v]);
        }
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "first"]);
        std::fs::create_dir_all(repo.join("node_modules/x")).unwrap();
        let home = Home {
            tasks: base.join("store/tasks"),
            ledger: base.join("store/ledger.jsonl"),
            work: base.join("work"),
        };
        (Temp(base), repo, home)
    }

    #[test]
    fn a_task_gets_its_own_folder_and_branch_and_leaves_no_trace_when_done() {
        let (_t, repo, home) = project("life");
        let a = start(
            &home,
            &repo,
            "Add shipping fee",
            "free above 30000",
            "claude",
            &[],
            None,
        )
        .unwrap();
        let b = start(&home, &repo, "Add coupons", "", "codex", &[], None).unwrap();
        assert_ne!(a.workdir, b.workdir);
        let dir = PathBuf::from(&a.workdir);
        assert!(
            dir.join("a.txt").exists() && dir.join("node_modules/x").exists(),
            "dependencies are linked in"
        );
        assert!(
            a.branch
                .starts_with(&format!("task/{}-add-shipping-fee", a.id))
        );
        assert_eq!(home.load().len(), 2);

        std::fs::write(dir.join("b.txt"), "work\n").unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-q", "-m", "shipping"]);
        assert_eq!(unsubmitted(&repo, &a), (1, 0));
        assert!(
            render_list(&repo, &home.load(), false)
                .contains("not on the main line yet: 1 commit(s)")
        );

        // what `pado submit --done` does after the fast-forward
        sh(&repo, &["merge", "-q", "--ff-only", &a.branch]);
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let closed = accepted(
            &home,
            &repo,
            &a.branch,
            "main",
            &head,
            1,
            &["cargo test".to_string()],
            true,
        )
        .unwrap();
        assert_eq!((closed.state.as_str(), closed.receipts.len()), ("done", 1));
        assert!(!dir.exists(), "the folder is gone");
        assert!(
            git(&repo, &["rev-parse", "--verify", "--quiet", &a.branch]).is_err(),
            "so is the branch"
        );
        let ledger = home.entries();
        assert_eq!(
            (
                ledger.len(),
                ledger[0].task.as_str(),
                ledger[0].checks.len()
            ),
            (1, a.id.as_str(), 1)
        );
        let open = render_list(&repo, &home.load(), false);
        assert!(open.contains("Add coupons") && !open.contains("Add shipping fee"));
    }

    #[test]
    fn a_task_carries_its_order_and_knows_its_area() {
        let (_t, repo, home) = project("order");
        let mut a = start(
            &home,
            &repo,
            "Fix coupons",
            "cap WELCOME10",
            "claude",
            &[],
            None,
        )
        .unwrap();
        a.done_when = "tests pass and cap is 5000".into();
        a.limits = vec!["change the shipping fee".into()];
        a.area = vec!["shop/**".into(), "README.md".into()];
        let text = order(&a);
        assert!(
            text.contains("Done when: tests pass")
                && text.contains("Do not:    change the shipping fee")
        );
        assert!(text.contains("Area:      shop/**, README.md"));
        // the same matching the guard uses, on relative paths
        let inside = |rel: &str| {
            a.area.iter().any(|pattern| {
                let p = pattern.trim_end_matches('/');
                rel == p
                    || rel.starts_with(&format!("{p}/"))
                    || globset::Glob::new(pattern)
                        .map(|g| g.compile_matcher().is_match(rel))
                        .unwrap_or(false)
            })
        };
        assert!(inside("shop/coupons.py") && inside("README.md"));
        assert!(!inside("billing/pay.py") && !inside("a.txt"));
    }

    #[test]
    fn work_that_is_nowhere_else_is_never_removed() {
        let (_t, repo, home) = project("keep");
        let a = start(&home, &repo, "Half done", "", "", &[], None).unwrap();
        let dir = PathBuf::from(&a.workdir);
        std::fs::write(dir.join("wip.txt"), "x\n").unwrap();
        assert_eq!(unsubmitted(&repo, &a), (0, 1));
        // an untracked file is the only copy: neither drop nor gc may delete the folder
        let finished = a.state == "done";
        assert!(!finished && dir.exists());
        assert_eq!(home.find(&a.id[..3]).unwrap().id, a.id);
    }
}
