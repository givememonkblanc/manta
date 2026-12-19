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

pub struct AnthropicProvider {
    client: Client,
    config: ProviderConfig,
}

impl AnthropicProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            client: build_http_client(),
            config,
        }
    }

    fn build_messages(&self, messages: &[Message]) -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        let mut i = 0;

        while i < messages.len() {
            let msg = &messages[i];
            match msg.role {
                Role::System => {
                    i += 1;
                }
                Role::User => {
                    let mut blocks = Vec::new();
                    for img in &msg.images {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": img.mime_type,
                                "data": img.base64_data,
                            }
                        }));
                    }
                    if !msg.content.is_empty() {
                        blocks.push(json!({
                            "type": "text",
                            "text": msg.content,
                        }));
                    }
                    if !blocks.is_empty() {
                        push_or_merge_anthropic_msg(&mut out, "user", blocks);
                    }
                    i += 1;
                }
                Role::Assistant => {
                    let mut blocks = Vec::new();
                    if !msg.content.is_empty() {
                        blocks.push(json!({
                            "type": "text",
                            "text": msg.content,
                        }));
                    }
                    for tc in &msg.tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": tc.arguments,
                        }));
                    }
                    if !blocks.is_empty() {
                        push_or_merge_anthropic_msg(&mut out, "assistant", blocks);
                    }
                    i += 1;
                }
                Role::Tool => {
                    let mut tool_blocks = Vec::new();
                    while i < messages.len() && messages[i].role == Role::Tool {
                        if let Some(res) = &messages[i].tool_result {
                            let content_val = if res.images.is_empty() {
                                Value::String(res.output.clone())
                            } else {
                                let mut parts = Vec::new();
                                if !res.output.is_empty() {
                                    parts.push(json!({
                                        "type": "text",
                                        "text": res.output,
                                    }));
                                }
                                for img in &res.images {
                                    parts.push(json!({
                                        "type": "image",
                                        "source": {
                                            "type": "base64",
                                            "media_type": img.mime_type,
                                            "data": img.base64_data,
                                        }
                                    }));
                                }
                                Value::Array(parts)
                            };
                            tool_blocks.push(json!({
                                "type": "tool_result",
                                "tool_use_id": res.tool_call_id,
                                "content": content_val,
                                "is_error": res.is_error,
                            }));
                        }
                        i += 1;
                    }
                    if !tool_blocks.is_empty() {
                        push_or_merge_anthropic_msg(&mut out, "user", tool_blocks);
                    }
                }
            }
        }

        // Rolling multi-turn prompt caching breakpoint (Claude Code pattern):
        // mark the latest user/tool_result message so the full prefix stays hot in KV cache.
        if self.config.prompt_caching
            && let Some(msg) = out
                .iter_mut()
                .rev()
                .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        {
            attach_cache_control_to_message(msg);
        }

        out
    }

    fn build_tools(&self, tools: &[ToolDefinition]) -> Vec<Value> {
        let mut out: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();

        if self.config.prompt_caching
            && let Some(last) = out.last_mut()
            && let Some(obj) = last.as_object_mut()
        {
            obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
        }
        out
    }
}

fn push_or_merge_anthropic_msg(out: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(|r| r.as_str()) == Some(role)
        && let Some(arr) = last.get_mut("content").and_then(|c| c.as_array_mut())
    {
        arr.append(&mut blocks);
        return;
    }
    out.push(json!({
        "role": role,
        "content": blocks,
    }));
}

