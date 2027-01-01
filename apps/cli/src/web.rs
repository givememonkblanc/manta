//! `pado web` — the projects on this computer, in a browser.
//!
//! What `pado` knows is spread over commands an agent runs: open tasks, what reached the main
//! line, where a project drifted apart, the trail of intent, the rules waiting for approval. A
//! person should not have to read chat transcripts to learn any of it. This serves one page that
//! shows all of it per project, read from the private store and the repositories themselves.
//!
//! The store holds documents that must not be published, so the server listens on this computer
//! only unless a token is given. It reads; the one thing it writes is the person's decision on a
//! request an agent made.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::docs::DocsStore;
use crate::task::Home;

const PAGE: &str = include_str!("web.html");

#[derive(clap::Args, Debug, Clone)]
pub struct WebArgs {
    /// Port to listen on
    #[arg(long, default_value_t = 7420)]
    pub port: u16,
    /// Address to listen on; anything but this computer needs `--token`
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    /// Shared secret a browser must present (`?t=<token>` once); required when listening for other computers
    #[arg(long)]
    pub token: Option<String>,
}

fn host_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn projects_dir() -> PathBuf {
    DocsStore::open().root().join("projects")
}

/// Keys are folder names in the store; anything else is refused, so a request cannot name a path.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key.contains(['/', '\\'])
        && key != "."
        && key != ".."
        && projects_dir().join(key).is_dir()
}

/// Where the project's main checkout is on this computer, if it has been seen here.
fn place(key: &str) -> Option<PathBuf> {
    let file = projects_dir().join(key).join("places").join(host_name());
    let path = PathBuf::from(std::fs::read_to_string(file).ok()?.trim());
    path.is_dir().then_some(path)
}

/// Runs this program's own command in a project folder and returns its JSON output.
fn own_json(dir: &Path, args: &[&str]) -> Value {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Command::new(exe).args(args).current_dir(dir).output().ok())
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or(Value::Null)
}

fn home_of(key: &str) -> Home {
    let project = projects_dir().join(key);
    Home {
        tasks: project.join("tasks"),
        ledger: project.join("ledger.jsonl"),
        work: PathBuf::new(),
    }
}

fn tasks_json(key: &str, repo: Option<&Path>) -> Vec<Value> {
    let here = host_name();
    home_of(key)
        .load()
        .into_iter()
        .rev()
        .map(|t| {
            let live = t.host == here && (t.state == "active" || t.state == "submitted");
            let (ahead, dirty) = match repo {
                Some(r) if live => crate::task::unsubmitted(r, &t),
                _ => (0, 0),
            };
            let gone = live && !Path::new(&t.workdir).exists();
            let mut v = serde_json::to_value(&t).unwrap_or(Value::Null);
            v["ahead"] = json!(ahead);
            v["dirty"] = json!(dirty);
            v["folder_gone"] = json!(gone);
            v["here"] = json!(t.host == here);
            v
        })
        .collect()
}

fn notes_json(key: &str) -> Vec<Value> {
    let mut notes = crate::notes::load_all(&projects_dir().join(key).join("thoughts"));
    notes.reverse();
    notes
        .into_iter()
        .take(100)
        .map(|n| {
            json!({
                "id": n.id, "title": n.title, "created": n.created, "engine": n.engine, "branch": n.branch,
                "commits": n.commits, "intent": n.intent, "decisions": n.decisions,
                "reversed": n.reversed.iter().map(|(what, _)| what.clone()).collect::<Vec<_>>(),
                "result": n.result, "open": n.open,
            })
        })
        .collect()
}

fn access_json() -> Value {
    json!({
        "entries": crate::res::entries(),
        "ssh": crate::res::ssh_hosts(),
        "tailnet": crate::res::tailnet(),
    })
}

