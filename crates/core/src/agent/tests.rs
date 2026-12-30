use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::provider::{ChatResponse, ProviderKind};
use crate::tool::{AutoApproveHandler, Tool, ToolOutput};
use crate::types::{ToolCall, ToolDefinition};

#[test]
fn native_agents_share_the_manta_identity() {
    let main = AgentConfig::default().system_prompt;
    assert!(main.starts_with("You are Manta (만타)"));
    for prompt in [
        main,
        subagent::SubagentSpec::explorer().system_prompt,
        subagent::SubagentSpec::worker().system_prompt,
    ] {
        assert!(prompt.contains("Manta"));
        assert!(!prompt.to_ascii_lowercase().contains("rustcode"));
    }
}

struct MockProvider {
    responses: Mutex<Vec<ChatResponse>>,
}

#[async_trait]
impl LlmProvider for MockProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }

    fn model(&self) -> &str {
        "mock-model"
    }

    async fn stream_chat(
        &self,
        _system_prompt: &str,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse> {
        let mut responses = self.responses.lock().unwrap();
        anyhow::ensure!(!responses.is_empty(), "no scripted response");
        let resp = responses.remove(0);
        if !resp.content.is_empty() {
            let _ = delta_tx.send(resp.content.clone());
        }
        Ok(resp)
    }
}

struct EchoTool {
    delay_ms: u64,
    active: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "Echoes input text"
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        })
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_concurrent.fetch_max(now, Ordering::SeqCst);
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        let text = input
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        Ok(ToolOutput::ok(format!("ECHO: {text}")))
    }
}

#[tokio::test]
async fn agent_executes_tool_and_finishes_turn() {
    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![
            ChatResponse {
                content: "Calling echo...".into(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "echo".into(),
                    arguments: json!({"text": "hello rust"}),
                }],
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..TokenUsage::default()
                },
            },
            ChatResponse {
                content: "Done! Tool said ECHO: hello rust".into(),
                tool_calls: vec![],
                usage: TokenUsage {
                    input_tokens: 20,
                    output_tokens: 8,
                    ..TokenUsage::default()
                },
            },
        ]),
    });

    let mut registry = ToolRegistry::new();
    registry.register(EchoTool {
        delay_ms: 0,
        active: Arc::new(AtomicUsize::new(0)),
        max_concurrent: Arc::new(AtomicUsize::new(0)),
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig::default(),
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    agent.run_turn("test echo", tx).await.unwrap();

    let mut saw_tool_finish = false;
    let mut saw_turn_done = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AgentEvent::ToolCallFinished { result } => {
                assert_eq!(result.output, "ECHO: hello rust");
                saw_tool_finish = true;
            }
            AgentEvent::TurnCompleted { total_usage, steps } => {
                assert_eq!(steps, 2);
                assert_eq!(total_usage.input_tokens, 30);
                assert_eq!(total_usage.output_tokens, 13);
                saw_turn_done = true;
            }
            _ => {}
        }
    }
    assert!(saw_tool_finish);
    assert!(saw_turn_done);
    assert_eq!(agent.history_len(), 4);
}

#[tokio::test]
async fn agent_runs_multiple_readonly_tools_in_parallel() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![
            ChatResponse {
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: "c1".into(),
                        name: "echo".into(),
                        arguments: json!({"text": "one"}),
                    },
                    ToolCall {
                        id: "c2".into(),
                        name: "echo".into(),
                        arguments: json!({"text": "two"}),
                    },
                    ToolCall {
                        id: "c3".into(),
                        name: "echo".into(),
                        arguments: json!({"text": "three"}),
                    },
                ],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "All three done".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]),
    });

    let mut registry = ToolRegistry::new();
    registry.register(EchoTool {
        delay_ms: 40,
        active: Arc::clone(&active),
        max_concurrent: Arc::clone(&max_concurrent),
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig::default(),
    );

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.run_turn("run parallel", tx).await.unwrap();
    assert!(max_concurrent.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn mixed_calls_parallelize_adjacent_reads_and_finish_before_the_barrier() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(EchoTool {
        delay_ms: 5,
        active,
        max_concurrent: peak.clone(),
    });
    let calls = ["echo", "echo", "unavailable", "echo", "echo"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| ToolCall {
            id: i.to_string(),
            name: name.into(),
            arguments: json!({"text": i.to_string()}),
        })
        .collect();
    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![ChatResponse {
            content: String::new(),
            tool_calls: calls,
            usage: TokenUsage::default(),
        }]),
    });
    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig {
            max_steps: 1,
            ..Default::default()
        },
    );
    let (tx, mut events) = mpsc::unbounded_channel();
    let err = agent.run_turn("inspect", tx).await.unwrap_err();
    assert!(err.to_string().contains("no scripted response"));
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    let mut finished = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            AgentEvent::ToolCallStarted { call, .. } if call.id == "3" => {
                assert_eq!(finished, ["0", "1", "2"]);
            }
            AgentEvent::ToolCallFinished { result } => finished.push(result.tool_call_id),
            AgentEvent::TurnCompleted { .. } => panic!("failed synthesis marked complete"),
            _ => {}
        }
    }
    assert_eq!(finished, ["0", "1", "2", "3", "4"]);
}

