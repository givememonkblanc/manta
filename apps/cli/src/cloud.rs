//! Deploy only an explicitly reviewed bundle. The server owns supervision.
use crate::delivery::{git, snapshot};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

const CONTROL: &str = include_str!("cloud_control.py");
const WATCH: &str = include_str!("cloud_watch.py");

#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    #[arg(value_parser=["doctor","preview","deploy","status","rollback","stop","remove"])]
    action: String,
    /// Existing SSH alias or user@host. Use local for a local smoke test.
    #[arg(long)]
    host: String,
    #[arg(long)]
    name: String,
    /// Loopback port on the destination
    #[arg(long, default_value_t = 18080)]
    port: u16,
    #[arg(long, default_value="static",value_parser=["static","docker"])]
    kind: String,
    #[arg(long, default_value = "dist")]
    folder: String,
    #[arg(long, default_value_t = 8080)]
    internal: u16,
    #[arg(long, default_value = "/")]
    probe: String,
    /// Required for deploy. Copy both values from preview.
    #[arg(long)]
    digest: Option<String>,
    #[arg(long)]
    snapshot: Option<String>,
}

pub fn recommend(root: &Path, pkg: &Value) -> Value {
    let has = |name: &str| root.join(name).is_file();
    let deps = &pkg["dependencies"];
    let service = ["next", "express", "fastify", "@nestjs/core", "koa"]
        .iter()
        .find(|n| deps[**n].is_string())
        .copied();
    let stateful = [
        "postgres",
        "pg",
        "redis",
        "mongoose",
        "mysql2",
        "sqlite3",
        "better-sqlite3",
        "@prisma/client",
    ]
    .iter()
    .any(|n| deps[*n].is_string())
        || has("prisma/schema.prisma");
    let docker = has("Dockerfile");
    let output = ["dist", "build", "out", ".dist", "public"]
        .iter()
        .find(|dir| has(&format!("{dir}/index.html")))
        .copied();
    let static_hint = pkg["devDependencies"]["vite"].is_string()
        || has("vite.config.ts")
        || has("index.html")
        || output.is_some();
    let (kind, evidence) = if has("native/Cargo.toml") && has("package.json") {
        ("desktop", "native/Cargo.toml")
    } else if docker {
        ("docker", "Dockerfile")
    } else if let Some(name) = service {
        ("docker", name)
    } else if stateful {
        ("docker", "Database")
    } else if static_hint {
        ("static", output.unwrap_or("index.html / Vite"))
    } else if has("Cargo.toml") || has("pyproject.toml") || has("requirements.txt") {
        ("docker", "Rust / Python")
    } else {
        ("unknown", "")
    };
    json!({"kind":kind,"folder":output.unwrap_or("dist"),"dockerfile":docker,
           "evidence":evidence,"stateful":stateful})
}

fn safe_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn validate(a: &Args) -> Result<()> {
    ensure!(
        safe_name(&a.name),
        "Use a short service name with letters, numbers, - or _"
    );
    ensure!(
        !a.host.is_empty()
            && a.host.len() <= 200
            && a.host.as_bytes()[0].is_ascii_alphanumeric()
            && a.host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_@.".contains(&c))
            && a.host.matches('@').count() <= 1,
        "Use an SSH alias or user@host"
    );
    ensure!(a.port >= 1024 && a.internal != 0, "Invalid port");
    ensure!(
        a.probe.starts_with('/')
            && !a.probe.starts_with("//")
            && a.probe.len() <= 256
            && a.probe
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_.-".contains(&c)),
        "Invalid probe path"
    );
    Ok(())
}

fn check_path(path: &str) -> Result<()> {
    for piece in path.split('/') {
        let part = piece.to_ascii_lowercase();
        ensure!(
            !part.is_empty()
                && !part.contains(['\\', ':'])
                && !part.chars().any(char::is_control)
                && !matches!(
                    part.as_str(),
                    "." | ".."
                        | ".git"
                        | ".ssh"
                        | ".aws"
                        | ".npmrc"
                        | ".netrc"
                        | "id_rsa"
                        | "id_ed25519"
                        | "credentials.json"
                )
                && !part.starts_with(".env")
                && ![".pem", ".key", ".p12", ".pfx"]
                    .iter()
                    .any(|ext| part.ends_with(ext)),
            "Remove sensitive or unsupported path from the release: {path}"
        );
    }
    Ok(())
}

