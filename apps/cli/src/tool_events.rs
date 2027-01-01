use super::artifacts::hash_file;
use super::shared::Participant;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

type Versions = BTreeMap<String, String>;

#[derive(Default, Serialize, Deserialize)]
pub struct Trace {
    pub reads: Versions,
    pub writes: BTreeSet<String>,
    pub uncertain: BTreeSet<String>,
    pub log: String,
}

pub fn versions(root: &Path) -> Result<Versions> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()?;
    ensure!(output.status.success(), "cannot enumerate worktree inputs");
    let mut versions = Versions::new();
    for path in std::str::from_utf8(&output.stdout)?.split_terminator('\0') {
        if let Ok(hash) = hash_file(root, path) {
            versions.insert(path.to_owned(), hash);
        }
    }
    Ok(versions)
}

fn cat_paths(command: &str) -> Option<Vec<String>> {
    if command.contains(['\n', '\r', '$', '`', '|', '&', ';', '<', '>']) {
        return None;
    }
    let mut words = shlex::split(command)?;
    if let [shell, flag, inner] = words.as_slice()
        && matches!(shell.as_str(), "/bin/bash" | "/bin/sh" | "bash" | "sh")
        && matches!(flag.as_str(), "-lc" | "-c")
    {
        words = shlex::split(inner)?;
    }
    let (program, args) = words.split_first()?;
    if !matches!(program.as_str(), "cat" | "/bin/cat" | "/usr/bin/cat") {
        return None;
    }
    let args = args.strip_prefix(&["--".to_string()]).unwrap_or(args);
    if args.is_empty()
        || args
            .iter()
            .any(|arg| arg.starts_with('-') || arg.contains(['*', '?', '[', '{', '~']))
    {
        return None;
    }
    Some(args.to_vec())
}

impl Trace {
    fn observe(&mut self, root: &Path, before: &Versions, paths: Option<Vec<String>>) {
        let Some(paths) = paths else {
            self.uncertain.insert("unrecognized tool input".into());
            return;
        };
        for name in paths {
            let path = root.join(name);
            let relative = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .map(|text| text.trim_start_matches("./"));
            if let Some(key) = relative.filter(|key| before.contains_key(*key)) {
                self.reads.insert(key.to_string(), before[key].clone());
            } else {
                self.uncertain.insert("input outside snapshot".into());
            }
        }
    }