/// The computers this project has been worked on, with its folder there.
fn places(key: &str) -> Vec<Value> {
    std::fs::read_dir(projects_dir().join(key).join("places"))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let path = std::fs::read_to_string(e.path()).ok()?;
                    Some(json!({ "host": e.file_name().to_string_lossy(), "path": path.trim() }))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn project_keys() -> Vec<String> {
    let mut keys: Vec<String> = std::fs::read_dir(projects_dir())
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    keys.sort();
    keys
}

/// The drift survey of a project, kept for a minute: it walks the repository.
fn drift_cached(key: &str, repo: &Path) -> Value {
    static CACHE: Mutex<Vec<(String, Instant, Value)>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, at, v)) = cache.iter().find(|(k, _, _)| k == key)
        && at.elapsed().as_secs() < 60
    {
        return v.clone();
    }
    // A one-shot `pado api` has no memory between runs: the survey is also kept on disk,
    // for five minutes, so asking again does not walk every repository again.
    let file = rustcode_storage::AppPaths::resolve()
        .data_dir
        .join("cache")
        .join("drift")
        .join(format!("{key}.json"));
    let fresh = std::fs::metadata(&file)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|d| d.as_secs() < 300);
    let kept = fresh
        .then(|| std::fs::read_to_string(&file).ok())
        .flatten()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let v = match kept {
        Some(v) => v,
        None => {
            let v = own_json(repo, &["drift", "--json", "--no-sizes", "--no-docs"]);
            if let Some(dir) = file.parent()
                && std::fs::create_dir_all(dir).is_ok()
            {
                let _ = std::fs::write(&file, v.to_string());
            }
            v
        }
    };
    cache.retain(|(k, _, _)| k != key);
    cache.push((key.to_string(), Instant::now(), v.clone()));
    v
}

/// Accepted work for the current checkout, without running a machine survey,
/// loading terminal output, or using the query as a filesystem path.
fn history(root: &str) -> Value {
    let mut rows = Vec::new();
    for key in project_keys() {
        if place(&key).as_deref() != Some(Path::new(root)) {
            continue;
        }
        for event in home_of(&key).entries() {
            rows.push(json!({
                "time": event.time, "branch": event.branch, "base": event.base,
                "commits": event.commits, "task": event.task
            }));
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row["time"].as_u64().unwrap_or(0)));
    rows.truncate(100);
    Value::Array(rows)
}

