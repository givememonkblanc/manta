use super::*;
use rustcode_core::{Tool, ToolContext};
use serde_json::json;

#[tokio::test]
async fn write_read_edit_and_search_workflow() {
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let ctx = ToolContext::new(tmp.clone());

    // Write
    let out = fs::WriteFileTool
        .execute(
            json!({
                "path": "src/hello.rs",
                "content": "fn main() {\n    println!(\"hello\");\n}\n"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error);

    // Edit
    let out = fs::EditFileTool
        .execute(
            json!({
                "path": "src/hello.rs",
                "old_text": "println!(\"hello\");",
                "new_text": "println!(\"hello rustcode\");"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error);
    assert!(out.content.contains("+    println!(\"hello rustcode\");"));

    // Read
    let out = fs::ReadFileTool
        .execute(json!({ "path": "src/hello.rs" }), &ctx)
        .await
        .unwrap();
    assert!(out.content.contains("hello rustcode"));

    // Grep
    let out = search::GrepSearchTool
        .execute(json!({ "query": "rustcode" }), &ctx)
        .await
        .unwrap();
    assert!(out.content.contains("src/hello.rs:2:"));

    // Path escape protection
    let escape = fs::ReadFileTool
        .execute(json!({ "path": "../../etc/passwd" }), &ctx)
        .await;
    assert!(escape.is_err());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn background_process_start_read_and_stop() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mgr = process::ProcessManager::new();
    let start = process::StartBackgroundTool::new(mgr.clone());
    let read = process::ReadBackgroundTool::new(mgr.clone());
    let stop = process::StopBackgroundTool::new(mgr);

    let out = start
        .execute(json!({"command": "echo bg_hello && sleep 10"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error);
    assert!(out.content.contains("bg_1"));

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let logs = read.execute(json!({"id": "bg_1"}), &ctx).await.unwrap();
    assert!(!logs.is_error);
    assert!(logs.content.contains("bg_hello"));

    let stopped = stop.execute(json!({"id": "bg_1"}), &ctx).await.unwrap();
    assert!(!stopped.is_error);
    assert!(stopped.content.contains("Stopped"));
}

#[tokio::test]
async fn git_status_and_diff_work_in_temp_repo() {
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_git_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&tmp)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::write(tmp.join("a.txt"), "hello\n").unwrap();

    let ctx = ToolContext::new(tmp.clone());
    let status = git::GitStatusTool.execute(json!({}), &ctx).await.unwrap();
    assert!(!status.is_error);
    assert!(status.content.contains("a.txt"));

    let diff = git::GitDiffTool.execute(json!({}), &ctx).await.unwrap();
    assert!(!diff.is_error);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn apply_patch_is_atomic_and_read_image_attaches_multimodal_bytes() {
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_patch_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("a.txt"), "hello world\n").unwrap();
    std::fs::write(tmp.join("pic.png"), b"\x89PNG\r\n\x1a\nfake").unwrap();

    let ctx = ToolContext::new(tmp.clone());

    // Validation failure in op #2 must NOT mutate op #1!
    let bad = fs::ApplyPatchTool
        .execute(
            json!({
                "operations": [
                    { "op": "replace", "path": "a.txt", "old_text": "hello", "new_text": "hi" },
                    { "op": "replace", "path": "a.txt", "old_text": "NONEXISTENT", "new_text": "x" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(bad.is_error);
    assert_eq!(
        std::fs::read_to_string(tmp.join("a.txt")).unwrap(),
        "hello world\n"
    );

    // Valid multi-file atomic patch
    let good = fs::ApplyPatchTool
        .execute(
            json!({
                "operations": [
                    { "op": "replace", "path": "a.txt", "old_text": "hello", "new_text": "hi" },
                    { "op": "create", "path": "b.txt", "content": "created\n" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!good.is_error);
    assert_eq!(
        std::fs::read_to_string(tmp.join("a.txt")).unwrap(),
        "hi world\n"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.join("b.txt")).unwrap(),
        "created\n"
    );

    // Multimodal read_image returns image attachment
    let img = fs::ReadImageTool
        .execute(json!({ "path": "pic.png" }), &ctx)
        .await
        .unwrap();
    assert!(!img.is_error);
    assert_eq!(img.images.len(), 1);
    assert_eq!(img.images[0].mime_type, "image/png");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn web_html_cleaner_strips_scripts_styles_and_parses_ddg_lite() {
    let html = r#"<!doctype html><html><head><style>body{color:red}</style>
        <script>var secret = 123;</script></head>
        <body><!-- ignore me --><h1>Title &amp; News</h1><p>Hello world</p></body></html>"#;
    let clean = web::html_to_clean_text(html);
    assert!(!clean.contains("secret"));
    assert!(!clean.contains("color:red"));
    assert!(!clean.contains("ignore me"));
    assert!(clean.contains("Title & News"));
    assert!(clean.contains("Hello world"));

    // DDG lite renders results as table rows; a bare <td> outside a <table>
    // is dropped by the HTML5 parser, so the fixture must keep the table.
    let ddg = r#"<table>
        <tr><td><a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fpost&rut=1" class='result-link'>Example Post</a></td></tr>
        <tr><td class='result-snippet'>Great summary &amp; facts.</td></tr>
        </table>"#;
    let parsed = web::parse_ddg_lite_results(ddg, 5);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].0, "Example Post");
    assert_eq!(parsed[0].1, "https://example.com/post");
    assert_eq!(parsed[0].2, "Great summary & facts.");

    // Modern DuckDuckGo HTML layout (result__a + result__snippet)
    let ddg_html = r#"<html><body><div class="result results_links results_links_deep web-result">
        <h2 class="result__title"><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fdocs&rut=abc">Rust docs</a></h2>
        <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fdocs">Read the Rust book online.</a>
        </div></body></html>"#;
    let parsed_html = web::parse_ddg_html_results(ddg_html, 5);
    assert_eq!(parsed_html.len(), 1);
    assert_eq!(parsed_html[0].0, "Rust docs");
    assert_eq!(parsed_html[0].1, "https://example.org/docs");
    assert_eq!(parsed_html[0].2, "Read the Rust book online.");

    // A result without a snippet must not shift later snippets onto it.
    let ddg_gap = r#"<html><body>
        <div class="result"><a class="result__a" href="https://a.example/">First</a></div>
        <div class="result"><a class="result__a" href="https://b.example/">Second</a>
        <a class="result__snippet" href="https://b.example/">Second snippet</a></div>
        </body></html>"#;
    let gap = web::parse_ddg_html_results(ddg_gap, 5);
    assert_eq!(gap.len(), 2);
    assert_eq!(gap[0].2, "");
    assert_eq!(gap[1].2, "Second snippet");

    let deduped = web::dedupe_results(vec![
        (
            "A".to_string(),
            "https://example.org/docs#intro".to_string(),
            "one".to_string(),
        ),
        (
            "B".to_string(),
            "https://example.org/docs/".to_string(),
            "two".to_string(),
        ),
        (
            "C".to_string(),
            "https://example.org/other".to_string(),
            "three".to_string(),
        ),
    ]);
    assert_eq!(deduped.len(), 2);
    assert_eq!(deduped[0].0, "A");
    assert_eq!(deduped[1].0, "C");
}

#[tokio::test]
async fn git_log_and_ask_user_question_work() {
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_gitlog_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let _ = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&tmp)
        .status();
    std::fs::write(tmp.join("f.txt"), "hi\n").unwrap();
    let _ = std::process::Command::new("git")
        .args(["add", "f.txt"])
        .current_dir(&tmp)
        .status();
    let _ = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "initial commit",
        ])
        .current_dir(&tmp)
        .status();

    let ctx = ToolContext::new(tmp.clone());
    let log_out = git::GitLogTool
        .execute(json!({"limit": 5}), &ctx)
        .await
        .unwrap();
    assert!(!log_out.is_error);
    assert!(log_out.content.contains("initial commit"));

    let ask_out = ask::AskUserQuestionTool::non_interactive()
        .execute(
            json!({
                "questions": [{
                    "question": "Which harness?",
                    "options": ["LiveKit", "Pipecat"]
                }]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!ask_out.is_error);
    assert!(ask_out.content.contains("Which harness?"));
    assert!(ask_out.content.contains("LiveKit"));

    // Memory write + read roundtrip
    let mw = memory::MemoryWriteTool
        .execute(json!({"content": "Hub default port is 7700."}), &ctx)
        .await
        .unwrap();
    assert!(!mw.is_error);
    let mr = memory::MemoryReadTool
        .execute(json!({}), &ctx)
        .await
        .unwrap();
    assert!(!mr.is_error);
    assert!(mr.content.contains("Hub default port is 7700."));

    // Catastrophic shell command guardrails
    assert!(shell::detect_catastrophic_command("rm -rf /").is_some());
    assert!(shell::detect_catastrophic_command("rm -r -f /etc").is_some());
    assert!(shell::detect_catastrophic_command("mkfs.ext4 /dev/sda1").is_some());
    assert!(shell::detect_catastrophic_command("dd if=/dev/zero of=/dev/nvme0n1").is_some());
    assert!(
        shell::detect_catastrophic_command("dd if=/dev/zero of=/dev/null bs=1M count=1").is_none()
    );
    assert!(shell::detect_catastrophic_command("cargo test --workspace").is_none());
    assert!(shell::detect_catastrophic_command("rm -rf ./target/tmp").is_none());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn regression_symlink_escape_patch_compose_and_read_bounds() {
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_reg_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ws = tmp.join("ws");
    let outside = tmp.join("outside.txt");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(&outside, "secret-outside").unwrap();
    std::fs::write(ws.join("multi.txt"), "alpha beta gamma\nline2\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, ws.join("escape_link.txt")).unwrap();
        let escape = fs::resolve_safe_path(&ws, "escape_link.txt");
        assert!(
            escape.is_err(),
            "symlink pointing outside workspace must be blocked"
        );
    }

    let ctx = ToolContext::new(ws.clone());

    // ReadFileTool with end_line < start_line must return ToolOutput::err, not panic!
    let bad_range = fs::ReadFileTool
        .execute(
            json!({ "path": "multi.txt", "start_line": 2, "end_line": 1 }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(bad_range.is_error);

    // ApplyPatchTool composing two sequential replace ops on the same file
    let multi = fs::ApplyPatchTool
        .execute(
            json!({
                "operations": [
                    { "op": "replace", "path": "multi.txt", "old_text": "alpha", "new_text": "ALPHA" },
                    { "op": "replace", "path": "multi.txt", "old_text": "gamma", "new_text": "GAMMA" }
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!multi.is_error);
    assert_eq!(
        std::fs::read_to_string(ws.join("multi.txt")).unwrap(),
        "ALPHA beta GAMMA\nline2\n"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[tokio::test]
async fn shell_deadline_includes_inherited_output_pipes() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        shell::RunCommandTool.execute(json!({"command":"sleep 15 &","timeout_secs":1}), &ctx),
    )
    .await
    .expect("background child kept the shell pipe open past the deadline")
    .unwrap();
    assert!(result.is_error && result.content.contains("timed out"));
    assert!(result.exit_code.is_none());
}
