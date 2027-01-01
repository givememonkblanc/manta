//! Read-only release plan. Never evaluate project commands during discovery.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const STAGES: [&str; 9] = [
    "qa", "stress", "security", "review", "build", "fix", "deploy", "health", "rollback",
];

pub(super) fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git").current_dir(root).args(args).output()?;
    ensure!(out.status.success(), "Open a Git worktree with a commit");
    Ok(out.stdout)
}

fn read(root: &Path, name: &str) -> Result<Value> {
    let path = root.join(name);
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 1024 * 1024,
        "Invalid {name}"
    );
    serde_json::from_slice(&fs::read(path)?).with_context(|| format!("Invalid {name}"))
}

fn commands(root: &Path, profile: &Value) -> Result<Value> {
    let package = read(root, "package.json")?;
    let mut plan = json!({});
    let runner = if root.join("bun.lock").exists() || root.join("bun.lockb").exists() {
        "bun"
    } else if root.join("pnpm-lock.yaml").exists() {
        "pnpm"
    } else if root.join("yarn.lock").exists() {
        "yarn"
    } else {
        "npm"
    };
    for (stage, script) in [
        ("qa", "test"),
        ("stress", "test:stress"),
        ("security", "test:security"),
        ("review", "test:adversarial"),
        ("build", "build"),
        ("fix", "fix"),
        ("deploy", "deploy"),
        ("health", "health"),
        ("rollback", "rollback"),
    ] {
        if package["scripts"][script].is_string() {
            plan[stage] = json!(format!("{runner} run {script}"));
        }
    }
    if root.join("Cargo.toml").is_file() {
        if plan["qa"].is_null() {
            plan["qa"] = json!("cargo test --locked");
        }
        if plan["build"].is_null() {
            plan["build"] = json!("cargo build --locked --release");
        }
    }
    ensure!(profile.is_object(), "Expected a delivery profile object");
    if let Some(value) = profile.get("commands") {
        for (key, value) in value.as_object().context("Expected a commands object")? {
            let command = value.as_str().context("Expected a command string")?.trim();
            ensure!(
                STAGES.contains(&key.as_str())
                    && !command.is_empty()
                    && command.len() <= 1000
                    && !command.chars().any(char::is_control),
                "Invalid delivery command: {key}"
            );
            plan[key] = json!(command);
        }
    }
    Ok(plan)
}

// Bind review to actual working files, including new uncommitted files. Never read through a link.
pub(super) fn snapshot(root: &Path, head: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(head);
    let files = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    for path in files.split(|c| *c == 0).filter(|p| !p.is_empty()) {
        let file = root.join(std::str::from_utf8(path)?);
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        let meta = match file.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                hash.update(b"deleted");
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if meta.is_symlink() {
            hash.update(b"link");
            hash.update(fs::read_link(file)?.as_os_str().as_encoded_bytes());
        } else if meta.is_file() {
            hash.update(b"file");
            hash.update(meta.len().to_le_bytes());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                hash.update(meta.permissions().mode().to_le_bytes());
            }
            std::io::copy(&mut fs::File::open(file)?, &mut hash)?;
        } else {
            bail!(
                "Review submodule or special file separately: {}",
                file.display()
            );
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn run(root: &Path) -> Result<()> {
    let head = String::from_utf8(git(root, &["rev-parse", "--verify", "HEAD"])?)?;
    let head = head.trim();
    let profile = read(root, ".manta-delivery.json")?;
    let plan = commands(root, &profile)?;
    println!(
        "{}",
        json!({
            "head": head, "snapshot": snapshot(root, head)?, "commands": plan,
            "recommendation": crate::cloud::recommend(root, &read(root, "package.json")?),
            "spec": profile["spec"].as_str().unwrap_or_default(),
            "target": profile["target"].as_str().unwrap_or_default(),
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_overrides_discovery_without_running_commands() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"exit 1","health":"exit 1"}}"#,
        )
        .unwrap();
        let plan = commands(&root, &json!({"commands":{"qa":"test locally"}})).unwrap();
        assert_eq!(plan["qa"], "test locally");
        assert_eq!(plan["health"], "npm run health");
        assert!(plan.get("deploy").is_none());
        assert!(commands(&root, &json!({"commands":{"deploy":"a\nb"}})).is_err());
        assert!(commands(&root, &json!({"commands":{"typo":"test"}})).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