/// Everything the person's desk shows: what waits for a decision, who is at work, what is open.
fn home() -> Value {
    let keys = project_keys();
    let places: Vec<(String, PathBuf)> = keys
        .iter()
        .filter_map(|k| place(k).map(|p| (k.clone(), p)))
        .collect();
    let project_of = |cwd: &str| -> Option<&str> {
        places
            .iter()
            .filter(|(_, p)| Path::new(cwd).starts_with(p))
            .max_by_key(|(_, p)| p.as_os_str().len())
            .map(|(k, _)| k.as_str())
    };
    let sessions: Vec<Value> = crate::res::sessions()
        .into_iter()
        .map(|s| json!({ "engine": s.engine, "cwd": s.cwd, "project": project_of(&s.cwd) }))
        .collect();
    let mut desk: Vec<Value> = crate::res::approvals()
        .into_iter()
        .filter(|a| a.state == "pending")
        .map(|a| {
            json!({ "kind": "request", "id": a.id, "title": a.title, "detail": a.detail, "who": a.agent,
                    "project": project_of(&a.place), "time": a.created })
        })
        .collect();
    let (mut tasks, mut accepted_today, mut recent) = (Vec::new(), 0u64, Vec::new());
    let day = now() - now() % 86_400;
    for key in &keys {
        let repo = place(key);
        for t in tasks_json(key, repo.as_deref()) {
            if ["planned", "active", "submitted"].contains(&t["state"].as_str().unwrap_or("")) {
                let mut t = t.clone();
                t["project"] = json!(key);
                tasks.push(t);
            }
        }
        for e in home_of(key).entries() {
            if e.time >= day {
                accepted_today += 1;
            }
            recent.push(json!({ "time": e.time, "project": key, "what": format!("{} → {}", e.branch, e.base), "commits": e.commits, "task": e.task }));
        }
        // a branch held back on purpose: the person should know the reason stands
        if let Ok(rd) = std::fs::read_dir(projects_dir().join(key).join("holds")) {
            for e in rd.flatten() {
                if let Ok(text) = std::fs::read_to_string(e.path()) {
                    let reason = text.lines().nth(1).unwrap_or("").to_string();
                    desk.push(json!({ "kind": "hold", "project": key, "title": format!("보류 중: {}", e.path().file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), "detail": reason }));
                }
            }
        }
        let Some(repo) = repo else { continue };
        let rules = own_json(&repo, &["rules", "status", "--json"]);
        for p in rules["project"]["pending"].as_array().into_iter().flatten() {
            desk.push(json!({ "kind": "rule", "project": key, "title": format!("규칙 제안: {}", p["summary"].as_str().unwrap_or("")), "detail": p["reason"] }));
        }
        let d = drift_cached(key, &repo);
        let owned: Vec<String> = tasks
            .iter()
            .filter_map(|t| t["branch"].as_str().map(str::to_string))
            .collect();
        let stray: Vec<&Value> = d["branches"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| !owned.iter().any(|o| Some(o.as_str()) == b["name"].as_str()))
            .collect();
        if !stray.is_empty() {
            let commits: u64 = stray.iter().map(|b| b["ahead"].as_u64().unwrap_or(0)).sum();
            desk.push(json!({ "kind": "drift", "project": key,
                "title": format!("주인 없는 브랜치 {}개 — 합칠지, 따로 둘지 정해야 합니다", stray.len()),
                "detail": format!("본선에 없는 커밋 {commits}개 · {}", stray.iter().take(4).filter_map(|b| b["name"].as_str()).collect::<Vec<_>>().join(", ")) }));
        }
        let loose = d["modified"].as_u64().unwrap_or(0) + d["deleted"].as_u64().unwrap_or(0);
        if loose >= 20 && d["days_since_commit"].as_u64().unwrap_or(0) >= 7 {
            desk.push(json!({ "kind": "drift", "project": key,
                "title": format!("커밋되지 않은 변경 {loose}건이 {}일째 떠 있습니다", d["days_since_commit"].as_u64().unwrap_or(0)),
                "detail": "깃 밖에 있어서 다른 세션과 기기에서 보이지 않습니다" }));
        }
        if d["git"] == true && d["remote"] == false {
            desk.push(json!({ "kind": "drift", "project": key, "title": "원격 저장소가 없습니다 — 이 기기에만 있습니다", "detail": "" }));
        }
    }
    let all_orders = orders();
    for o in all_orders.iter().filter(|o| o["state"] == "needs_you") {
        desk.push(json!({ "kind": "session", "project": o["project"], "session": o["session"],
            "title": format!("세션이 허락을 기다립니다 — {}", o["task"]["title"].as_str().unwrap_or("")), "detail": o["screen"] }));
    }
    recent.sort_by_key(|e| std::cmp::Reverse(e["time"].as_u64().unwrap_or(0)));
    recent.truncate(8);
    let disk = Command::new("df")
        .args(["-k", "--output=size,avail", "/"])
        .output()
        .ok()
        .and_then(|o| {
            let t = String::from_utf8_lossy(&o.stdout).to_string();
            let n: Vec<u64> = t
                .lines()
                .nth(1)?
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            Some(json!({ "total_gb": n.first()? / 1_048_576, "free_gb": n.get(1)? / 1_048_576 }))
        });
    let res = crate::res::resources();
    json!({
        "host": host_name(),
        "sessions": sessions,
        "desk": desk,
        "tasks": tasks,
        "accepted_today": accepted_today,
        "orders": { "running": all_orders.iter().filter(|o| o["state"] == "running" || o["state"] == "needs_you").count(),
                    "waiting": all_orders.iter().filter(|o| o["state"] == "waiting").count() },
        "recent": recent,
        "holds": crate::res::holds(),
        "devices": res.iter().filter(|r| r.kind == "serial" || r.kind == "gpu").collect::<Vec<_>>(),
        "counts": { "containers": res.iter().filter(|r| r.kind == "container").count(), "ports": res.iter().filter(|r| r.kind == "port").count() },
        "disk": disk,
        "projects": keys.iter().map(|k| json!({ "key": k, "path": place(k).map(|p| p.display().to_string()) })).collect::<Vec<_>>(),
    })
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn key_of(root: &Path) -> String {
    DocsStore::open()
        .project_dir(root)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Orders with the state a person cares about, and the screen of the session carrying each out.
fn orders() -> Vec<Value> {
    let sessions = crate::session::live();
    let mut out = Vec::new();
    for root in crate::session::projects() {
        let key = key_of(&root);
        for t in Home::of(&root).load() {
            if t.engine.is_empty() {
                continue;
            }
            let name = format!("pado-{}", t.id);
            let held = sessions.iter().find(|l| l.name == name);
            let view = held
                .and_then(|_| crate::session::screen(&name, 40).ok())
                .unwrap_or_default();
            let stuck = held.is_some() && crate::session::waiting(&view);
            let state = match (t.state.as_str(), held.is_some(), stuck) {
                ("planned", _, _) => "waiting",
                ("active" | "submitted", true, true) => "needs_you",
                ("active" | "submitted", true, false) => "running",
                ("active" | "submitted", false, _) => "no_session",
                (other, _, _) => other,
            };
            let tail: Vec<&str> = view.lines().filter(|l| !l.trim().is_empty()).collect();
            let tail = tail[tail.len().saturating_sub(14)..].join("\n");
            out.push(json!({ "state": state, "project": key, "task": t, "session": held.map(|_| &name), "screen": tail }));
        }
    }
    out.sort_by_key(|o| std::cmp::Reverse(o["task"]["updated"].as_u64().unwrap_or(0)));
    out
}

/// The body of a POST that changes something, answered as (status, JSON).
fn post(path: &str, v: &Value, background: bool) -> (u16, Value) {
    let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let list = |k: &str| -> Vec<String> {
        v[k].as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    match path {
        "/api/approval" => match crate::res::decide(
            &text("id"),
            v["approve"].as_bool().unwrap_or(false),
            &text("comment"),
        ) {
            Some(a) => (200, json!(a)),
            None => (404, json!({"error": "no such request"})),
        },
        "/api/order" => {
            let key = text("project");
            let Some(root) = valid_key(&key).then(|| place(&key)).flatten() else {
                return (
                    400,
                    json!({"error": "오더는 이 기기에 폴더가 있는 프로젝트에 내립니다"}),
                );
            };
            let mode = text("mode");
            match crate::session::order(
                &root,
                &text("title"),
                &text("intent"),
                &text("done_when"),
                &list("limits"),
                &list("area"),
                &text("engine"),
                if mode.is_empty() { "build" } else { &mode },
                &text("owner"),
                &text("due"),
            ) {
                Ok(t) => {
                    // A server answers at once and assigns behind; a one-shot command must
                    // finish assigning before it exits.
                    if background {
                        std::thread::spawn(|| {
                            let _ = crate::session::dispatch();
                        });
                    } else {
                        let _ = crate::session::dispatch();
                    }
                    (200, json!(t))
                }
                Err(e) => (400, json!({"error": e.to_string()})),
            }
        }
        "/api/dispatch" => {
            let (started, closed) = crate::session::dispatch();
            (200, json!({ "started": started, "closed": closed }))
        }
        "/api/session/stop" => {
            if !text("name").starts_with("pado-") {
                return (400, json!({"error": "not a pado session"}));
            }
            match crate::session::stop(&text("name")) {
                Ok(()) => (200, json!({"ok": true})),
                Err(e) => (400, json!({"error": e.to_string()})),
            }
        }
        "/api/session/send" => match crate::session::send(&text("name"), &text("message")) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (400, json!({"error": e.to_string()})),
        },
        "/api/session/key" => {
            let key = text("key");
            if !["1", "2", "3", "4", "Enter", "Escape"].contains(&key.as_str())
                || !text("name").starts_with("pado-")
            {
                return (400, json!({"error": "that key cannot be sent"}));
            }
            match crate::session::key(&text("name"), &key) {
                Ok(()) => (200, json!({"ok": true})),
                Err(e) => (400, json!({"error": e.to_string()})),
            }
        }
        _ => (404, json!({"error": "not found"})),
    }
}

fn summary(key: &str) -> Value {
    let repo = place(key);
    let tasks = tasks_json(key, repo.as_deref());
    let open = tasks
        .iter()
        .filter(|t| t["state"] == "active" || t["state"] == "submitted" || t["state"] == "planned")
        .count();
    let owed = tasks
        .iter()
        .filter(|t| t["ahead"].as_u64().unwrap_or(0) + t["dirty"].as_u64().unwrap_or(0) > 0)
        .count();
    let ledger = home_of(key).entries();
    json!({
        "key": key,
        "path": repo.as_ref().map(|p| p.display().to_string()),
        "open_tasks": open,
        "owed": owed,
        "accepted": ledger.len(),
        "last": ledger.last(),
        "notes": notes_json(key).len(),
        "method": repo.as_ref().map(|r| { let m = crate::res::method(r); json!({"name": m.0, "label": m.1}) }),
    })
}

fn route(path: &str, query: &[(String, String)]) -> (u16, &'static str, String) {
    let get = |k: &str| {
        query
            .iter()
            .find(|(q, _)| q == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let json_ok = |v: Value| (200, "application/json; charset=utf-8", v.to_string());
    match path {
        "/" => (200, "text/html; charset=utf-8", PAGE.to_string()),
        "/api/projects" => {
            let mut keys: Vec<String> = std::fs::read_dir(projects_dir())
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.path().is_dir())
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            keys.sort();
            let list: Vec<Value> = keys.iter().map(|k| summary(k)).collect();
            json_ok(json!({ "host": host_name(), "projects": list }))
        }
        "/api/project" => {
            let key = get("key");
            if !valid_key(key) {
                return (
                    404,
                    "application/json; charset=utf-8",
                    json!({"error": "no such project"}).to_string(),
                );
            }
            let repo = place(key);
            let mut out = summary(key);
            out["tasks"] = json!(tasks_json(key, repo.as_deref()));
            let mut ledger = home_of(key).entries();
            ledger.reverse();
            out["ledger"] = json!(ledger);
            out["notes"] = json!(notes_json(key));
            let all = crate::res::resources();
            let mine: Vec<&crate::res::Resource> = match &repo {
                Some(r) => {
                    let root = r.to_string_lossy().to_string();
                    all.iter()
                        .filter(|x| !x.cwd.is_empty() && x.cwd.starts_with(&root))
                        .collect()
                }
                None => Vec::new(),
            };
            out["resources"] = json!(mine);
            out["holds"] = json!(crate::res::holds());
            out["access"] = access_json();
            out["places"] = json!(places(key));
            out["methods"] = json!(
                crate::res::METHODS
                    .iter()
                    .map(|m| json!({"name": m.0, "label": m.1, "tells": m.2}))
                    .collect::<Vec<_>>()
            );
            out["rules"] = match &repo {
                Some(r) => own_json(r, &["rules", "status", "--json"]),
                None => Value::Null,
            };
            json_ok(out)
        }
        // What this pado can do, for a program deciding how much to lean on it.
        "/api/hello" => json_ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "host": host_name(),
            "sessions": crate::session::can_hold(),
            "span": 7,
        })),
        "/api/home" => json_ok(home()),
        "/api/history" if Path::new(get("root")).is_absolute() => json_ok(history(get("root"))),
        "/api/history" => (
            400,
            "application/json; charset=utf-8",
            json!({"error":"an absolute project root is required"}).to_string(),
        ),
        "/api/orders" => {
            json_ok(json!({ "orders": orders(), "span": 7, "open": crate::session::live().len() }))
        }
        "/api/approvals" => json_ok(json!(crate::res::approvals())),
        "/api/machine" => json_ok(json!({
            "host": host_name(),
            "resources": crate::res::resources(),
            "holds": crate::res::holds(),
            "access": access_json(),
            "sessions": crate::res::sessions(),
        })),
        "/api/drift" => {
            let key = get("key");
            match valid_key(key).then(|| place(key)).flatten() {
                Some(repo) => {
                    let mut args = vec!["drift", "--json"];
                    if get("sizes") != "1" {
                        args.push("--no-sizes");
                    }
                    json_ok(own_json(&repo, &args))
                }
                None => (
                    404,
                    "application/json; charset=utf-8",
                    json!({"error": "this project's folder is not on this computer"}).to_string(),
                ),
            }
        }
        _ => (404, "text/plain; charset=utf-8", "not found".into()),
    }
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len()
                && hex(bytes[i + 1]).is_some()
                && hex(bytes[i + 2]).is_some() =>
            {
                out.push((hex(bytes[i + 1]).unwrap() * 16 + hex(bytes[i + 2]).unwrap()) as u8);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn handle(mut stream: TcpStream, token: &Option<String>) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let (mut cookie, mut length, mut ours) = (String::new(), 0usize, false);
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        let lower = h.to_lowercase();
        if let Some(v) = lower.strip_prefix("cookie:") {
            cookie = h[h.len() - v.len()..].trim().to_string();
        } else if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        } else if lower.starts_with("x-pado:") {
            // A header a plain cross-site form cannot send.
            ours = true;
        }
    }
    let mut body_in = vec![0u8; length.min(65_536)];
    if length > 0 && std::io::Read::read_exact(&mut reader, &mut body_in).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    let (path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let query: Vec<(String, String)> = raw_query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect();
    let mut extra = String::new();
    let allowed = match token {
        None => true,
        Some(t) => {
            query.iter().any(|(k, v)| k == "t" && v == t)
                || cookie.split(';').any(|c| c.trim() == format!("pado={t}"))
        }
    };
    let (status, kind, body) = if method == "POST" && ours && allowed {
        let v: Value = serde_json::from_slice(&body_in).unwrap_or(Value::Null);
        let (code, out) = post(path, &v, true);
        (code, "application/json; charset=utf-8", out.to_string())
    } else if method != "GET" {
        (
            405,
            "text/plain; charset=utf-8",
            "only decisions can be posted".to_string(),
        )
    } else if let Some(t) = token {
        let presented = query.iter().any(|(k, v)| k == "t" && v == t);
        let remembered = cookie.split(';').any(|c| c.trim() == format!("pado={t}"));
        if presented {
            extra = format!("Set-Cookie: pado={t}; HttpOnly; SameSite=Strict; Path=/\r\n");
        }
        if presented || remembered {
            route(path, &query)
        } else {
            (
                401,
                "text/plain; charset=utf-8",
                "open this address with ?t=<token>".to_string(),
            )
        }
    } else {
        route(path, &query)
    };
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body.as_bytes());
}

