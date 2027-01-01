#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn automatic_dependencies_skip_only_matching_successful_analyses() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&root).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    fs::write(root.join("schema.sql"), "one").unwrap();
    let agent = root.join("codex");
    fs::write(&agent, r#"#!/bin/sh
cat >/dev/null
echo called >> .git/calls
echo '{"type":"item.started","item":{"type":"command_execution","id":"cmd"}}'
echo '{"type":"item.completed","item":{"type":"command_execution","id":"cmd","command":"cat schema.sql","status":"completed","exit_code":0}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"analysis"}}'
echo '{"type":"turn.completed"}'
"#).unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |id: &str, request: &str| {
        Command::new(env!("CARGO_BIN_EXE_pado"))
            .current_dir(&root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .args([
                "session",
                "turn",
                id,
                "--engine",
                "codex",
                "--publish",
                "schema",
                "--if-changed",
                request,
            ])
            .output()
            .unwrap()
    };
    let calls = || {
        fs::read_to_string(root.join(".git/calls"))
            .unwrap()
            .lines()
            .count()
    };
    let first = run("one", "analyze");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    fs::write(root.join("unrelated"), "ignore").unwrap();
    let cached = run("two", "analyze");
    assert!(cached.status.success());
    assert_eq!(cached.stdout, first.stdout);
    assert_eq!(calls(), 1);
    fs::write(root.join("schema.sql"), "two").unwrap();
    assert!(run("three", "analyze").status.success());
    assert_eq!(calls(), 2);
    assert!(run("four", "different request").status.success());
    assert_eq!(calls(), 3);
    fs::write(&agent,r#"#!/bin/sh
cat >/dev/null
echo '{"type":"item.completed","item":{"type":"command_execution","id":"failed","command":"cat schema.sql","status":"failed","exit_code":1}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"unable to read"}}'
echo '{"type":"turn.completed"}'
"#).unwrap();
    assert!(!run("five", "other").status.success());
    let db = rusqlite::Connection::open(root.join(".git/pado-sessions/artifacts.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM revisions", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
    drop(db);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn artifact_reuse_checks_the_dependency_chain() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&root).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    let agent = root.join("claude");
    fs::write(&agent, "#!/bin/sh\ncat > received\nif [ -n \"$CHANGE\" ]; then echo changed > schema.sql; fi\necho shared-body\n").unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o700)).unwrap();
    let execute = |args: &[&str], change: bool| {
        Command::new(env!("CARGO_BIN_EXE_pado"))
            .current_dir(&root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("CHANGE", if change { "1" } else { "" })
            .arg("session")
            .args(args)
            .output()
            .unwrap()
    };
    let publish = |name: &str, flag: &str, input: &str| {
        let result = execute(
            &[
                "turn",
                name,
                "--engine",
                "claude",
                "--publish",
                name,
                flag,
                input,
                "analyze",
            ],
            false,
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    let status = || {
        let result = execute(&["artifacts"], false);
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    };
    fs::write(root.join("schema.sql"), "before").unwrap();
    fs::write(root.join("api.txt"), "independent").unwrap();
    publish("schema", "--input", "schema.sql");
    publish("api", "--input", "api.txt");
    publish("design", "--use-artifact", "schema");
    publish("test", "--use-artifact", "design");
    assert!(
        fs::read_to_string(root.join("received"))
            .unwrap()
            .contains("shared-body")
    );
    assert_eq!(status().matches("unchanged").count(), 4);
    let db = rusqlite::Connection::open(root.join(".git/pado-sessions/artifacts.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM objects", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(
        !execute(
            &[
                "turn",
                "cycle",
                "--engine",
                "claude",
                "--publish",
                "schema",
                "--use-artifact",
                "test",
                "analyze"
            ],
            false
        )
        .status
        .success()
    );
    fs::remove_file(root.join("received")).unwrap();
    fs::write(root.join("schema.sql"), "after").unwrap();
    let changed = status();
    assert!(changed.contains("schema\t1\tstale"));
    assert!(changed.contains("api\t2\tunchanged"));
    assert_eq!(changed.matches("\treview\t").count(), 2);
    assert!(
        !execute(
            &[
                "turn",
                "other",
                "--engine",
                "claude",
                "--use-artifact",
                "test",
                "read"
            ],
            false
        )
        .status
        .success()
    );
    assert!(!root.join("received").exists());
    publish("schema", "--input", "schema.sql");
    assert_eq!(status().matches("\treview\t").count(), 2);
    assert!(
        !execute(
            &[
                "turn",
                "race",
                "--engine",
                "claude",
                "--publish",
                "race",
                "--input",
                "schema.sql",
                "read"
            ],
            true
        )
        .status
        .success()
    );
    assert!(!status().contains("race"));
    fs::remove_file(root.join("api.txt")).unwrap();
    assert!(status().contains("api\t2\tstale"));
    drop(db);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_session_round_trip() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&root).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    for name in ["claude", "codex"] {
        let file = root.join(name);
        fs::write(
            &file,
            "#!/bin/sh\ncat > received\nif [ -n \"$FAIL\" ]; then exit 1; fi\necho response\n",
        )
        .unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let session = |args: &[&str], fail: bool| {
        Command::new(env!("CARGO_BIN_EXE_pado"))
            .current_dir(&root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("FAIL", if fail { "1" } else { "" })
            .arg("session")
            .args(args)
            .output()
            .unwrap()
    };
    let first = ["turn", "demo", "--engine", "claude", "remember 47"];
    assert!(session(&first, false).status.success());
    assert!(
        !session(&["turn", "demo", "--engine", "codex", "retry"], true)
            .status
            .success()
    );
    let input = || fs::read_to_string(root.join("received")).unwrap();
    assert!(input().contains("remember 47"));
    let multiline = "first line\nsecond line\n";
    fs::write(root.join("message"), multiline).unwrap();
    let piped = Command::new(env!("CARGO_BIN_EXE_pado"))
        .current_dir(&root)
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env_remove("FAIL")
        .stdin(fs::File::open(root.join("message")).unwrap())
        .args(["session", "turn", "piped", "--engine", "claude", "-"])
        .output()
        .unwrap();
    assert!(piped.status.success());
    assert!(input().ends_with(multiline));
    assert!(
        session(&["turn", "demo", "--engine", "claude", "resume"], false)
            .status
            .success()
    );
    // The worker receives a compact packet, not the raw history records.
    let packet: serde_json::Value = serde_json::from_str(input().lines().nth(1).unwrap()).unwrap();
    assert_eq!(packet["format"], "pado/1");
    assert_eq!(packet["goal"], "remember 47");
    assert_eq!(packet["recent"][0]["completed"], true);
    assert_eq!(packet["recent"][1]["engine"], "codex");
    assert_eq!(packet["recent"][1]["request"], "retry");
    assert_eq!(packet["recent"][1]["completed"], false);
    let failed = session(&["history", "demo", "--after", "1"], false);
    let mut turns =
        serde_json::Deserializer::from_slice(&failed.stdout).into_iter::<serde_json::Value>();
    let retry = turns.next().unwrap().unwrap();
    assert_eq!(retry["request"], "retry");
    assert_eq!(retry["succeeded"], false);
    let result = session(&["history", "demo", "--after", "2"], false);
    let last: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(last["number"], 3);
    assert_eq!(last["request"], "resume");
    assert!(
        session(&["turn", "other", "--engine", "codex", "start"], false)
            .status
            .success()
    );
    assert!(!input().contains("remember 47"));
    assert!(!session(&["history", "../bad"], false).status.success());
    let lock = fs::File::open(root.join(".git/pado-sessions/demo.jsonl")).unwrap();
    lock.try_lock().unwrap();
    assert!(!session(&first, false).status.success());
    fs::remove_dir_all(root).unwrap();
}
