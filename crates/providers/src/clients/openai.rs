use std::collections::BTreeMap;

use anyhow::{Result, bail};
use async_trait::async_trait;
use reqwest::Client;
use rustcode_core::{
    ChatResponse, LlmProvider, Message, ProviderConfig, ProviderKind, Role, TokenUsage, ToolCall,
    ToolDefinition,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::build_http_client;
use crate::retry::send_with_retry;
use crate::sse::consume_sse_stream;

pub struct OpenAiProvider {
    client: Client,
    config: ProviderConfig,
}

impl OpenAiProvider {
    fn provider_label(&self) -> &'static str {
        if self.config.kind == ProviderKind::Ollama {
            "Ollama"
        } else if self.config.base_url.contains("127.0.0.1:8343")
            || self.config.base_url.contains("localhost:8343")
        {
            "Remora"
        } else {
            "OpenAI"
        }
    }

    pub fn new(config: ProviderConfig) -> Self {
        Self {
            client: build_http_client(),
            config,
        }
    }

    fn build_messages(&self, system_prompt: &str, messages: &[Message]) -> Vec<Value> {
        let mut out = Vec::with_capacity(messages.len() + 1);
        if !system_prompt.is_empty() {
            out.push(json!({
                "role": "system",
                "content": system_prompt,
            }));
        }

        let mut i = 0;
        while i < messages.len() {
            let msg = &messages[i];
            match msg.role {
                Role::System => {
                    out.push(json!({ "role": "system", "content": msg.content }));
                    i += 1;
                }
                Role::User => {
                    if msg.images.is_empty() {
                        out.push(json!({ "role": "user", "content": msg.content }));
                    } else {
                        let mut parts = Vec::new();
                        if !msg.content.is_empty() {
                            parts.push(json!({ "type": "text", "text": msg.content }));
                        }
                        for img in &msg.images {
                            parts.push(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{};base64,{}", img.mime_type, img.base64_data)
                                }
                            }));
                        }
                        out.push(json!({ "role": "user", "content": parts }));
                    }
                    i += 1;
                }
                Role::Assistant => {
                    if msg.tool_calls.is_empty() {
                        out.push(json!({ "role": "assistant", "content": msg.content }));
                    } else {
                        let calls: Vec<Value> = msg
                            .tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments.to_string(),
                                    }
                                })
                            })
                            .collect();
                        let content = if msg.content.is_empty() {
                            Value::Null
                        } else {
                            Value::String(msg.content.clone())
                        };
                        out.push(json!({
                            "role": "assistant",
                            "content": content,
                            "tool_calls": calls,
                        }));
                    }
                    i += 1;
                }
                Role::Tool => {
                    // Emit ALL contiguous tool results before any deferred image user message
                    // so OpenAI's assistant(tool_calls) -> tool* invariant is never violated.
                    let mut deferred_image_parts: Vec<Value> = Vec::new();
                    while i < messages.len() && messages[i].role == Role::Tool {
                        if let Some(res) = &messages[i].tool_result {
                            out.push(json!({
                                "role": "tool",
                                "tool_call_id": res.tool_call_id,
                                "content": res.output,
                            }));
                            if !res.images.is_empty() {
                                deferred_image_parts.push(json!({
                                    "type": "text",
                                    "text": format!("[Image attachment(s) returned by tool `{}`]", res.tool_name),
                                }));
                                for img in &res.images {
                                    deferred_image_parts.push(json!({
                                        "type": "image_url",
                                        "image_url": {
                                            "url": format!("data:{};base64,{}", img.mime_type, img.base64_data)
                                        }
                                    }));
                                }
                            }
                        }
                        i += 1;
                    }
                    if !deferred_image_parts.is_empty() {
                        out.push(json!({
                            "role": "user",
                            "content": deferred_image_parts,
                        }));
                    }
                }
            }
        }
        out
    }

    fn build_tools(&self, tools: &[ToolDefinition]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect()
    }
}

fn is_loopback_gateway(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("http://localhost:"));
    matches!(rest, Some(r) if r.ends_with("/v1/chat/completions"))
}

