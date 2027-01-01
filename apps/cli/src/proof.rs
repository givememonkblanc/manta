//! Local observations. No worker prose or file contents enter the review packet.
use super::Turn;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::Read, path::Path, process::Command};

type Stamp = (String, u64, String);
const LIMIT: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Snapshot {
    pub files: Vec<Stamp>,
    head: Option<String>,
    incomplete: bool,
}

fn bytes(root: &Path, name: &str) -> Option<Vec<u8>> {
    let path = root.join(name);
    if path.is_symlink()
        || !path.is_file()
        || !path
            .canonicalize()
            .ok()?
            .starts_with(root.canonicalize().ok()?)
    {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > LIMIT {
        return None;
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= LIMIT).then_some(data)
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

impl Snapshot {
    pub fn capture(root: &Path) -> Self {
        Self::inspect(root).unwrap_or_else(|_| Self {
            incomplete: true,
            ..Default::default()
        })
    }

    fn inspect(root: &Path) -> Result<Self> {
        let git = |args: &[&str]| Command::new("git").current_dir(root).args(args).output();
        let rev = git(&["rev-parse", "--verify", "HEAD"])?;
        let head = rev
            .status
            .success()
            .then(|| String::from_utf8_lossy(&rev.stdout).trim().to_owned());
        let changed = if head.is_some() {
            git(&[
                "diff",
                "--no-renames",
                "--no-ext-diff",
                "--name-only",
                "-z",
                "HEAD",
                "--",
            ])?
        } else {
            git(&["ls-files", "--cached", "-z"])?
        };
        let other = git(&["ls-files", "--others", "--exclude-standard", "-z"])?;
        ensure!(
            changed.status.success() && other.status.success(),
            "cannot inspect changes"
        );
        let mut result = Self {
            head,
            ..Default::default()
        };
        let names = std::str::from_utf8(&changed.stdout)?
            .split_terminator('\0')
            .chain(std::str::from_utf8(&other.stdout)?.split_terminator('\0'))
            .collect::<BTreeSet<_>>();
        result.incomplete = names.len() > 32;
        for name in names.into_iter().take(32) {
            if let Some(data) = bytes(root, name) {
                result
                    .files
                    .push((name.to_owned(), data.len() as u64, hash(&data)));
            } else {
                result.incomplete = true;
            }
        }
        Ok(result)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Boundary {
    pub before: Snapshot,
    pub after: Snapshot,
    pub stopped: bool,
    pub delivered: bool,
}

fn receipts(text: &str) -> BTreeSet<&str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|s| {
            s.strip_prefix("HANDOFF-")
                .is_some_and(|id| id.len() == 8 && id.bytes().all(|c| c.is_ascii_hexdigit()))
        })
        .collect()
}

// An insertion at a handoff boundary can invalidate a whole-file prefix.
// Reconstruct the previous version using the known split and verify both
// original digests. Never infer preservation from lengths alone.
fn insertion(data: &[u8], before: &Stamp, after: &Stamp) -> Option<Value> {
    let split = usize::try_from(before.1).ok()?;
    let length = usize::try_from(after.1).ok()?;
    if split >= length || length >= data.len() || hash(&data[..split]) != before.2 {
        return None;
    }
    let end = split + (data.len() - length);
    let old = [&data[..split], &data[end..]].concat();
    (hash(&old) == after.2).then(|| json!({"start":split,"end_exclusive":end}))
}

fn compare(root: &Path, stamp: &Stamp, before: Option<&Stamp>) -> Value {
    let (path, len, digest) = stamp;
    let current = bytes(root, path);
    let prefix = current
        .as_deref()
        .map(|data| *len <= data.len() as u64 && hash(&data[..*len as usize]) == *digest);
    let gap = current
        .as_deref()
        .zip(before)
        .and_then(|(data, b)| insertion(data, b, stamp));
    json!({"before_dirty_file_bytes_sha256":before.map(|f|(f.1,&f.2)),
        "matches_after_excluding_current_byte_range":gap,"path":path,"bytes":len,"sha256":digest,"matches_current_prefix":prefix,
        "current_bytes":current.as_ref().map(Vec::len),"current_sha256":current.as_deref().map(hash)})
}

pub(super) fn report(root: &Path, turns: &[Turn]) -> Value {
    let workers: Vec<_> = turns.iter().filter(|t| !t.review).collect();
    let mut rows = Vec::new();
    let mut budget: usize = 11500;
    for (i, t) in workers.iter().enumerate().rev().take(6) {
        let mut row = json!({"turn":t.number,"worker":t.engine,"completed":t.succeeded});
        let stamps = if let Some(p) = &t.boundary {
            row["stopped"] = json!(p.stopped);
            row["head_before"] = json!(p.before.head);
            row["head_after"] = json!(p.after.head);
            row["incomplete"] = json!(p.before.incomplete || p.after.incomplete);
            row["receipt_in_reply"] = json!(!receipts(&t.reply).is_empty());
            if let Some(prev) = i
                .checked_sub(1)
                .map(|n| workers[n])
                .filter(|prev| prev.boundary.is_some())
            {
                let sent = prev.reply.chars().take(2000).collect::<String>();
                let ids = receipts(&sent);
                row["prior_report_delivered"] = json!(p.delivered);
                if !ids.is_empty() && p.delivered {
                    row["prior_receipt_echoed"] = json!(ids.is_subset(&receipts(&t.reply)));
                }
            }
            &p.after.files
        } else if !t.interrupted_files.is_empty() {
            row["legacy_interruption"] = json!(true);
            &t.interrupted_files
        } else {
            row["unobserved"] = json!(true);
            rows.push(row);
            continue;
        };
        let mut files = Vec::new();
        for stamp in stamps {
            let before = t
                .boundary
                .as_ref()
                .and_then(|p| p.before.files.iter().find(|f| f.0 == stamp.0));
            let item = compare(root, stamp, before);
            let size = item.to_string().len() + 1;
            if size > budget {
                row["incomplete"] = json!(true);
                break;
            }
            budget -= size;
            files.push(item);
        }
        row["dirty_files_after"] = json!(files);
        rows.push(row);
    }
    rows.reverse();
    json!({"earlier_workers_omitted":workers.len()-rows.len(),"workers":rows})
}

#[derive(Deserialize)]
struct Review {
    decision: String,
    evidence: Value,
}

fn flatten(
    value: &Value,
    prefix: &str,
    depth: usize,
    lines: &mut Vec<String>,
    remaining: &mut usize,
) -> Option<()> {
    if depth > 6 {
        return None;
    }
    match value {
        Value::String(s) if !s.trim().is_empty() => {
            let line = format!("{prefix}{}", s.trim());
            *remaining = remaining.checked_sub(line.len() + usize::from(!lines.is_empty()))?;
            lines.push(line);
        }
        Value::Array(a) if !a.is_empty() => {
            for item in a {
                flatten(item, prefix, depth + 1, lines, remaining)?;
            }
        }
        Value::Object(m) if !m.is_empty() => {
            for (key, item) in m {
                if key.trim().is_empty() || key.chars().any(char::is_control) {
                    return None;
                }
                flatten(
                    item,
                    &format!("{prefix}{}: ", key.trim()),
                    depth + 1,
                    lines,
                    remaining,
                )?;
            }
        }
        _ => return None,
    }
    Some(())
}

pub(super) fn normalize(raw: &str) -> Option<Value> {
    let raw = raw.trim();
    let body = raw
        .strip_prefix("```json")
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(raw);
    if body.len() > 48000 {
        return None;
    }
    let review: Review = serde_json::from_str(body.trim()).ok()?;
    let decision = review.decision.trim();
    if !matches!(decision, "pass" | "revise" | "blocked") {
        return None;
    }
    let mut evidence = Vec::new();
    flatten(&review.evidence, "", 0, &mut evidence, &mut 6000)?;
    Some(json!({"decision":decision,"evidence":evidence}))
}

// Only run project code when explicitly selected by the caller.
pub(super) fn node_test(root: &Path) -> Result<Value> {
    let out = Command::new("node")
        .args(["--test", "--test-reporter=tap"])
        .current_dir(root)
        .output()?;
    let report = String::from_utf8_lossy(&out.stdout);
    let count = |key: &str| {
        report
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix(key)?.trim().parse::<u64>().ok())
    };
    let pass = count("# pass ");
    let fail = count("# fail ");
    Ok(
        json!({"command":"node --test","exit":out.status.code(),"pass":pass,"fail":fail,
       "ok":out.status.success() && pass.is_some_and(|n|n>0) && fail==Some(0) && count("# cancelled ")==Some(0)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_both_sides_of_an_insertion() {
        let first = ("f".into(), 3, hash(b"abc"));
        let second = ("f".into(), 6, hash(b"abcdef"));
        assert_eq!(
            insertion(b"abc!!def", &first, &second),
            Some(json!({"start":3,"end_exclusive":5}))
        );
        for data in [b"abc!!deg".as_slice(), b"xbc!!def", b"abc", b"abcdef"] {
            assert!(insertion(data, &first, &second).is_none());
        }
    }

    #[test]
    fn structured_evidence() {
        let raw = r#"{"decision":"pass","evidence":{"files":["tasks.cjs"],"checks":{"prefix":"preserved"}}}"#;
        let v = normalize(&format!("```json\n{raw}\n```")).unwrap();
        assert_eq!(
            v["evidence"],
            json!(["checks: prefix: preserved", "files: tasks.cjs"])
        );
        for decision in ["revise", "blocked"] {
            assert_eq!(
                normalize(&raw.replace("pass", decision)).unwrap()["decision"],
                decision
            );
        }
        for data in [
            "{}",
            "[]",
            "null",
            r#"["ok",false]"#,
            r#"{"empty":" "}"#,
            r#"{"":"ok"}"#,
        ] {
            assert!(normalize(&format!(r#"{{"decision":"pass","evidence":{data}}}"#)).is_none());
        }
        assert!(normalize(&raw.replace("preserved", &"a".repeat(6001))).is_none());
        assert!(normalize(&format!("extra {raw}")).is_none());
        assert!(normalize(&raw.replace("pass", "maybe")).is_none());
        assert!(normalize(r#"{"decision":"blocked","decision":"pass","evidence":"ok"}"#).is_none());
    }
}