#[derive(clap::Args, Debug, Clone)]
pub struct ApiArgs {
    /// What to read or change, as the web page would ask: `/api/home`, `/api/orders`, …
    pub path: String,
    /// A query value, `key=value` (repeatable)
    #[arg(long)]
    pub query: Vec<String>,
    /// Change something: the JSON body (`-` reads it from standard input)
    #[arg(long)]
    pub post: Option<String>,
}

/// One request answered on standard output, for a program (the IDE) that would rather run a
/// command than keep a port open. Fails when the answer is an error.
pub fn api(args: &ApiArgs) -> Result<bool> {
    if !args.path.starts_with("/api/") {
        bail!("only `/api/...` can be asked");
    }
    let (status, body) = match &args.post {
        Some(raw) => {
            let raw = if raw == "-" {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
                s
            } else {
                raw.clone()
            };
            let v: Value = serde_json::from_str(&raw).context("the body is not JSON")?;
            let (code, out) = post(&args.path, &v, false);
            (code, out.to_string())
        }
        None => {
            let query: Vec<(String, String)> = args
                .query
                .iter()
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let (code, _, body) = route(&args.path, &query);
            (code, body)
        }
    };
    println!("{body}");
    Ok(status < 400)
}

pub fn run(args: &WebArgs, _cwd: &Path) -> Result<bool> {
    let local = matches!(args.host.as_str(), "127.0.0.1" | "localhost" | "::1");
    if !local && args.token.is_none() {
        bail!(
            "refusing to listen on {} without `--token`: the store holds private documents. Add `--token <secret>` and open the page with `?t=<secret>`.",
            args.host
        );
    }
    let listener = TcpListener::bind((args.host.as_str(), args.port))
        .with_context(|| format!("cannot listen on {}:{}", args.host, args.port))?;
    println!(
        "pado web: http://{}:{}/{}",
        args.host,
        args.port,
        if args.token.is_some() {
            "?t=<token>"
        } else {
            ""
        }
    );
    println!("Stop with Ctrl+C.");
    // The first look at every project takes a while; do it before anyone opens the page.
    std::thread::spawn(|| {
        let _ = home();
    });
    // The dispatcher: waiting orders get a session when one is free; finished orders lose theirs.
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(20));
            let _ = crate::session::dispatch();
        }
    });
    for stream in listener.incoming().flatten() {
        let token = args.token.clone();
        std::thread::spawn(move || handle(stream, &token));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_decoded_and_keys_cannot_be_paths() {
        assert_eq!(
            decode("github.com-me-%ED%8C%8C%EB%8F%84+x"),
            "github.com-me-파도 x"
        );
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz%4"), "%zz%4");
        assert!(
            !valid_key("../secrets") && !valid_key("") && !valid_key("a/b") && !valid_key("..")
        );
    }

    #[test]
    fn history_is_never_an_unscoped_feed() {
        assert_eq!(route("/api/history", &[]).0, 400);
        let relative = vec![("root".to_owned(), "../private".to_owned())];
        assert_eq!(route("/api/history", &relative).0, 400);
    }

    #[test]
    fn unknown_routes_and_projects_are_refused() {
        assert_eq!(route("/etc/passwd", &[]).0, 404);
        let q = vec![("key".to_string(), "../..".to_string())];
        assert_eq!(route("/api/project", &q).0, 404);
        assert_eq!(route("/api/drift", &q).0, 404);
        assert!(route("/", &[]).2.contains("<title>Pado"));
    }
}
