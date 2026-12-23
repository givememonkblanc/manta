use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustcode_core::{
    AgentEvent, ApprovalDecision, ApprovalHandler, McpServerSpec, McpTransportSpec, Message,
    RiskLevel, Role, TokenUsage, ToolCall, ToolResult,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

pub fn mcp_specs_to_acp_json(specs: &[McpServerSpec]) -> Vec<Value> {
    specs
        .iter()
        .map(|spec| match &spec.transport {
            McpTransportSpec::Stdio { command, args, env } => {
                let env_list: Vec<Value> = env
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "name": spec.name,
                    "command": command,
                    "args": args,
                    "env": env_list,
                })
            }
            McpTransportSpec::Http { url, headers } => {
                let header_list: Vec<Value> = headers
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "type": "http",
                    "name": spec.name,
                    "url": url,
                    "headers": header_list,
                })
            }
        })
        .collect()
}

pub struct AcpUpdateCtx {
    pub sink: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>>,
    pub history_collector: Arc<Mutex<Option<Vec<Message>>>>,
    pub ctx_window: Arc<AtomicUsize>,
    pub ctx_used: Arc<AtomicUsize>,
    pub tool_names: HashMap<String, String>,
}

fn push_replay_chunk(history: &mut Vec<Message>, role: Role, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = history.last_mut()
        && last.role == role
    {
        last.content.push_str(text);
        return;
    }
    match role {
        Role::User => history.push(Message::user(text)),
        Role::Assistant => history.push(Message::assistant(text, Vec::new())),
        _ => {}
    }
}