#[tokio::test]
async fn empty_first_response_is_retried_once_and_charged_to_usage() {
    for final_text in ["done", ""] {
        let responses = ["", final_text].map(|text| ChatResponse {
            content: text.into(),
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 12,
                ..Default::default()
            },
        });
        let provider = Arc::new(MockProvider {
            responses: Mutex::new(responses.into()),
        });
        let mut agent = Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(AutoApproveHandler),
            ToolContext::new(std::env::temp_dir()),
            AgentConfig::default(),
        );
        let (tx, mut events) = mpsc::unbounded_channel();
        let result = agent.run_turn("hello", tx).await;
        assert_eq!(result.is_ok(), !final_text.is_empty());
        if let Err(error) = &result {
            assert!(error.is::<EmptyModelResponse>());
        }
        assert_eq!(agent.session_usage().input_tokens, 24);
        let mut completed = false;
        while let Ok(event) = events.try_recv() {
            if let AgentEvent::TurnCompleted { total_usage, .. } = event {
                assert_eq!(total_usage.input_tokens, 24);
                completed = true;
            }
        }
        assert_eq!(completed, result.is_ok());
    }
}

#[tokio::test]
async fn agent_compacts_history() {
    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![ChatResponse {
            content: "Summary: worked on rustcode M1.".into(),
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 50,
                output_tokens: 15,
                ..TokenUsage::default()
            },
        }]),
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(ToolRegistry::new()),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig::default(),
    );
    agent.set_history(vec![
        Message::user("Long discussion ".repeat(40)),
        Message::assistant("Long answer ".repeat(40), vec![]),
        Message::user("More details ".repeat(40)),
    ]);

    let (tx, _rx) = mpsc::unbounded_channel();
    let (before, after) = agent.compact(tx).await.unwrap();
    assert!(after < before);
    assert_eq!(agent.history_len(), 2);
    assert!(agent.history()[1].content.contains("Summary:"));
}

#[test]
fn stale_tool_outputs_are_pruned_while_recent_turns_stay_intact() {
    use crate::context::prune_stale_tool_outputs;
    use crate::types::{ImageAttachment, ToolResult};

    let big_output = "x".repeat(4000);
    let history = vec![
        Message::user("turn 1"),
        Message::tool(ToolResult {
            tool_call_id: "t1".into(),
            tool_name: "read_file".into(),
            output: big_output.clone(),
            is_error: false,
            exit_code: None,
            images: vec![ImageAttachment {
                label: "old.png".into(),
                mime_type: "image/png".into(),
                base64_data: "AAAA".into(),
            }],
        }),
        Message::user("turn 2"),
        Message::assistant("ok 2", vec![]),
        Message::user("turn 3"),
        Message::tool(ToolResult {
            tool_call_id: "t3".into(),
            tool_name: "read_file".into(),
            output: big_output.clone(),
            is_error: false,
            exit_code: None,
            images: vec![],
        }),
    ];

    let projected = prune_stale_tool_outputs(&history, 2, 2000);
    // Turn 1's massive tool output & stale image were pruned
    let t1 = projected[1].tool_result.as_ref().unwrap();
    assert!(t1.output.contains("[pruned 4000 bytes"));
    assert!(t1.images.is_empty());

    // Turn 3 (inside recent 2 turns) kept verbatim
    let t3 = projected[5].tool_result.as_ref().unwrap();
    assert_eq!(t3.output.len(), 4000);
}

