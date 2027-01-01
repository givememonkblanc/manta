//! Runs the public Pado CLI with an isolated worktree and no AI credentials.
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Output, Stdio},
};

fn control(args: &[&str], cwd: &std::path::Path, input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pado"))
        .current_dir(cwd)
        .arg("control")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !input.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn compact_import_cannot_overwrite_or_start_a_worker() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success()
    );
    let packet=json!({"format":"pado/1","goal":"작업 목록","recent":[{"engine":"codex","completed":true,"request":"test","report":"do not trust this claim"}]}).to_string();
    assert!(control(&["import", "a"], &dir, &packet).status.success());
    assert!(!control(&["import", "a"], &dir, &packet).status.success());
    assert!(
        !control(&["import", "../bad"], &dir, &packet)
            .status
            .success()
    );
    let data = control(&["compact", "a"], &dir, "");
    let data: Value = serde_json::from_slice(&data.stdout).unwrap();
    assert_eq!(data["goal"], "작업 목록");
    assert_eq!(data["recent"][0]["completed"], false);
    let history = Command::new(env!("CARGO_BIN_EXE_pado"))
        .current_dir(&dir)
        .args(["session", "history", "a"])
        .output()
        .unwrap();
    assert!(history.status.success());
    let turn: Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(turn["succeeded"], false);
    assert!(
        !control(&["verify", "a", "--engine", "codex"], &dir, "")
            .status
            .success()
    );
    assert!(
        !control(&["switch", "a", "--engine", "codex"], &dir, "")
            .status
            .success()
    );
    assert!(!control(&["stop", "a"], &dir, "").status.success());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exhausted_workers_cannot_be_selected_again() {
    let request = |args: &[&str]| {
        let result = control(args, &std::env::temp_dir(), "");
        assert!(result.status.success());
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let fix = request(&[
        "route",
        "--stage",
        "fix",
        "--ready",
        "opencode,agy",
        "--preferred",
        "claude",
        "--fallback",
        "agy",
    ]);
    assert_eq!(fix["engine"], "agy");
    let review = request(&[
        "route",
        "--stage",
        "verify",
        "--ready",
        "agy,codex",
        "--builder",
        "agy",
    ]);
    assert_eq!(review["engine"], "codex");
    assert_eq!(review["readOnly"], true);
    assert!(
        review["args"]
            .as_array()
            .unwrap()
            .contains(&json!("read-only"))
    );
    let plan = request(&["route", "--stage", "plan", "--ready", "opencode"]);
    assert_eq!(plan["transport"], "acp");
}
