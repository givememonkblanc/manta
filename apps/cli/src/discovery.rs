//! Local help index. Never execute a command found in help text.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const KNOWN: &[&str] = &[
    "codex",
    "claude",
    "opencode",
    "agy",
    "gemini",
    "goose",
    "aider",
    "cursor-agent",
    "copilot",
    "kiro-cli",
    "qwen",
    "amp",
    "cline",
    "droid",
    "auggie",
    "kilo",
    "kimi",
    "crush",
    "pi",
    "hermes",
    "openhands",
    "openclaw",
];

fn binary(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
        let file = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if file.is_file() {
            return Some(file);
        }
    }
    None
}

pub fn catalog() -> Value {
    Value::Array(
        KNOWN
            .iter()
            .map(|&name| {
                let full = matches!(name, "codex" | "claude" | "opencode" | "agy");
                json!({"engine":name,"installed":binary(name).is_some(),"managed":full,
           "transport":match name{"codex"|"claude"=>"jsonl","opencode"|"agy"=>"acp",_=>"help-only"},
           "tracking":matches!(name,"codex"|"claude")})
            })
            .collect(),
    )
}

fn read_help(name: &str) -> Result<String> {
    ensure!(
        KNOWN.contains(&name),
        "unknown agent, pipe its help to commands --stdin"
    );
    let exe = binary(name).context("agent executable not found on PATH")?;
    let mut child = Command::new(exe)
        .arg("--help")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let reader = |pipe: Box<dyn Read + Send>| std::thread::spawn(move || read(pipe));
    let a = reader(Box::new(child.stdout.take().unwrap()));
    let b = reader(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > Duration::from_secs(8) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("agent help timed out");
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(format!(
        "{}\n{}",
        a.join()
            .map_err(|_| anyhow::anyhow!("help reader failed"))??,
        b.join()
            .map_err(|_| anyhow::anyhow!("help reader failed"))??
    ))
}

fn read(input: impl Read) -> Result<String> {
    let mut buf = Vec::new();
    input.take(512001).read_to_end(&mut buf)?;
    ensure!(buf.len() <= 512000, "help output too large");
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn entries(text: &str, query: &str) -> Vec<String> {
    let mut rows: Vec<String> = vec![];
    let mut commands = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.ends_with(':') && !line.starts_with(char::is_whitespace) {
            commands = trimmed.to_ascii_lowercase().contains("command");
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let line = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.starts_with(['-', '/'])
            || (commands
                && indent <= 4
                && trimmed.contains("  ")
                && trimmed.starts_with(char::is_alphanumeric))
        {
            rows.push(line);
        } else if let Some(last) = rows
            .last_mut()
            .filter(|s| indent > 4 && line.len() + s.len() <= 1000)
        {
            last.push(' ');
            last.push_str(&line);
        }
    }
    let query = query.to_lowercase();
    rows.into_iter()
        .filter(|s| s.to_lowercase().contains(&query))
        .take(400)
        .collect()
}

pub fn search(agent: &str, query: &str, stdin: bool) -> Result<Value> {
    let help = if stdin {
        read(std::io::stdin())?
    } else {
        read_help(agent)?
    };
    let rows = entries(&help, query);
    Ok(json!({"agent":agent,"source":if stdin{"stdin"}else{"--help"},"matches":rows}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn help_is_searchable_data_only() {
        let text = "Commands:\n  resume    Restore a session\nOptions:\n  --limit    maximum\n             number of turns";
        assert_eq!(entries(text, "RESUME"), ["resume Restore a session"]);
        assert_eq!(entries(text, "turns"), ["--limit maximum number of turns"]);
        assert!(read_help("../custom").is_err());
    }
}
