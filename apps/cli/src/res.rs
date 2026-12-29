//! `pado res`, `pado access`, `pado method` — the things sessions share besides files.
//!
//! Sessions collide on more than source code: one flashes a board another is reading from, two
//! start a server on the same port, a third cannot find the address of the test machine and asks
//! the person again. None of that is in Git.
//!
//! - **Resources** are read from the computer itself — serial devices, GPUs, listening ports with
//!   the process behind them, containers — so the list is never stale. A session that needs one
//!   to itself says so with `pado res hold`, and others see who holds it and why.
//! - **Access** is where things are reached: SSH hosts from the user's own SSH configuration, the
//!   computers of the tailnet, and entries added by hand (a URL, a database address). Names and
//!   addresses only — never a password or a key.
//! - **Method** is how the project is run: small pieces straight to the main line, phases a
//!   person signs off, or a release line kept apart. One word per project that every session
//!   reads at start.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};

use crate::docs::DocsStore;

#[derive(Subcommand, Debug, Clone)]
pub enum ResCommand {
    /// Devices, ports and containers on this computer, and who holds what
    List {
        #[arg(long)]
        json: bool,
    },
    /// Say that a resource is yours for now (a device path, `port:8080`, a container name)
    Hold {
        name: String,
        /// What you are doing with it
        #[arg(long)]
        why: String,
        /// How long the hold lasts, in minutes (it ends by itself; hold again to extend)
        #[arg(long, default_value_t = 120)]
        minutes: u64,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Give a held resource back
    Release { name: String },
}

#[derive(Subcommand, Debug, Clone)]
pub enum AccessCommand {
    /// Where things are reached: SSH hosts, tailnet computers, added entries
    List {
        #[arg(long)]
        json: bool,
    },
    /// Add an entry — an address and what it is for; never a password or a key
    Add {
        name: String,
        /// `ssh`, `url`, `db`, `rdp`, …
        #[arg(long)]
        kind: String,
        /// The address, e.g. `user@host`, `http://host:8767`, `postgres://host:5432/db`
        #[arg(long)]
        target: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Remove an added entry
    Remove { name: String },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ApprovalCommand {
    /// Ask the person to decide something; work that depends on it waits for the answer
    Request {
        /// What is to be decided, in one line
        #[arg(long)]
        title: String,
        /// What you propose and why; what happens on approval and on rejection
        #[arg(long)]
        detail: String,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Requests and their state
    List {
        /// Include decided ones
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// One request with the decision and the person's comment
    Show { id: String },
    /// Approve a request (the person does this)
    Approve {
        id: String,
        #[arg(long)]
        comment: Option<String>,
    },
    /// Reject a request (the person does this)
    Reject {
        id: String,
        #[arg(long)]
        comment: Option<String>,
    },
    /// Decide a request (the person does this, here or on the site)
    Decide {
        id: String,
        #[arg(long, conflicts_with = "reject")]
        approve: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        comment: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum MethodCommand {
    /// How this project is run
    Show,
    /// `trunk` (small pieces to the main line), `gated` (phases a person signs off), `release` (a release line kept apart)
    Set { name: String },
}

/// The ways a project can be run, with what each tells a session.
pub const METHODS: &[(&str, &str, &str)] = &[
    (
        "trunk",
        "지속 통합 — 작게, 자주, 본선에",
        "This project is run trunk-based: finish small pieces and submit each to the main line at once. Do not open long-lived branches.",
    ),
    (
        "gated",
        "단계 승인 — 계획 · 구현 · 검증마다 사람이 승인",
        "This project is run in gated phases: write the plan as tasks (`pado task plan`) and stop for the person's approval before implementing; submit when a task is complete and verified, and stop again before the next phase.",
    ),
    (
        "release",
        "릴리스 유지 — 납품 · 인증 판을 본선과 따로 유지",
        "This project keeps release lines apart from the main line: never merge or rebase a release branch on your own. Fix on the main line first, then tell the person which release lines need the same fix.",
    ),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hold {
    pub name: String,
    pub why: String,
    pub agent: String,
    pub host: String,
    pub since: u64,
    /// A hold is a lease: after this moment it no longer counts, whoever forgot to release it.
    #[serde(default)]
    pub until: u64,
    /// Grows with every grant of this resource; a holder with an older number has been overtaken.
    #[serde(default)]
    pub token: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: String,
    pub target: String,
    #[serde(default)]
    pub note: String,
}

/// A decision an agent asked the person for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Approval {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub agent: String,
    pub host: String,
    /// The project folder the request came from.
    pub place: String,
    pub created: u64,
    /// `pending`, `approved`, `rejected`
    pub state: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub decided: u64,
}

/// An agent session running on this computer.
#[derive(Debug, Clone, Serialize)]
pub struct Session {
    pub engine: String,
    pub cwd: String,
    pub pid: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Resource {
    /// `serial`, `gpu`, `port`, `container`
    pub kind: String,
    pub name: String,
    pub detail: String,
    /// The process or container using it, when one can be seen.
    pub used_by: String,
    /// The folder that process runs in — how a resource is matched to a project.
    pub cwd: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn host() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn slug(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn out(program: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(program).args(args).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).to_string())
}

fn holds_dir() -> PathBuf {
    DocsStore::open().global_dir().join("holds").join(host())
}

fn access_dir() -> PathBuf {
    DocsStore::open().global_dir().join("access")
}

pub fn holds() -> Vec<Hold> {
    let all: Vec<Hold> = std::fs::read_dir(holds_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| toml::from_str(&t).ok())
                .collect()
        })
        .unwrap_or_default();
    let t = now();
    all.into_iter()
        .filter(|h| h.until == 0 || h.until > t)
        .collect()
}

pub fn entries() -> Vec<Entry> {
    let mut v: Vec<Entry> = std::fs::read_dir(access_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| toml::from_str(&t).ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// The folder a process runs in and its command line, when this user may see them.
fn process(pid: &str) -> (String, String) {
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| {
            String::from_utf8_lossy(&b)
                .split('\0')
                .filter(|s| !s.is_empty())
                .take(4)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    (cwd, cmd)
}

/// Which process has a device file open, by looking at the open files of visible processes.
fn opener(device: &str) -> Option<String> {
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let pid = e.file_name().to_string_lossy().to_string();
        if !pid.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        if fds.flatten().any(|fd| {
            std::fs::read_link(fd.path())
                .map(|t| t.to_string_lossy() == device)
                .unwrap_or(false)
        }) {
            return Some(pid);
        }
    }
    None
}

/// Everything on this computer that sessions may have to share. Linux reads the most; other
/// systems report what the common tools give.
pub fn resources() -> Vec<Resource> {
    let mut v = Vec::new();
    // serial devices: boards being flashed or read
    let mut labels = std::collections::BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir("/dev/serial/by-id") {
        for e in rd.flatten() {
            if let Ok(t) = std::fs::canonicalize(e.path()) {
                labels.insert(
                    t.to_string_lossy().to_string(),
                    e.file_name().to_string_lossy().to_string(),
                );
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir("/dev") {
        let mut names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("ttyUSB") || n.starts_with("ttyACM"))
            .collect();
        names.sort();
        for n in names {
            let dev = format!("/dev/{n}");
            let (used_by, cwd) = match opener(&dev) {
                Some(pid) => {
                    let (cwd, cmd) = process(&pid);
                    (format!("{cmd} (pid {pid})"), cwd)
                }
                None => (String::new(), String::new()),
            };
            v.push(Resource {
                kind: "serial".into(),
                detail: labels.get(&dev).cloned().unwrap_or_default(),
                name: dev,
                used_by,
                cwd,
            });
        }
    }
    // GPUs
    if let Some(text) = out(
        "nvidia-smi",
        &[
            "--query-gpu=index,name,memory.used,memory.total,utilization.gpu",
            "--format=csv,noheader",
        ],
    ) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let f: Vec<&str> = line.split(',').map(str::trim).collect();
            v.push(Resource {
                kind: "gpu".into(),
                name: format!("gpu:{}", f.first().unwrap_or(&"?")),
                detail: format!(
                    "{} · {} / {} · {}",
                    f.get(1).unwrap_or(&""),
                    f.get(2).unwrap_or(&""),
                    f.get(3).unwrap_or(&""),
                    f.get(4).unwrap_or(&"")
                ),
                ..Resource::default()
            });
        }
    } else if let Ok(rd) = std::fs::read_dir("/sys/class/drm") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.starts_with("card") || n.contains('-') {
                continue;
            }
            let read = |f: &str| {
                std::fs::read_to_string(e.path().join("device").join(f)).unwrap_or_default()
            };
            let mb = |s: String| s.trim().parse::<u64>().map(|b| b / 1_048_576).unwrap_or(0);
            let (used, total) = (
                mb(read("mem_info_vram_used")),
                mb(read("mem_info_vram_total")),
            );
            let driver = std::fs::read_link(e.path().join("device").join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                .unwrap_or_default();
            v.push(Resource {
                kind: "gpu".into(),
                name: format!("gpu:{n}"),
                detail: if total > 0 {
                    format!("{driver} · {used} / {total} MiB")
                } else {
                    driver
                },
                ..Resource::default()
            });
        }
    }
    // listening ports and the process behind each
    if let Some(text) = out("ss", &["-ltnpH"]) {
        let mut seen = std::collections::BTreeSet::new();
        for line in text.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let Some(addr) = cols.get(3) else { continue };
            let port = addr.rsplit(':').next().unwrap_or("");
            if port.is_empty() || !seen.insert(port.to_string()) {
                continue;
            }
            let pid = line
                .split("pid=")
                .nth(1)
                .map(|s| {
                    s.chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<String>()
                })
                .unwrap_or_default();
            let (cwd, cmd) = if pid.is_empty() {
                (String::new(), String::new())
            } else {
                process(&pid)
            };
            v.push(Resource {
                kind: "port".into(),
                name: format!("port:{port}"),
                detail: addr.to_string(),
                used_by: if pid.is_empty() {
                    String::new()
                } else {
                    format!("{cmd} (pid {pid})")
                },
                cwd,
            });
        }
    }
    // containers, with the folder their compose project was started from
    if let Some(text) = out(
        "docker",
        &[
            "ps",
            "--format",
            "{{.Names}}\t{{.Image}}\t{{.Ports}}\t{{.Label \"com.docker.compose.project.working_dir\"}}",
        ],
    ) {
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            v.push(Resource {
                kind: "container".into(),
                name: f.first().unwrap_or(&"").to_string(),
                detail: format!("{} {}", f.get(1).unwrap_or(&""), f.get(2).unwrap_or(&""))
                    .trim()
                    .to_string(),
                used_by: String::new(),
                cwd: f.get(3).unwrap_or(&"").to_string(),
            });
        }
    }
    v
}

/// SSH hosts from the user's own configuration: alias, address and user. Key files are not read.
pub fn ssh_hosts() -> Vec<Entry> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let Some(text) = home
        .and_then(|h| std::fs::read_to_string(PathBuf::from(h).join(".ssh").join("config")).ok())
    else {
        return Vec::new();
    };
    let mut v: Vec<Entry> = Vec::new();
    let (mut host, mut user, mut port) = (String::new(), String::new(), String::new());
    let mut names: Vec<String> = Vec::new();
    let mut flush =
        |names: &mut Vec<String>, host: &mut String, user: &mut String, port: &mut String| {
            for n in names.drain(..).filter(|n| !n.contains('*')) {
                let addr = if host.is_empty() {
                    n.clone()
                } else {
                    host.clone()
                };
                let mut target = if user.is_empty() {
                    addr
                } else {
                    format!("{user}@{addr}")
                };
                if !port.is_empty() && port != "22" {
                    target.push_str(&format!(":{port}"));
                }
                v.push(Entry {
                    name: n,
                    kind: "ssh".into(),
                    target,
                    note: "~/.ssh/config".into(),
                });
            }
            host.clear();
            user.clear();
            port.clear();
        };
    for line in text.lines() {
        let line = line.trim();
        let (key, value) = line
            .split_once(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or((line, ""));
        let value = value.trim().trim_start_matches('=').trim();
        match key.to_lowercase().as_str() {
            "host" => {
                flush(&mut names, &mut host, &mut user, &mut port);
                names = value.split_whitespace().map(str::to_string).collect();
            }
            "hostname" => host = value.to_string(),
            "user" => user = value.to_string(),
            "port" => port = value.to_string(),
            _ => {}
        }
    }
    flush(&mut names, &mut host, &mut user, &mut port);
    v
}

/// Computers of the tailnet, as `tailscale status` lists them.
pub fn tailnet() -> Vec<Entry> {
    out("tailscale", &["status"])
        .map(|text| {
            text.lines()
                .filter_map(|l| {
                    let c: Vec<&str> = l.split_whitespace().collect();
                    (c.len() >= 4 && c[0].contains('.')).then(|| Entry {
                        name: c[1].to_string(),
                        kind: "tailnet".into(),
                        target: c[0].to_string(),
                        note: format!(
                            "{} · {}",
                            c[3],
                            if l.contains("offline") {
                                "offline"
                            } else {
                                "online"
                            }
                        ),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn approvals_dir() -> PathBuf {
    DocsStore::open().global_dir().join("approvals")
}

pub fn approvals() -> Vec<Approval> {
    let mut v: Vec<Approval> = std::fs::read_dir(approvals_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| toml::from_str(&t).ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|a| std::cmp::Reverse(a.created));
    v
}

/// Records the person's decision. Returns the request, or `None` when the id matches nothing.
pub fn decide(id: &str, approve: bool, comment: &str) -> Option<Approval> {
    let mut a = approvals()
        .into_iter()
        .find(|a| a.id.starts_with(id) && !id.is_empty())?;
    a.state = if approve {
        "approved".into()
    } else {
        "rejected".into()
    };
    a.comment = comment.trim().to_string();
    a.decided = now();
    std::fs::write(
        approvals_dir().join(format!("{}.toml", a.id)),
        toml::to_string_pretty(&a).ok()?,
    )
    .ok()?;
    DocsStore::open().commit("approval: decided");
    Some(a)
}

/// Agent sessions running on this computer, found by their processes. Linux only.
pub fn sessions() -> Vec<Session> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return v;
    };
    for e in rd.flatten() {
        let pid = e.file_name().to_string_lossy().to_string();
        if !pid.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(raw) = std::fs::read(e.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = String::from_utf8_lossy(&raw)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let Some(first) = args.first() else { continue };
        let name = first.rsplit('/').next().unwrap_or("");
        // A session started through the hub is `hapi <engine> …`; one started by hand is the
        // engine's own program.
        let engine = if name == "hapi" {
            args.get(1)
                .filter(|a| ["claude", "codex", "agy", "opencode"].contains(&a.as_str()))
                .cloned()
        } else if ["claude", "codex", "agy", "opencode"].contains(&name) && args.len() <= 3 {
            Some(name.to_string())
        } else {
            None
        };
        let Some(engine) = engine else { continue };
        let cwd = std::fs::read_link(e.path().join("cwd"))
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        v.push(Session { engine, cwd, pid });
    }
    v.sort_by(|a, b| a.cwd.cmp(&b.cwd).then(a.engine.cmp(&b.engine)));
    v
}

fn method_file(repo: &Path) -> PathBuf {
    DocsStore::open().project_dir(repo).join("method")
}

/// The method set for the project in `repo`: (name, label, what a session is told). `trunk` when unset.
pub fn method(repo: &Path) -> (&'static str, &'static str, &'static str) {
    let name = std::fs::read_to_string(method_file(repo)).unwrap_or_default();
    *METHODS
        .iter()
        .find(|m| m.0 == name.trim())
        .unwrap_or(&METHODS[0])
}

pub fn run_res(command: &ResCommand, _cwd: &Path) -> Result<bool> {
    match command {
        ResCommand::List { json } => {
            let (res, held) = (resources(), holds());
            if *json {
                println!(
                    "{}",
                    serde_json::json!({ "host": host(), "resources": res, "holds": held })
                );
                return Ok(true);
            }
            for r in &res {
                let h = held.iter().find(|h| h.name == r.name);
                println!(
                    "{:<10} {:<28} {}{}{}",
                    r.kind,
                    r.name,
                    r.detail,
                    if r.used_by.is_empty() {
                        String::new()
                    } else {
                        format!("  <- {}", r.used_by)
                    },
                    h.map(|h| format!("  HELD by {}: {}", h.agent, h.why))
                        .unwrap_or_default()
                );
            }
            for h in held
                .iter()
                .filter(|h| !res.iter().any(|r| r.name == h.name))
            {
                println!(
                    "{:<10} {:<28} HELD by {}: {} (not present right now)",
                    "?", h.name, h.agent, h.why
                );
            }
            Ok(true)
        }
        ResCommand::Hold {
            name,
            why,
            agent,
            minutes,
        } => {
            if let Some(h) = holds().into_iter().find(|h| h.name == *name) {
                println!(
                    "`{name}` is already held by {} — {}. Tell the user, or wait for `pado res release {name}`.",
                    h.agent, h.why
                );
                return Ok(false);
            }
            // The token only grows: read the last one granted for this resource, live or not.
            let last = std::fs::read_to_string(holds_dir().join(format!("{}.toml", slug(name))))
                .ok()
                .and_then(|t| {
                    t.lines().find_map(|l| {
                        l.strip_prefix("token = ")
                            .or_else(|| l.strip_prefix("released_token = "))
                            .and_then(|v| v.trim().parse::<u64>().ok())
                    })
                })
                .unwrap_or(0);
            let h = Hold {
                name: name.clone(),
                why: why.trim().to_string(),
                agent: agent.clone().unwrap_or_else(|| "agent".into()),
                host: host(),
                since: now(),
                until: now() + minutes * 60,
                token: last + 1,
            };
            std::fs::create_dir_all(holds_dir())?;
            std::fs::write(
                holds_dir().join(format!("{}.toml", slug(name))),
                toml::to_string_pretty(&h)?,
            )?;
            DocsStore::open().commit("res: hold");
            println!(
                "`{name}` is yours for {minutes} minute(s) (lease {}), or until `pado res release {name}`.",
                h.token
            );
            Ok(true)
        }
        ResCommand::Release { name } => {
            let file = holds_dir().join(format!("{}.toml", slug(name)));
            if !holds().iter().any(|h| h.name == *name) {
                bail!("`{name}` is not held on this computer");
            }
            // Not deleted but marked released: a deletion cannot be told apart from "never heard
            // of it" when computers exchange records, and the hold would come back.
            let token = holds()
                .iter()
                .find(|h| h.name == *name)
                .map(|h| h.token)
                .unwrap_or(0);
            std::fs::write(
                &file,
                format!("released = {}\nreleased_token = {token}\n", now()),
            )?;
            DocsStore::open().commit("res: release");
            println!("`{name}` released.");
            Ok(true)
        }
    }
}

pub fn run_access(command: &AccessCommand, _cwd: &Path) -> Result<bool> {
    match command {
        AccessCommand::List { json } => {
            let (added, ssh, net) = (entries(), ssh_hosts(), tailnet());
            if *json {
                println!(
                    "{}",
                    serde_json::json!({ "entries": added, "ssh": ssh, "tailnet": net })
                );
                return Ok(true);
            }
            for (title, list) in [
                ("Added", &added),
                ("SSH (from ~/.ssh/config)", &ssh),
                ("Tailnet", &net),
            ] {
                println!("{title}:");
                for e in list {
                    println!("  {:<26} {:<8} {}  {}", e.name, e.kind, e.target, e.note);
                }
            }
            Ok(true)
        }
        AccessCommand::Add {
            name,
            kind,
            target,
            note,
        } => {
            let lower = format!("{target} {}", note.clone().unwrap_or_default()).to_lowercase();
            if lower.contains("password")
                || lower.contains("passwd")
                || lower.contains("비밀번호")
                || target.contains("://")
                    && target.split("://").nth(1).is_some_and(|r| {
                        r.split('@').next().is_some_and(|c| c.contains(':')) && r.contains('@')
                    })
            {
                bail!(
                    "that looks like it contains a password. Store the address only; secrets do not belong here."
                );
            }
            let e = Entry {
                name: name.clone(),
                kind: kind.clone(),
                target: target.clone(),
                note: note.clone().unwrap_or_default(),
            };
            std::fs::create_dir_all(access_dir())?;
            std::fs::write(
                access_dir().join(format!("{}.toml", slug(name))),
                toml::to_string_pretty(&e)?,
            )?;
            DocsStore::open().commit("access: add");
            println!("Added `{name}`.");
            Ok(true)
        }
        AccessCommand::Remove { name } => {
            if std::fs::remove_file(access_dir().join(format!("{}.toml", slug(name)))).is_err() {
                bail!("no added entry `{name}`");
            }
            DocsStore::open().commit("access: remove");
            println!("Removed `{name}`.");
            Ok(true)
        }
    }
}

pub fn run_approval(command: &ApprovalCommand, cwd: &Path) -> Result<bool> {
    match command {
        ApprovalCommand::Request {
            title,
            detail,
            agent,
        } => {
            let t = now();
            let a = Approval {
                id: format!(
                    "a{}",
                    &crate::rules::fingerprint(&format!("{t}{title}"))[..5]
                ),
                title: title.trim().to_string(),
                detail: detail.trim().to_string(),
                agent: agent.clone().unwrap_or_else(|| "agent".into()),
                host: host(),
                place: cwd.to_string_lossy().to_string(),
                created: t,
                state: "pending".into(),
                comment: String::new(),
                decided: 0,
            };
            std::fs::create_dir_all(approvals_dir())?;
            std::fs::write(
                approvals_dir().join(format!("{}.toml", a.id)),
                toml::to_string_pretty(&a)?,
            )?;
            DocsStore::open().commit("approval: request");
            println!(
                "Requested {}: {}. Do not act on it until it is approved — check with `pado approval show {}`. Tell the user it is waiting.",
                a.id, a.title, a.id
            );
            Ok(true)
        }
        ApprovalCommand::List { all, json } => {
            let list: Vec<Approval> = approvals()
                .into_iter()
                .filter(|a| *all || a.state == "pending")
                .collect();
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(true);
            }
            if list.is_empty() {
                println!("Nothing is waiting for a decision.");
            }
            for a in list {
                println!(
                    "{}  {:<9} {}  ({}, {})",
                    a.id, a.state, a.title, a.agent, a.place
                );
            }
            Ok(true)
        }
        ApprovalCommand::Show { id } => {
            let Some(a) = approvals()
                .into_iter()
                .find(|a| a.id.starts_with(id.as_str()))
            else {
                bail!("no request `{id}`");
            };
            println!("{} [{}] {}\n{}", a.id, a.state, a.title, a.detail);
            match a.state.as_str() {
                "pending" => println!("Still waiting for the person. Do not go ahead."),
                "approved" => println!(
                    "APPROVED{}",
                    if a.comment.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", a.comment)
                    }
                ),
                _ => println!(
                    "REJECTED{} — do not do it.",
                    if a.comment.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", a.comment)
                    }
                ),
            }
            Ok(a.state != "rejected")
        }
        ApprovalCommand::Approve { id, comment } | ApprovalCommand::Reject { id, comment } => {
            let approve = matches!(command, ApprovalCommand::Approve { .. });
            match decide(id, approve, comment.as_deref().unwrap_or("")) {
                Some(a) => {
                    println!("{} {}: {}", a.id, a.state, a.title);
                    Ok(true)
                }
                None => bail!("no request `{id}`"),
            }
        }
        ApprovalCommand::Decide {
            id,
            approve,
            reject,
            comment,
        } => {
            if approve == reject {
                bail!("say `--approve` or `--reject`");
            }
            match decide(id, *approve, comment.as_deref().unwrap_or("")) {
                Some(a) => {
                    println!("{} {}: {}", a.id, a.state, a.title);
                    Ok(true)
                }
                None => bail!("no request `{id}`"),
            }
        }
    }
}

pub fn run_method(command: &MethodCommand, cwd: &Path) -> Result<bool> {
    match command {
        MethodCommand::Show => {
            let current = method(cwd);
            for m in METHODS {
                println!(
                    "{} {:<8} {}",
                    if m.0 == current.0 { "*" } else { " " },
                    m.0,
                    m.1
                );
            }
            Ok(true)
        }
        MethodCommand::Set { name } => {
            let Some(m) = METHODS.iter().find(|m| m.0 == name.as_str()) else {
                bail!("unknown method `{name}`: use trunk, gated or release");
            };
            let file = method_file(cwd);
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&file, m.0)?;
            DocsStore::open().commit("method: set");
            println!(
                "This project is now run as `{}` — {}. Sessions read it when they start.",
                m.0, m.1
            );
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_have_a_default_and_three_distinct_instructions() {
        assert_eq!(METHODS[0].0, "trunk");
        assert_eq!(METHODS.len(), 3);
        assert!(METHODS.iter().all(|m| !m.2.is_empty()));
    }

    #[test]
    fn resource_names_become_safe_file_names() {
        assert_eq!(slug("/dev/ttyUSB0"), "_dev_ttyUSB0");
        assert_eq!(slug("port:8080"), "port_8080");
    }
}
