//! Explicit opt-in (`MANTA_TRAJECTORY_FILE`) redacted trajectory recorder for the data flywheel.
//!
//! Keeps Reef (`reef-outbox`) strictly metadata-only while allowing operators who explicitly set
//! `MANTA_TRAJECTORY_FILE=/path/to/trajectories.jsonl` to capture redacted prompt/completion/tool
//! turns that `manta-train` (`manta_train.flywheel`) can curate into SFT/LoRA datasets.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

const MAX_TEXT_CHARS: usize = 32_000;

/// Redacts common API keys, bearer tokens, and email addresses before anything touches disk.
pub fn redact_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if rest.starts_with("-----BEGIN ") && rest.contains("PRIVATE KEY-----") {
            if let Some(end_idx) = rest.find("PRIVATE KEY-----") {
                let tail_start = end_idx + "PRIVATE KEY-----".len();
                if let Some(end_block) = rest[tail_start..].find("PRIVATE KEY-----") {
                    out.push_str("[REDACTED_PRIVATE_KEY]");
                    rest = &rest[tail_start + end_block + "PRIVATE KEY-----".len()..];
                    continue;
                }
            }
            out.push_str("[REDACTED_PRIVATE_KEY]");
            break;
        }
        if let Some(after) = strip_prefix_ci(rest, "bearer ") {
            let tok_len = after
                .bytes()
                .take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b',' | b'}'))
                .count();
            if tok_len >= 12 {
                out.push_str("Bearer [REDACTED]");
                rest = &after[tok_len..];
                continue;
            }
        }
        if let Some(len) = match_secret_token(rest) {
            out.push_str("[REDACTED]");
            rest = &rest[len..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    redact_emails(&out)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    if s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn match_secret_token(s: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-or-",
        "sk_live_",
        "rk_live_",
        "rmk_",
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "hf_",
        "eyJ",
        "AIza",
        "xoxb-",
        "xoxp-",
        "AKIA",
    ];
    for prefix in PREFIXES {
        if let Some(after) = s.strip_prefix(prefix) {
            let tail = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                .count();
            if tail >= 12 {
                return Some(prefix.len() + tail);
            }
        }
    }
    None
}

fn redact_emails(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        let is_sep = ch.is_whitespace()
            || matches!(ch, '"' | '\'' | ':' | '=' | ',' | ';' | '<' | '>' | '(' | ')' | '{' | '}' | '[' | ']');
        if is_sep {
            if start < idx {
                let tok = &s[start..idx];
                if looks_like_email(tok) {
                    out.push_str("[REDACTED_EMAIL]");
                } else {
                    out.push_str(tok);
                }
            }
            out.push(ch);
            start = idx + ch.len_utf8();
        }
    }
    if start < s.len() {
        let tok = &s[start..];
        if looks_like_email(tok) {
            out.push_str("[REDACTED_EMAIL]");
        } else {
            out.push_str(tok);
        }
    }
    out
}

fn looks_like_email(tok: &str) -> bool {
    let clean = tok.trim_matches(|c: char| matches!(c, '<' | '>' | '"' | '\'' | ',' | '.' | ';' | '(' | ')'));
    let Some((user, dom)) = clean.split_once('@') else {
        return false;
    };
    !user.is_empty()
        && dom.contains('.')
        && !dom.starts_with('.')
        && !dom.ends_with('.')
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
        && dom.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn clamp_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

pub struct TrajectoryRecord<'a> {
    pub trace: &'a str,
    pub backend: &'a str,
    pub client: &'a str,
    pub model: &'a str,
    pub status: &'a str,
    pub verified: bool,
    pub prompt: &'a str,
    pub completion: &'a str,
    pub tools: &'a [String],
    pub ms: u128,
}

/// Appends one redacted JSONL trajectory row to `path` (0600 on Unix).
pub fn append_record(path: &Path, rec: &TrajectoryRecord<'_>) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let row = json!({
        "version": 1,
        "trace": rec.trace,
        "at": at,
        "backend": rec.backend,
        "client": rec.client,
        "model": rec.model,
        "status": rec.status,
        "verified": rec.verified,
        "ms": rec.ms,
        "tools": rec.tools,
        "prompt": clamp_chars(&redact_secrets(rec.prompt), MAX_TEXT_CHARS),
        "completion": clamp_chars(&redact_secrets(rec.completion), MAX_TEXT_CHARS),
    });
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    writeln!(file, "{}", row)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys_bearer_and_emails() {
        let raw = "Use sk-proj-abcdefghijklmnop1234 and ghp_1234567890abcdef1234 with Bearer secret_token_1234567890 for alice@example.com";
        let clean = redact_secrets(raw);
        assert!(!clean.contains("sk-proj-"));
        assert!(!clean.contains("ghp_"));
        assert!(!clean.contains("secret_token_"));
        assert!(!clean.contains("alice@example.com"));
        assert!(clean.contains("[REDACTED]"));
        assert!(clean.contains("[REDACTED_EMAIL]"));
    }

    #[test]
    fn appends_redacted_jsonl_record() {
        let path = std::env::temp_dir().join(format!("manta_traj_{}.jsonl", uuid::Uuid::new_v4().simple()));
        append_record(
            &path,
            &TrajectoryRecord {
                trace: "11111111-1111-4111-8111-111111111111",
                backend: "native",
                client: "ide",
                model: "manta-route",
                status: "ok",
                verified: true,
                prompt: "Fix bug using sk-1234567890abcdef",
                completion: "Fixed cleanly.",
                tools: &["read_file".to_string(), "edit_file".to_string()],
                ms: 420,
            },
        )
        .unwrap();
        let line = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed["trace"], "11111111-1111-4111-8111-111111111111");
        assert_eq!(parsed["verified"], true);
        assert_eq!(parsed["prompt"], "Fix bug using [REDACTED]");
        assert_eq!(parsed["completion"], "Fixed cleanly.");
        let _ = std::fs::remove_file(&path);
    }
}
