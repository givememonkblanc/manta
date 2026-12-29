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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: String,
    pub target: String,
    #[serde(default)]
    pub note: String,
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
    std::fs::read_dir(holds_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                .filter_map(|t| toml::from_str(&t).ok())
                .collect()
        })
        .unwrap_or_default()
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
        ResCommand::Hold { name, why, agent } => {
            if let Some(h) = holds().into_iter().find(|h| h.name == *name) {
                println!(
                    "`{name}` is already held by {} — {}. Tell the user, or wait for `pado res release {name}`.",
                    h.agent, h.why
                );
                return Ok(false);
            }
            let h = Hold {
                name: name.clone(),
                why: why.trim().to_string(),
                agent: agent.clone().unwrap_or_else(|| "agent".into()),
                host: host(),
                since: now(),
            };
            std::fs::create_dir_all(holds_dir())?;
            std::fs::write(
                holds_dir().join(format!("{}.toml", slug(name))),
                toml::to_string_pretty(&h)?,
            )?;
            DocsStore::open().commit("res: hold");
            println!("`{name}` is yours until `pado res release {name}`.");
            Ok(true)
        }
        ResCommand::Release { name } => {
            let file = holds_dir().join(format!("{}.toml", slug(name)));
            if std::fs::remove_file(&file).is_err() {
                bail!("`{name}` is not held on this computer");
            }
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