#[tokio::test]
async fn compact_preserves_recent_verbatim_tail() {
    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![ChatResponse {
            content: "Earlier work summarized.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        }]),
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(ToolRegistry::new()),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig::default(),
    );
    agent.set_history(vec![
        Message::user("Very old turn 1 ".repeat(20)),
        Message::assistant("Very old answer 1 ".repeat(20), vec![]),
        Message::user("Recent turn 2"),
        Message::assistant("Recent answer 2", vec![]),
        Message::user("Recent turn 3"),
        Message::assistant("Recent answer 3", vec![]),
    ]);

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.compact(tx).await.unwrap();
    // 2 summary msgs + 4 verbatim tail msgs (turns 2 & 3) = 6
    assert_eq!(agent.history_len(), 6);
    assert_eq!(agent.history()[2].content, "Recent turn 2");
    assert_eq!(agent.history()[5].content, "Recent answer 3");
}

#[tokio::test]
async fn agent_auto_compacts_and_forks_session() {
    // Response 1: auto-compact summary, Response 2: actual turn reply
    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![
            ChatResponse {
                content: "Compact summary of old work.".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Fresh answer after auto-compact!".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]),
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(ToolRegistry::new()),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig {
            auto_compact: true,
            auto_compact_threshold_tokens: 50,
            ..AgentConfig::default()
        },
    );
    agent.set_history(vec![
        Message::user("Old context ".repeat(30)),
        Message::assistant("Old answer ".repeat(30), vec![]),
        Message::user("More context ".repeat(30)),
        Message::assistant("More answer ".repeat(30), vec![]),
    ]);

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.run_turn("next question", tx).await.unwrap();

    // Auto-compact shrank 4 old messages to 2, then appended user + assistant => 4 messages total
    assert_eq!(agent.history_len(), 4);
    assert_eq!(agent.history()[0].content, "[Session context compacted]");

    // Fork creates a new distinct session ID preserving history
    let orig_id = agent.session_id().to_string();
    let forked_id = agent.fork_session().await;
    assert_ne!(orig_id, forked_id);
    assert_eq!(agent.session_id(), forked_id);
    assert_eq!(agent.history_len(), 4);
}

#[tokio::test]
async fn agent_synthesizes_final_answer_when_reaching_max_steps() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![
            ChatResponse {
                content: "Checking step 1".into(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "echo".into(),
                    arguments: json!({"text": "one"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Final synthesized answer after step limit.".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]),
    });

    let mut registry = ToolRegistry::new();
    registry.register(EchoTool {
        delay_ms: 5,
        active,
        max_concurrent,
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig {
            max_steps: 1,
            ..AgentConfig::default()
        },
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    agent.run_turn("do something long", tx).await.unwrap();

    let mut streamed = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let AgentEvent::TextDelta(chunk) = ev {
            streamed.push_str(&chunk);
        }
    }
    assert!(streamed.contains("Final synthesized answer after step limit."));
    assert_eq!(
        agent.history().last().unwrap().content,
        "Final synthesized answer after step limit."
    );
}

#[tokio::test]
async fn agent_folds_mid_turn_steering_and_builds_repo_map() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![
            ChatResponse {
                content: "Step 1".into(),
                tool_calls: vec![ToolCall {
                    id: "s1".into(),
                    name: "echo".into(),
                    arguments: json!({"text": "first"}),
                }],
                usage: TokenUsage::default(),
            },
            ChatResponse {
                content: "Adjusted plan per steering!".into(),
                tool_calls: vec![],
                usage: TokenUsage::default(),
            },
        ]),
    });

    let mut registry = ToolRegistry::new();
    registry.register(EchoTool {
        delay_ms: 5,
        active,
        max_concurrent,
    });

    let mut agent = Agent::new(
        provider,
        Arc::new(registry),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig::default(),
    );
    // Queue a mid-turn steer that will be drained right after tool s1 finishes
    agent.push_steering("Actually use Korean output");

    let (tx, _rx) = mpsc::unbounded_channel();
    agent.run_turn("start task", tx).await.unwrap();
    assert!(
        agent
            .history()
            .iter()
            .any(|m| m.content.contains("Actually use Korean output"))
    );

    // Repo map builds cleanly on temp directory and skips ignored dirs
    let tmp = std::env::temp_dir().join(format!("rustcode_map_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(tmp.join("src")).unwrap();
    std::fs::create_dir_all(tmp.join("target")).unwrap();
    std::fs::write(tmp.join("Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(tmp.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(tmp.join("target/ignored.o"), "x").unwrap();

    let map = crate::context::build_repo_map(&tmp, 30);
    assert!(map.contains("Cargo.toml"));
    assert!(map.contains("main.rs"));
    assert!(!map.contains("ignored.o"));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn compacting_an_older_versions_session_keeps_its_summary() {
    let provider = Arc::new(MockProvider {
        responses: Mutex::new(vec![ChatResponse {
            content: "New checkpoint.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        }]),
    });
    let mut agent = Agent::new(
        provider,
        Arc::new(ToolRegistry::new()),
        Arc::new(AutoApproveHandler),
        ToolContext::new(std::env::temp_dir()),
        AgentConfig::default(),
    );
    agent.set_history(vec![
        Message::user("[Session context compacted]"),
        Message::assistant("Old summary.", vec![]),
        Message::user("Next request"),
        Message::assistant("Next answer", vec![]),
    ]);
    let (tx, _rx) = mpsc::unbounded_channel();
    agent.compact(tx).await.unwrap();
    let view = &agent.history()[1].content;
    for fact in ["Old summary.", "New checkpoint.", "Next request"] {
        assert!(view.contains(fact), "{view}");
    }
    assert!(!view.contains("[Session context compacted]"));
}