pub(super) fn files(root: &Path, kind: &str, folder: &str) -> Result<Value> {
    let mut paths = Vec::new();
    let base = if kind == "docker" {
        for name in git(root, &["ls-files", "-z"])?
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
        {
            paths.push(std::str::from_utf8(name)?.to_owned());
        }
        root.to_owned()
    } else {
        check_path(folder)?;
        let mut base = root.to_owned();
        for part in folder.split('/') {
            base.push(part);
            ensure!(
                base.symlink_metadata()?.is_dir(),
                "Expected a real build directory"
            );
        }
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(base.join(&dir))? {
                let entry = entry?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("Non-UTF8 filename"))?;
                let path = format!("{dir}{name}");
                check_path(&path)?;
                if entry.file_type()?.is_dir() {
                    dirs.push(format!("{path}/"));
                } else {
                    paths.push(path);
                }
                ensure!(paths.len() + dirs.len() <= 5000, "Too many files");
            }
        }
        base
    };
    let required = if kind == "docker" {
        "Dockerfile"
    } else {
        "index.html"
    };
    ensure!(
        paths.iter().any(|p| p == required),
        "Missing {required} in release"
    );
    ensure!(paths.len() <= 5000, "Release exceeds 5000 files");
    paths.sort();
    let mut size = 0;
    let mut result = Vec::new();
    for name in paths {
        check_path(&name)?;
        let mut file = base.clone();
        for part in name.split('/') {
            file.push(part);
            ensure!(
                !file.symlink_metadata()?.is_symlink(),
                "Links are not supported: {name}"
            );
        }
        let meta = file.metadata()?;
        size += meta.len();
        ensure!(
            meta.is_file() && size <= 32 * 1024 * 1024,
            "Use regular files and limit the bundle to 32 MiB"
        );
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        result.push(json!([name, STANDARD.encode(fs::read(file)?), executable]));
    }
    Ok(json!(result))
}

pub fn run(a: &Args, root: &Path) -> Result<()> {
    validate(a)?;
    let mut req = json!({"action":a.action,"name":a.name,"kind":a.kind,"port":a.port});
    if matches!(a.action.as_str(), "preview" | "deploy") {
        let head = String::from_utf8(git(root, &["rev-parse", "--verify", "HEAD"])?)?;
        let source = snapshot(root, head.trim())?;
        let bundle = files(root, &a.kind, &a.folder)?;
        let spec = json!({"kind":a.kind,"port":a.port,"internal":a.internal,"probe":a.probe});
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(&a.host, &a.name, &spec, &bundle))?);
        let digest = format!("{:x}", hash.finalize());
        if a.action == "preview" {
            let names: Vec<_> = bundle.as_array().unwrap().iter().map(|v| &v[0]).collect();
            println!(
                "{}",
                json!({"digest":digest,"snapshot":source,"files":names,"config":spec})
            );
            return Ok(());
        }
        ensure!(
            a.snapshot.as_deref() == Some(&source) && a.digest.as_deref() == Some(&digest),
            "Source, destination or artifact changed. Review again."
        );
        req["files"] = bundle;
        req["config"] = spec;
        req["digest"] = json!(digest);
        req["worker"] = json!(WATCH);
    }
    req["program"] = json!(CONTROL);
    let bootstrap = "import json,sys;req=json.load(sys.stdin.buffer);exec(req.pop(\"program\"))";
    let mut cmd = if a.host == "local" {
        let exe = std::env::current_exe()?;
        let runtime = exe.with_file_name("runtime").join("python.exe");
        let mut local = if cfg!(windows) && runtime.is_file() {
            Command::new(runtime)
        } else {
            Command::new(if cfg!(windows) { "python" } else { "python3" })
        };
        local.args(["-I", "-c", bootstrap]);
        local
    } else {
        let mut ssh = Command::new("ssh");
        ssh.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            &a.host,
            &format!("python3 -I -c '{bootstrap}'"),
        ]);
        ssh
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Install Python 3 for local mode or OpenSSH for remote deployment")?;
    let mut input = child.stdin.take().unwrap();
    let sent = serde_json::to_writer(&mut input, &req);
    let _ = input.flush();
    drop(input);
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "Cloud operation failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        );
    }
    sent?;
    let result: Value = serde_json::from_slice(&out.stdout)?;
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_are_relative_and_do_not_include_key_files() {
        for path in [
            "../dist",
            "a/.git/config",
            "a/.env.local",
            "cert.KEY",
            "a\\b",
            "/home",
            "id_ed25519",
        ] {
            assert!(check_path(path).is_err());
        }
        assert!(check_path(".dist/assets/main.js").is_ok());
        assert!(!safe_name("--stop"));
    }
    #[test]
    fn differentiates_static_and_database_apps() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert_eq!(
            recommend(&root, &json!({"devDependencies":{"vite":"1"}}))["kind"],
            "static"
        );
        let api = recommend(&root, &json!({"dependencies":{"express":"5","pg":"1"}}));
        assert_eq!(api["kind"], "docker");
        assert_eq!(api["stateful"], true);
    }
}
