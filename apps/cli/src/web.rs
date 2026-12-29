//! `pado web` — the projects on this computer, in a browser.
//!
//! What `pado` knows is spread over commands an agent runs: open tasks, what reached the main
//! line, where a project drifted apart, the trail of intent, the rules waiting for approval. A
//! person should not have to read chat transcripts to learn any of it. This serves one page that
//! shows all of it per project, read from the private store and the repositories themselves.
//!
//! The store holds documents that must not be published, so the server listens on this computer
//! only unless a token is given, and it changes nothing: every route is a read.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;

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
        "/api/machine" => json_ok(json!({
            "host": host_name(),
            "resources": crate::res::resources(),
            "holds": crate::res::holds(),
            "access": access_json(),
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
    let mut cookie = String::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some(v) = h
            .strip_prefix("Cookie:")
            .or_else(|| h.strip_prefix("cookie:"))
        {
            cookie = v.trim().to_string();
        }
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
    let (status, kind, body) = if method != "GET" {
        (405, "text/plain; charset=utf-8", "read only".to_string())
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
    println!("Read-only. Stop with Ctrl+C.");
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
    fn unknown_routes_and_projects_are_refused() {
        assert_eq!(route("/etc/passwd", &[]).0, 404);
        let q = vec![("key".to_string(), "../..".to_string())];
        assert_eq!(route("/api/project", &q).0, 404);
        assert_eq!(route("/api/drift", &q).0, 404);
        assert!(route("/", &[]).2.contains("<title>Pado"));
    }
}