    pub fn parse(
        &mut self,
        engine: Participant,
        root: &Path,
        before: &Versions,
        raw: &str,
    ) -> Result<String> {
        let after = versions(root)?;
        self.writes.extend(
            before
                .keys()
                .chain(after.keys())
                .filter(|key| before.get(*key) != after.get(*key))
                .cloned(),
        );
        let mut pending = BTreeSet::new();
        let mut reply = String::new();
        let mut complete = false;
        for line in raw.lines().filter(|line| !line.trim().is_empty()) {
            let event: Value = serde_json::from_str(line).context("invalid agent JSON event")?;
            let kind = event["type"].as_str().unwrap_or("");
            match engine {
                Participant::Claude => match kind {
                    "assistant" | "user" => {
                        for block in event["message"]["content"].as_array().into_iter().flatten() {
                            match block["type"].as_str() {
                                Some("tool_use") => {
                                    pending.insert(
                                        block["id"].as_str().context("missing tool id")?.to_owned(),
                                    );
                                    let input = &block["input"];
                                    let paths = match block["name"].as_str() {
                                        Some("Read") => input["file_path"]
                                            .as_str()
                                            .map(|path| vec![path.to_owned()]),
                                        Some("Bash") => {
                                            input["command"].as_str().and_then(cat_paths)
                                        }
                                        Some("Write" | "Edit" | "MultiEdit" | "NotebookEdit") => {
                                            if let Some(path) = input["file_path"]
                                                .as_str()
                                                .or(input["notebook_path"].as_str())
                                            {
                                                self.writes.insert(
                                                    Path::new(path)
                                                        .strip_prefix(root)
                                                        .unwrap_or(Path::new(path))
                                                        .display()
                                                        .to_string(),
                                                );
                                            }
                                            continue;
                                        }
                                        _ => None,
                                    };
                                    self.observe(root, before, paths);
                                }
                                Some("tool_result") => {
                                    let known =
                                        pending.remove(block["tool_use_id"].as_str().unwrap_or(""));
                                    if !known || block["is_error"] == true {
                                        self.uncertain.insert("failed or unmatched tool".into());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    "result" => {
                        ensure!(
                            event["is_error"] != true && event["subtype"] == "success",
                            "Claude reported failure"
                        );
                        reply = event["result"].as_str().unwrap_or("").to_owned();
                        complete = true;
                    }
                    _ => {}
                },
                Participant::Agy | Participant::Opencode => {
                    anyhow::bail!("this engine does not support dependency tracking")
                }
                Participant::Codex => match kind {
                    "item.started" => {
                        pending.insert(
                            event["item"]["id"]
                                .as_str()
                                .context("missing item id")?
                                .to_owned(),
                        );
                    }
                    "item.completed" => {
                        let item = &event["item"];
                        pending.remove(item["id"].as_str().unwrap_or(""));
                        match item["type"].as_str() {
                            Some("agent_message") if item["phase"] != "commentary" => {
                                reply = item["text"].as_str().unwrap_or("").to_owned();
                            }
                            Some("command_execution")
                                if item["exit_code"] == 0 && item["status"] == "completed" =>
                            {
                                self.observe(
                                    root,
                                    before,
                                    item["command"].as_str().and_then(cat_paths),
                                );
                            }
                            Some("agent_message" | "reasoning" | "todo_list") => {}
                            _ => {
                                self.uncertain
                                    .insert("failed or unsupported Codex item".into());
                            }
                        }
                    }
                    "turn.completed" => complete = true,
                    "turn.failed" => anyhow::bail!("Codex reported failure"),
                    _ => {}
                },
            }
        }
        if !pending.is_empty() {
            self.uncertain.insert("missing tool result".into());
        }
        ensure!(complete, "incomplete agent event stream");
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_not_guessed_from_compound_commands() {
        assert_eq!(
            cat_paths("/bin/bash -lc 'cat schema.sql'").unwrap(),
            ["schema.sql"]
        );
        assert_eq!(cat_paths("cat -- 'a b' second").unwrap(), ["a b", "second"]);
        for text in [
            "cat *.sql",
            "cat a | sort",
            "cat a\ncat b",
            "cat $file",
            "cd src && cat a",
            "python3 script.py",
        ] {
            assert!(cat_paths(text).is_none());
        }
    }

    #[test]
    fn claude_pairs_reads_and_marks_incomplete_calls() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.join("schema.sql"), "first").unwrap();
        let before = versions(&root).unwrap();
        std::fs::write(root.join("columns.txt"), "output").unwrap();
        let read = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","id":"one","input":{"file_path":"schema.sql"}}]}}"#;
        let result =
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"one"}]}}"#;
        let done = r#"{"type":"result","subtype":"success","result":"read"}"#;
        let mut valid = Trace::default();
        valid
            .parse(
                Participant::Claude,
                &root,
                &before,
                &[read, result, done].join("\n"),
            )
            .unwrap();
        assert_eq!(valid.reads, before);
        assert!(valid.writes.contains("columns.txt"));
        assert!(valid.uncertain.is_empty());
        let mut missing = Trace::default();
        missing
            .parse(
                Participant::Claude,
                &root,
                &before,
                &[read, done].join("\n"),
            )
            .unwrap();
        assert!(!missing.uncertain.is_empty());
        assert!(
            Trace::default()
                .parse(Participant::Claude, &root, &before, read)
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
