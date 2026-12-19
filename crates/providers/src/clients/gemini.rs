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

pub struct GeminiProvider {
    client: Client,
    config: ProviderConfig,
}

impl GeminiProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            client: build_http_client(),
            config,
        }
    }

    fn build_contents(&self, messages: &[Message]) -> Vec<Value> {
        let mut out = Vec::new();
        let mut i = 0;

        while i < messages.len() {
            let msg = &messages[i];
            match msg.role {
                Role::System => {
                    i += 1;
                }
                Role::User => {
                    let mut parts = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({ "text": msg.content }));
                    }
                    for img in &msg.images {
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": img.mime_type,
                                "data": img.base64_data,
                            }
                        }));
                    }
                    if !parts.is_empty() {
                        push_or_merge_gemini_content(&mut out, "user", parts);
                    }
                    i += 1;
                }
                Role::Assistant => {
                    let mut parts = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({ "text": msg.content }));
                    }
                    for tc in &msg.tool_calls {
                        parts.push(json!({
                            "functionCall": {
                                "name": tc.name,
                                "args": tc.arguments,
                            }
                        }));
                    }
                    if !parts.is_empty() {
                        push_or_merge_gemini_content(&mut out, "model", parts);
                    }
                    i += 1;
                }
                Role::Tool => {
                    let mut parts = Vec::new();
                    while i < messages.len() && messages[i].role == Role::Tool {
                        if let Some(res) = &messages[i].tool_result {
                            parts.push(json!({
                                "functionResponse": {
                                    "name": res.tool_name,
                                    "response": {
                                        "output": res.output,
                                        "is_error": res.is_error,
                                    }
                                }
                            }));
                            for img in &res.images {
                                parts.push(json!({
                                    "inlineData": {
                                        "mimeType": img.mime_type,
                                        "data": img.base64_data,
                                    }
                                }));
                            }
                        }
                        i += 1;
                    }
                    if !parts.is_empty() {
                        push_or_merge_gemini_content(&mut out, "user", parts);
                    }
                }
            }
        }

        out
    }

    fn build_tools(&self, tools: &[ToolDefinition]) -> Vec<Value> {
        if tools.is_empty() {
            return Vec::new();
        }
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_gemini_schema(&t.parameters),
                })
            })
            .collect();
        vec![json!({ "functionDeclarations": decls })]
    }
}

fn push_or_merge_gemini_content(out: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(|r| r.as_str()) == Some(role)
        && let Some(arr) = last.get_mut("parts").and_then(|p| p.as_array_mut())
    {
        arr.append(&mut parts);
        return;
    }
    out.push(json!({
        "role": role,
        "parts": parts,
    }));
}

fn sanitize_gemini_schema(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut next = serde_json::Map::new();
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "$schema"
                        | "$id"
                        | "$defs"
                        | "definitions"
                        | "additionalProperties"
                        | "default"
                        | "examples"
                        | "title"
                ) {
                    continue;
                }
                next.insert(k.clone(), sanitize_gemini_schema(v));
            }
            Value::Object(next)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

#[async_trait]
impl LlmProvider for GeminiProvider {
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
            "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
            self.config.base_url.trim_end_matches('/'),
            self.config.model
        );

        let mut body = json!({
            "contents": self.build_contents(messages),
            "generationConfig": {
                "maxOutputTokens": self.config.max_tokens,
            }
        });

        if !system_prompt.is_empty() {
            body["systemInstruction"] = json!({
                "parts": [{ "text": system_prompt }]
            });
        }

        let tool_defs = self.build_tools(tools);
        if !tool_defs.is_empty() {
            body["tools"] = Value::Array(tool_defs);
        }

        let resp = send_with_retry("Gemini", || {
            self.client
                .post(&url)
                .header("x-goog-api-key", &self.config.api_key)
                .json(&body)
        })
        .await?;

        let mut full_content = String::new();
        let mut tool_calls = Vec::new();
        let mut usage = TokenUsage::default();

        consume_sse_stream(resp, "Gemini", |ev| {
            process_gemini_event(
                &ev.data,
                &delta_tx,
                &mut full_content,
                &mut tool_calls,
                &mut usage,
            )
        })
        .await?;

        Ok(ChatResponse {
            content: full_content,
            tool_calls,
            usage,
        })
    }
}

fn process_gemini_event(
    data: &str,
    delta_tx: &mpsc::UnboundedSender<String>,
    full_content: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    usage: &mut TokenUsage,
) -> Result<()> {
    let Ok(val) = serde_json::from_str::<Value>(data.trim()) else {
        return Ok(());
    };

    if let Some(err) = val.get("error") {
        bail!("Gemini stream error: {err}");
    }

    if let Some(meta) = val.get("usageMetadata") {
        if let Some(in_tok) = meta.get("promptTokenCount").and_then(|v| v.as_u64()) {
            usage.input_tokens = in_tok;
        }
        if let Some(out_tok) = meta.get("candidatesTokenCount").and_then(|v| v.as_u64()) {
            usage.output_tokens = out_tok;
        }
        if let Some(cached) = meta.get("cachedContentTokenCount").and_then(|v| v.as_u64()) {
            usage.cache_read_tokens = cached;
        }
    }

    let Some(parts) = val
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
    else {
        return Ok(());
    };

    for part in parts {
        // Filter out Gemini 2.5 thinking/reasoning parts from final assistant prose.
        if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        if let Some(text) = part.get("text").and_then(|v| v.as_str())
            && !text.is_empty()
        {
            full_content.push_str(text);
            let _ = delta_tx.send(text.to_string());
        }

        if let Some(fc) = part.get("functionCall")
            && let Some(name) = fc.get("name").and_then(|v| v.as_str())
        {
            let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
            tool_calls.push(ToolCall {
                id: format!("gemini_{}", uuid::Uuid::new_v4().simple()),
                name: name.to_string(),
                arguments: args,
            });
        }
    }
    Ok(())
}