fn attach_cache_control_to_message(msg: &mut Value) {
    let Some(content) = msg.get_mut("content") else {
        return;
    };
    match content {
        Value::String(s) => {
            let text = s.clone();
            *content = json!([{
                "type": "text",
                "text": text,
                "cache_control": { "type": "ephemeral" }
            }]);
        }
        Value::Array(blocks) => {
            if let Some(last) = blocks.last_mut()
                && let Some(obj) = last.as_object_mut()
            {
                obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct PartialToolBlock {
    id: String,
    name: String,
    input_json: String,
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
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
        let url = format!("{}/v1/messages", self.config.base_url.trim_end_matches('/'));

        let mut body = json!({
            "model": self.config.model,
            "max_tokens": self.config.max_tokens,
            "messages": self.build_messages(messages),
            "stream": true,
        });

        if !system_prompt.is_empty() {
            if self.config.prompt_caching {
                body["system"] = json!([{
                    "type": "text",
                    "text": system_prompt,
                    "cache_control": { "type": "ephemeral" }
                }]);
            } else {
                body["system"] = Value::String(system_prompt.to_string());
            }
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(self.build_tools(tools));
        }

        let resp = send_with_retry("Anthropic", || {
            self.client
                .post(&url)
                .header("x-api-key", &self.config.api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&body)
        })
        .await?;

        let mut full_content = String::new();
        let mut tool_blocks: BTreeMap<usize, PartialToolBlock> = BTreeMap::new();
        let mut usage = TokenUsage::default();

        consume_sse_stream(resp, "Anthropic", |ev| {
            process_anthropic_event(
                ev.event.as_deref(),
                &ev.data,
                &delta_tx,
                &mut full_content,
                &mut tool_blocks,
                &mut usage,
            )
        })
        .await?;

        let mut tool_calls = Vec::new();
        for b in tool_blocks.into_values() {
            if b.name.is_empty() {
                continue;
            }
            let arguments = if b.input_json.trim().is_empty() {
                json!({})
            } else {
                match serde_json::from_str::<Value>(&b.input_json) {
                    Ok(v) => v,
                    Err(e) => bail!(
                        "Anthropic emitted invalid JSON arguments for tool '{}': {e} (raw: {})",
                        b.name,
                        b.input_json
                    ),
                }
            };
            tool_calls.push(ToolCall {
                id: b.id,
                name: b.name,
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

fn process_anthropic_event(
    event_name: Option<&str>,
    data: &str,
    delta_tx: &mpsc::UnboundedSender<String>,
    full_content: &mut String,
    tool_blocks: &mut BTreeMap<usize, PartialToolBlock>,
    usage: &mut TokenUsage,
) -> Result<()> {
    let Ok(val) = serde_json::from_str::<Value>(data.trim()) else {
        return Ok(());
    };
    let ev_type = event_name.or_else(|| val.get("type").and_then(|v| v.as_str()));

    if ev_type == Some("error") || val.get("error").is_some() {
        let err = val.get("error").unwrap_or(&val);
        bail!("Anthropic stream error: {err}");
    }

    match ev_type {
        Some("message_start") => {
            let uncached = val
                .pointer("/message/usage/input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let cache_read = val
                .pointer("/message/usage/cache_read_input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let cache_create = val
                .pointer("/message/usage/cache_creation_input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            // Normalize `input_tokens` to total input tokens (uncached + cache_read + cache_creation)
            // so usage reporting & cost estimation match OpenAI/Gemini semantics.
            usage.cache_read_tokens = cache_read;
            usage.cache_creation_tokens = cache_create;
            usage.input_tokens = uncached
                .saturating_add(cache_read)
                .saturating_add(cache_create);
        }
        Some("message_delta") => {
            if let Some(out_tok) = val.pointer("/usage/output_tokens").and_then(|v| v.as_u64()) {
                usage.output_tokens = out_tok;
            }
        }
        Some("content_block_start") => {
            let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if let Some(cb) = val.get("content_block")
                && cb.get("type").and_then(|v| v.as_str()) == Some("tool_use")
            {
                let id = cb
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = cb
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                tool_blocks.insert(
                    idx,
                    PartialToolBlock {
                        id,
                        name,
                        input_json: String::new(),
                    },
                );
            }
        }
        Some("content_block_delta") => {
            let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if let Some(delta) = val.get("delta") {
                match delta.get("type").and_then(|v| v.as_str()) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(|v| v.as_str())
                            && !text.is_empty()
                        {
                            full_content.push_str(text);
                            let _ = delta_tx.send(text.to_string());
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(|v| v.as_str())
                            && let Some(block) = tool_blocks.get_mut(&idx)
                        {
                            block.input_json.push_str(partial);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(())
}