fn uses_max_completion_tokens(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("gpt-5")
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
    invalid_arguments: bool,
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    fn kind(&self) -> ProviderKind {
        self.config.kind
    }

    fn model(&self) -> &str {
        &self.config.model
    }

    async fn stream_chat(
        &self,
        system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse> {
        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );

        let mut body = json!({
            "model": self.config.model,
            "messages": self.build_messages(system_prompt, messages),
            "stream": true,
        });

        if uses_max_completion_tokens(&self.config.model) {
            body["max_completion_tokens"] = json!(self.config.max_tokens);
        } else {
            body["max_tokens"] = json!(self.config.max_tokens);
        }

        if self.config.kind == ProviderKind::OpenAi {
            body["stream_options"] = json!({ "include_usage": true });
        }

        if !tools.is_empty() {
            body["tools"] = Value::Array(self.build_tools(tools));
        }

        let label = self.provider_label();
        let attach_trace = is_loopback_gateway(&url);
        let resp = send_with_retry(label, || {
            let mut req = self.client.post(&url).json(&body);
            if attach_trace
                && let Some((trace, request)) = rustcode_core::provider::remora_request()
            {
                req = req
                    .header("x-trace-id", trace.to_string())
                    .header("idempotency-key", request.to_string());
            }
            if !self.config.api_key.is_empty() {
                req = req.bearer_auth(&self.config.api_key);
            }
            req
        })
        .await?;

        let mut full_content = String::new();
        let mut partial_calls: BTreeMap<usize, PartialToolCall> = BTreeMap::new();
        let mut usage = TokenUsage::default();

        consume_sse_stream(resp, label, |ev| {
            process_openai_event(
                &ev.data,
                &delta_tx,
                &mut full_content,
                &mut partial_calls,
                &mut usage,
            )
        })
        .await?;

        let mut tool_calls = Vec::new();
        for c in partial_calls.into_values() {
            if c.invalid_arguments {
                return Err(rustcode_core::provider::InvalidToolBatch(usage).into());
            }
            let id = if c.id.is_empty() {
                format!("call_{}", uuid::Uuid::new_v4().simple())
            } else {
                c.id
            };
            let arguments =
                rustcode_core::provider::InvalidToolBatch::parse(&c.name, &c.arguments, &usage)?;
            tool_calls.push(ToolCall {
                id,
                name: c.name,
                arguments,
            });
        }

        Ok(ChatResponse {
            content: full_content,
            tool_calls,
            usage,
        })
    }
}

fn process_openai_event(
    data: &str,
    delta_tx: &mpsc::UnboundedSender<String>,
    full_content: &mut String,
    partial_calls: &mut BTreeMap<usize, PartialToolCall>,
    usage: &mut TokenUsage,
) -> Result<()> {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return Ok(());
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(());
    };

    if let Some(err) = val.get("error") {
        bail!("OpenAI stream error: {err}");
    }

    if let Some(u) = val.get("usage") {
        if let Some(in_tok) = u.get("prompt_tokens").and_then(|v| v.as_u64()) {
            usage.input_tokens = in_tok;
        }
        if let Some(out_tok) = u.get("completion_tokens").and_then(|v| v.as_u64()) {
            usage.output_tokens = out_tok;
        }
        if let Some(cached) = u
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(|v| v.as_u64())
        {
            usage.cache_read_tokens = cached;
        }
    }

    let Some(choices) = val.get("choices").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    let Some(delta) = choices.first().and_then(|c| c.get("delta")) else {
        return Ok(());
    };

    if let Some(text) = delta.get("content").and_then(|v| v.as_str())
        && !text.is_empty()
    {
        full_content.push_str(text);
        let _ = delta_tx.send(text.to_string());
    }

    if let Some(tc_list) = delta.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tc_list {
            let tc_id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let idx = if let Some(explicit) = tc.get("index").and_then(|v| v.as_u64()) {
                explicit as usize
            } else if let Some(id_str) = tc_id {
                partial_calls
                    .iter()
                    .find(|(_, existing)| existing.id == id_str)
                    .map(|(k, _)| *k)
                    .unwrap_or(partial_calls.len())
            } else {
                partial_calls.len().saturating_sub(1)
            };

            let entry = partial_calls.entry(idx).or_default();
            if let Some(id) = tc_id {
                entry.id = id.to_string();
            }
            if let Some(func) = tc.get("function") {
                if let Some(name) = func.get("name").and_then(|v| v.as_str())
                    && !name.is_empty()
                {
                    entry.name.push_str(name);
                }
                match func.get("arguments") {
                    Some(Value::String(args)) => entry.arguments.push_str(args),
                    None => {}
                    Some(_) => entry.invalid_arguments = true,
                }
            }
        }
    }
    Ok(())
}