impl AcpUpdateCtx {
    pub async fn handle_update(&mut self, update: &Value) {
        let kind = update
            .get("sessionUpdate")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        match kind {
            "usage_update" => {
                if let Some(size) = update.get("size").and_then(|v| v.as_u64())
                    && size > 0
                {
                    self.ctx_window.store(size as usize, Ordering::SeqCst);
                }
                if let Some(used) = update.get("used").and_then(|v| v.as_u64()) {
                    self.ctx_used.store(used as usize, Ordering::SeqCst);
                }
            }
            "user_message_chunk" => {
                if let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str())
                    && !text.is_empty()
                    && let Some(hist) = self.history_collector.lock().await.as_mut()
                {
                    push_replay_chunk(hist, Role::User, text);
                }
            }
            "agent_message_chunk" => {
                if let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str())
                    && !text.is_empty()
                {
                    if let Some(hist) = self.history_collector.lock().await.as_mut() {
                        push_replay_chunk(hist, Role::Assistant, text);
                    }
                    if let Some(tx) = self.sink.lock().await.as_ref() {
                        let _ = tx.send(AgentEvent::TextDelta(text.to_string()));
                    }
                }
            }
            "tool_call" => {
                let id = update
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let title = update
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = update.get("rawInput").cloned().unwrap_or_else(|| json!({}));
                self.tool_names.insert(id.clone(), title.clone());
                if let Some(tx) = self.sink.lock().await.as_ref() {
                    let _ = tx.send(AgentEvent::ToolCallStarted {
                        call: ToolCall {
                            id,
                            name: title,
                            arguments: args,
                        },
                        preview: None,
                    });
                }
            }
            "tool_call_update" => {
                let id = update
                    .get("toolCallId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let name = update
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
                    .or_else(|| self.tool_names.get(&id).cloned())
                    .unwrap_or_else(|| "tool".to_string());
                let status = update.get("status").and_then(|v| v.as_str()).unwrap_or("");
                let text_out = extract_acp_tool_text(update);

                if let Some(tx) = self.sink.lock().await.as_ref() {
                    match status {
                        "completed" | "failed" | "cancelled" => {
                            self.tool_names.remove(&id);
                            let _ = tx.send(AgentEvent::ToolCallFinished {
                                result: ToolResult {
                                    tool_call_id: id,
                                    tool_name: name,
                                    output: text_out,
                                    is_error: status != "completed",
                                    exit_code: None,
                                    images: Vec::new(),
                                },
                            });
                        }
                        _ if !text_out.is_empty() => {
                            let _ = tx.send(AgentEvent::ToolOutputDelta {
                                tool_name: name,
                                chunk: text_out,
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_acp_tool_text(update: &Value) -> String {
    if let Some(arr) = update.get("content").and_then(|v| v.as_array()) {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                item.pointer("/content/text")
                    .or_else(|| item.get("text"))
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(raw) = update.get("rawOutput") {
        if let Some(s) = raw.as_str() {
            return s.to_string();
        }
        if !raw.is_null() {
            return raw.to_string();
        }
    }
    String::new()
}

pub async fn handle_permission_request(
    req_id: Value,
    params: &Value,
    approval: Arc<dyn ApprovalHandler>,
) -> Value {
    let tc = params.get("toolCall").unwrap_or(&Value::Null);
    let call_id = tc
        .get("toolCallId")
        .and_then(|v| v.as_str())
        .unwrap_or("perm")
        .to_string();
    let title = tc
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("ACP tool action")
        .to_string();
    let kind_str = tc.get("kind").and_then(|v| v.as_str()).unwrap_or("execute");
    let risk = match kind_str {
        "read" | "search" => RiskLevel::ReadOnly,
        "edit" => RiskLevel::Write,
        _ => RiskLevel::Execute,
    };
    let raw_input = tc.get("rawInput").cloned().unwrap_or_else(|| json!({}));
    let preview = if raw_input.is_null() || raw_input == json!({}) {
        None
    } else {
        serde_json::to_string_pretty(&raw_input).ok()
    };

    let call = ToolCall {
        id: call_id,
        name: title,
        arguments: raw_input,
    };

    let decision = approval
        .request_approval(&call, risk, preview.as_deref())
        .await;

    let options = params
        .get("options")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let find_opt = |kinds: &[&str]| -> Option<String> {
        options.iter().find_map(|opt| {
            let k = opt.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if kinds.contains(&k) {
                opt.get("optionId")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            } else {
                None
            }
        })
    };

    let outcome = match decision {
        ApprovalDecision::AllowOnce => find_opt(&["allow_once", "allow_always"]),
        ApprovalDecision::AllowAllSession => find_opt(&["allow_always", "allow_once"]),
        ApprovalDecision::Deny(_) => find_opt(&["reject_once", "reject_always"]),
    }
    .map(|id| json!({ "outcome": "selected", "optionId": id }))
    .unwrap_or_else(|| json!({ "outcome": "cancelled" }));

    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": { "outcome": outcome }
    })
}

pub fn parse_prompt_usage(res: &Value) -> TokenUsage {
    let Some(u) = res.get("usage") else {
        return TokenUsage::default();
    };
    TokenUsage {
        input_tokens: u
            .get("inputTokens")
            .or_else(|| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        output_tokens: u
            .get("outputTokens")
            .or_else(|| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_read_tokens: u
            .get("cachedReadTokens")
            .or_else(|| u.get("cache_read_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_creation_tokens: u
            .get("cachedWriteTokens")
            .or_else(|| u.get("cache_creation_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use rustcode_core::AutoApproveHandler;

    use super::*;

    struct DenyAllHandler;

    #[async_trait]
    impl ApprovalHandler for DenyAllHandler {
        async fn request_approval(
            &self,
            _call: &ToolCall,
            _risk: RiskLevel,
            _preview: Option<&str>,
        ) -> ApprovalDecision {
            ApprovalDecision::Deny("no".into())
        }
    }

    #[test]
    fn parses_acp_prompt_usage_fields() {
        let res = json!({
            "stopReason": "end_turn",
            "usage": {
                "inputTokens": 12000,
                "outputTokens": 450,
                "cachedReadTokens": 8000,
                "cachedWriteTokens": 500
            }
        });
        let u = parse_prompt_usage(&res);
        assert_eq!(u.input_tokens, 12000);
        assert_eq!(u.output_tokens, 450);
        assert_eq!(u.cache_read_tokens, 8000);
        assert_eq!(u.cache_creation_tokens, 500);
    }

    #[tokio::test]
    async fn acp_update_ctx_streams_text_tools_and_usage() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut ctx = AcpUpdateCtx {
            sink: Arc::new(Mutex::new(Some(tx))),
            history_collector: Arc::new(Mutex::new(None)),
            ctx_window: Arc::new(AtomicUsize::new(0)),
            ctx_used: Arc::new(AtomicUsize::new(0)),
            tool_names: HashMap::new(),
        };

        ctx.handle_update(
            &json!({ "sessionUpdate": "usage_update", "size": 500000, "used": 1234 }),
        )
        .await;
        assert_eq!(ctx.ctx_window.load(Ordering::SeqCst), 500000);
        assert_eq!(ctx.ctx_used.load(Ordering::SeqCst), 1234);

        ctx.handle_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "hello" }
        }))
        .await;
        ctx.handle_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "tc1",
            "title": "read_file",
            "rawInput": { "path": "a.rs" }
        }))
        .await;
        ctx.handle_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tc1",
            "status": "completed",
            "rawOutput": "ok"
        }))
        .await;

        assert!(matches!(rx.recv().await, Some(AgentEvent::TextDelta(t)) if t == "hello"));
        assert!(matches!(
            rx.recv().await,
            Some(AgentEvent::ToolCallStarted { call, .. }) if call.name == "read_file"
        ));
        assert!(matches!(
            rx.recv().await,
            Some(AgentEvent::ToolCallFinished { result }) if !result.is_error && result.output == "ok"
        ));
    }

    #[tokio::test]
    async fn acp_permission_request_maps_allow_and_deny() {
        let params = json!({
            "toolCall": { "toolCallId": "p1", "title": "run_command", "kind": "execute" },
            "options": [
                { "optionId": "opt_allow", "kind": "allow_once" },
                { "optionId": "opt_deny", "kind": "reject_once" }
            ]
        });
        let allow_resp =
            handle_permission_request(json!(7), &params, Arc::new(AutoApproveHandler)).await;
        assert_eq!(
            allow_resp.pointer("/result/outcome/optionId"),
            Some(&json!("opt_allow"))
        );

        let deny_resp =
            handle_permission_request(json!(8), &params, Arc::new(DenyAllHandler)).await;
        assert_eq!(
            deny_resp.pointer("/result/outcome/optionId"),
            Some(&json!("opt_deny"))
        );
    }
}
