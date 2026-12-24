pub mod app;
pub mod input;
pub mod keymap;
pub mod markdown;
pub mod runner;
pub mod widgets;

pub use app::{
    ApiKeyPrompt, AuthModal, ChatEntry, ModelPicker, ModelPickerAction, ModelPickerItem,
    PendingApproval, PendingQuestion, SessionPicker, SessionPickerItem, ToolRunStatus, TuiApp,
    TuiApprovalHandler, TuiMeta, TuiPrompter, extract_first_url,
};
pub use input::{CompletionItem, InputBuffer, compute_completions, scan_workspace_files};
pub use runner::{UiAction, UiUpdate, run_tui};

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use rustcode_core::{AgentEvent, AgentMode, TokenUsage, ToolCall, ToolResult};
    use serde_json::json;

    use super::*;

    #[test]
    fn tui_renders_chat_sidebar_completions_and_modal_cleanly() {
        let meta = TuiMeta {
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            session_id: "a1b2c3d4".into(),
            workspace: "/workspace".into(),
            git_branch: Some("main".into()),
            mode: AgentMode::Build,
            auto_approve: false,
            context_window: 200_000,
        };
        let files = vec!["Cargo.toml".into(), "crates/core/src/agent.rs".into()];
        let mut app = TuiApp::new(meta, files);
        app.custom_commands = vec!["review".into()];
        app.estimated_cost_usd = Some(0.0123);

        // Verify custom command completion works and `/` lists all commands without blocking Enter
        app.input.insert_str("/");
        app.refresh_completions();
        assert!(app.completions.len() >= 18);
        assert!(app.completions.iter().all(|c| !c.insert.ends_with(' ')));
        app.input.clear();

        app.input.insert_str("/rev");
        app.refresh_completions();
        assert_eq!(app.completions.len(), 1);
        assert_eq!(app.completions[0].label, "/review");
        app.input.clear();

        app.push_user_message("Explain @Cargo.toml".into());
        app.apply_agent_event(AgentEvent::ToolCallStarted {
            call: ToolCall {
                id: "1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "Cargo.toml"}),
            },
            preview: None,
        });
        app.apply_agent_event(AgentEvent::ToolCallFinished {
            result: ToolResult {
                tool_call_id: "1".into(),
                tool_name: "read_file".into(),
                output: "[workspace]\nmembers = [...]".into(),
                is_error: false,
                exit_code: None,
                images: vec![],
            },
        });
        app.apply_agent_event(AgentEvent::TextDelta(
            "# Summary\n- Uses `Cargo.toml`\n```rust\nfn main() {}\n```".into(),
        ));
        app.apply_agent_event(AgentEvent::AssistantMessageEnd {
            has_tool_calls: false,
            usage: TokenUsage {
                input_tokens: 120,
                output_tokens: 45,
                cache_read_tokens: 80,
                cache_creation_tokens: 0,
            },
        });

        // Trigger @file autocomplete
        app.input.insert_str("check @agent");
        app.refresh_completions();
        assert_eq!(app.completions.len(), 1);
        assert_eq!(app.completions[0].label, "@crates/core/src/agent.rs");

        // Render to a virtual 120x36 terminal buffer
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();

        let buf = terminal.backend().buffer();
        let screen_text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(screen_text.contains("manta"));
        assert!(screen_text.contains("BUILD"));
        assert!(screen_text.contains("claude-sonnet-4"));
        assert!(screen_text.contains("read_file"));
        assert!(screen_text.contains("ms)"));
        assert!(screen_text.contains("Summary"));

        // Verify Session Picker overlay renders cleanly
        app.session_picker = Some(SessionPicker {
            items: vec![SessionPickerItem {
                id: "a1b2c3d4".into(),
                title: "Previous refactor".into(),
                message_count: 12,
                is_current: true,
                updated_at_epoch_secs: 0,
                workspace: "/workspace".into(),
            }],
            selected: 0,
            filter: String::new(),
            all_workspaces: false,
        });
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let picker_screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(picker_screen.contains("Sessions"));
        assert!(picker_screen.contains("Previous refactor"));

        // Verify Model Picker overlay renders cleanly
        app.session_picker = None;
        app.model_picker = Some(ModelPicker {
            items: vec![ModelPickerItem {
                id: "gpt-4.1".into(),
                group: "OpenAI API".into(),
                detail: "1000k ctx".into(),
                is_current: true,
                action: ModelPickerAction::SelectNative {
                    provider: "openai".into(),
                    model: "gpt-4.1".into(),
                },
            }],
            selected: 0,
            filter: String::new(),
            active_tab: 0,
        });
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let model_screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(model_screen.contains("Models"));
        assert!(model_screen.contains("gpt-4.1"));

        // Verify in-TUI Auth Modal renders cleanly
        app.model_picker = None;
        app.auth_modal = Some(AuthModal {
            backend: "agy".into(),
            command: "agy login".into(),
            lines: vec!["Open https://accounts.google.com/o/oauth2".into()],
            input: String::new(),
            detected_url: Some("https://accounts.google.com/o/oauth2".into()),
            status_hint: None,
        });
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let auth_screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(auth_screen.contains("Sign in"));
        assert!(auth_screen.contains("accounts.google.com"));
        assert!(auth_screen.contains("Ctrl+O"));
        assert!(auth_screen.contains("Ctrl+Y"));

        // Long OAuth URL must be extracted intact and collapsed in the modal so box borders never corrupt it.
        let long_oauth = "https://accounts.google.com/o/oauth2/v2/auth?client_id=884354919052-36trc1jjb3tguiac32ov6cod2.apps.googleusercontent.com&response_type=code&scope=openid";
        assert_eq!(
            extract_first_url(&format!("Please open ({long_oauth}).")).as_deref(),
            Some(long_oauth)
        );
        app.auth_modal = Some(AuthModal {
            backend: "agy".into(),
            command: "agy login".into(),
            lines: vec![format!("Open {long_oauth}")],
            input: String::new(),
            detected_url: Some(long_oauth.into()),
            status_hint: Some("✓ URL 클립보드 자동 복사됨".into()),
        });
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let long_screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(long_screen.contains("accounts.google.com sign-in link ready"));
        assert!(!long_screen.contains("response_type=code"));

        // Verify drag selection extracts text cleanly (including Korean wide chars) without sidebar bleed
        app.auth_modal = None;
        app.input.clear();
        app.completions.clear();
        app.push_user_message("한글 드래그 복사 테스트".into());
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let target_row = (0..36u16)
            .find(|&y| {
                let row = widgets::extract_selection_text(
                    buf,
                    &app,
                    &app::TextSelection {
                        start: (0, y),
                        end: (80, y),
                        dragging: false,
                    },
                );
                row.contains("한글 드래그 복사 테스트")
            })
            .expect("korean message rendered");
        let sel = app::TextSelection {
            start: (0, target_row),
            end: (119, target_row),
            dragging: false,
        };
        let extracted = widgets::extract_selection_text(buf, &app, &sel);
        assert!(extracted.contains("한글 드래그 복사 테스트"));
        assert!(!extracted.contains("Session"));
        assert!(!extracted.contains('│'));

        // Multi-line drag all the way down across the chat pane must stay inside inner borders
        let multi = app::TextSelection {
            start: (1, 2),
            end: (119, 34),
            dragging: false,
        };
        let multi_text = widgets::extract_selection_text(buf, &app, &multi);
        assert!(multi_text.contains("한글 드래그 복사 테스트"));
        assert!(!multi_text.contains("Conversation"));
        assert!(!multi_text.lines().any(|l| l.ends_with('│')));
        assert!(!multi_text.contains("Session"));
        assert!(!multi_text.contains("Prompt"));

        // Verify chat block selection mode (highlight, per-entry expand, code block extraction)
        app.entries.push(ChatEntry::Assistant(
            "Here is code:\n```rust\nfn main() {}\n```".into(),
        ));
        let last_idx = app.entries.len() - 1;
        app.selected_entry = Some(last_idx);
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let sel_screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(sel_screen.contains("SELECT"));
        assert!(sel_screen.contains("▌"));
        let (code, cnt) = app.entry_code_blocks_text(last_idx).unwrap();
        assert_eq!(cnt, 1);
        assert_eq!(code, "fn main() {}");
    }

    #[tokio::test]
    async fn tui_approval_modal_renders_and_resolves_decision() {
        use rustcode_core::{ApprovalDecision, ApprovalHandler, RiskLevel};
        use tokio::sync::mpsc;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let handler = TuiApprovalHandler::new(tx);

        let call = ToolCall {
            id: "e1".into(),
            name: "edit_file".into(),
            arguments: json!({"path": "src/main.rs"}),
        };
        let req_task = tokio::spawn(async move {
            handler
                .request_approval(
                    &call,
                    RiskLevel::Write,
                    Some("--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new"),
                )
                .await
        });

        let pending = rx.recv().await.expect("should receive approval request");
        let meta = TuiMeta {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            session_id: "test1234".into(),
            workspace: "/tmp".into(),
            git_branch: None,
            mode: AgentMode::Build,
            auto_approve: false,
            context_window: 128_000,
        };
        let mut app = TuiApp::new(meta, vec![]);
        app.pending_approval = Some(pending);

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();

        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("WRITE APPROVAL"));
        assert!(screen.contains("edit_file"));

        app.resolve_approval(ApprovalDecision::AllowAllSession);
        assert!(app.meta.auto_approve);
        assert_eq!(req_task.await.unwrap(), ApprovalDecision::AllowAllSession);
    }

    #[tokio::test]
    async fn tui_question_modal_renders_and_returns_selected_answer() {
        use rustcode_core::{UserPrompter, UserQuestion};
        use tokio::sync::mpsc;

        let (tx, mut rx) = mpsc::unbounded_channel();
        let prompter = TuiPrompter::new(tx);
        let q_task = tokio::spawn(async move {
            prompter
                .ask(&[UserQuestion {
                    question: "Which target?".into(),
                    options: vec!["LiveKit".into(), "Pipecat".into()],
                }])
                .await
        });

        let mut pending = rx.recv().await.expect("should receive question");
        pending.selected_option = 1;

        let meta = TuiMeta {
            provider: "openai".into(),
            model: "deepseek".into(),
            session_id: "q1234567".into(),
            workspace: "/tmp".into(),
            git_branch: None,
            mode: AgentMode::Plan,
            auto_approve: false,
            context_window: 128_000,
        };
        let mut app = TuiApp::new(meta, vec![]);
        app.pending_question = Some(pending);

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| widgets::draw(f, &app)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(screen.contains("QUESTION (1/1)"));
        assert!(screen.contains("Which target?"));
        assert!(screen.contains("Pipecat"));

        assert!(app.pending_question.as_mut().unwrap().confirm_current());
        assert_eq!(q_task.await.unwrap(), Some(vec!["Pipecat".to_string()]));
    }
}
