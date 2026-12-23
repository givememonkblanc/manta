use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Client;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use rustcode_core::{
    ChatResponse, LlmProvider, Message, OAuthToken, ProviderConfig, ProviderKind, Role, TokenUsage,
    ToolCall, ToolDefinition,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{RwLock, mpsc};

use crate::build_http_client;
use crate::retry::send_with_retry;
use crate::sse::consume_sse_stream;

// shortcut: uses OpenAI's public Codex OAuth client and ChatGPT Responses backend; update if OpenAI changes these endpoints.
pub const CHATGPT_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const CHATGPT_AUTH_URL: &str = "https://auth.openai.com/oauth/authorize";
pub const CHATGPT_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const CHATGPT_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
pub const CHATGPT_CALLBACK_PORT: u16 = 1455;

pub type TokenRefreshHook = Arc<dyn Fn(&OAuthToken) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceChallenge {
    pub fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let mut verifier_bytes = [0u8; 32];
        let mut state_bytes = [0u8; 16];
        rng.fill(&mut verifier_bytes)
            .map_err(|_| anyhow::anyhow!("Failed to generate PKCE verifier"))?;
        rng.fill(&mut state_bytes)
            .map_err(|_| anyhow::anyhow!("Failed to generate OAuth state"))?;

        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref());
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        Ok(Self {
            verifier,
            challenge,
            state,
        })
    }
}

pub fn build_authorize_url(pkce: &PkceChallenge) -> String {
    let params = [
        ("response_type", "code"),
        ("client_id", CHATGPT_CLIENT_ID),
        ("redirect_uri", CHATGPT_REDIRECT_URI),
        ("scope", "openid profile email offline_access"),
        ("code_challenge", pkce.challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", pkce.state.as_str()),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "codex_cli_rs"),
    ];
    let query: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect();
    format!("{CHATGPT_AUTH_URL}?{}", query.join("&"))
}

pub fn extract_code_from_callback(input: &str, expected_state: Option<&str>) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("Empty authorization response");
    }
    if !trimmed.contains('?') && !trimmed.contains("code=") && !trimmed.contains("error=") {
        return Ok(trimmed.to_string());
    }
    let query = trimmed
        .split_once('?')
        .map(|(_, q)| q)
        .unwrap_or(trimmed)
        .split('#')
        .next()
        .unwrap_or("");

    let mut code = None;
    let mut state = None;
    let mut error = None;
    let mut error_desc = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(v);
        match k {
            "code" => code = Some(val),
            "state" => state = Some(val),
            "error" => error = Some(val),
            "error_description" => error_desc = Some(val),
            _ => {}
        }
    }

    if let Some(err) = error {
        let desc = error_desc.unwrap_or_default();
        if desc.is_empty() {
            bail!("OAuth authorization failed: {err}");
        }
        bail!("OAuth authorization failed: {err} ({desc})");
    }

    if let Some(expected) = expected_state
        && let Some(actual) = state.as_deref()
        && actual != expected
    {
        bail!("OAuth state mismatch — please retry `/login chatgpt`");
    }

    code.filter(|c| !c.trim().is_empty())
        .context("No `code` parameter found in OAuth callback")
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

pub async fn exchange_authorization_code(code: &str, verifier: &str) -> Result<OAuthToken> {
    let client = build_http_client();
    let resp = client
        .post(CHATGPT_TOKEN_URL)
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CHATGPT_CLIENT_ID),
            ("code", code.trim()),
            ("code_verifier", verifier),
            ("redirect_uri", CHATGPT_REDIRECT_URI),
        ])
        .send()
        .await
        .context("Failed to reach OpenAI OAuth token endpoint")?;

    parse_token_response(resp, None, None).await
}

pub async fn refresh_oauth_token(
    refresh_token: &str,
    prev_account_id: Option<String>,
) -> Result<OAuthToken> {
    let client = build_http_client();
    let resp = client
        .post(CHATGPT_TOKEN_URL)
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CHATGPT_CLIENT_ID),
            ("refresh_token", refresh_token.trim()),
        ])
        .send()
        .await
        .context("Failed to refresh ChatGPT OAuth token")?;

    parse_token_response(resp, Some(refresh_token.to_string()), prev_account_id).await
}

async fn parse_token_response(
    resp: reqwest::Response,
    fallback_refresh: Option<String>,
    fallback_account_id: Option<String>,
) -> Result<OAuthToken> {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = text.chars().take(240).collect();
        bail!("ChatGPT OAuth token error ({status}): {preview}");
    }
    let parsed: TokenEndpointResponse =
        serde_json::from_str(&text).context("Invalid ChatGPT OAuth token response JSON")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let expires_at_epoch_secs = parsed
        .expires_in
        .map(|s| now.saturating_add(s))
        .unwrap_or(0);
    let account_id = parsed
        .id_token
        .as_deref()
        .and_then(extract_chatgpt_account_id)
        .or_else(|| extract_chatgpt_account_id(&parsed.access_token))
        .or(fallback_account_id);
    let refresh_token = parsed
        .refresh_token
        .filter(|s| !s.trim().is_empty())
        .or(fallback_refresh)
        .unwrap_or_default();

    Ok(OAuthToken {
        access_token: parsed.access_token,
        refresh_token,
        expires_at_epoch_secs,
        account_id,
    })
}

pub fn extract_chatgpt_account_id(jwt: &str) -> Option<String> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: Value = serde_json::from_slice(&decoded).ok()?;
    claims
        .get("https://api.openai.com/auth")
        .and_then(|v| v.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .or_else(|| claims.get("chatgpt_account_id").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub struct ChatGptProvider {
    client: Client,
    config: ProviderConfig,
    oauth: RwLock<Option<OAuthToken>>,
    on_refresh: Option<TokenRefreshHook>,
}

impl ChatGptProvider {
    pub fn new(config: ProviderConfig) -> Self {
        let oauth = config.oauth.clone();
        Self {
            client: build_http_client(),
            config,
            oauth: RwLock::new(oauth),
            on_refresh: None,
        }
    }

    pub fn with_refresh_hook(mut self, hook: TokenRefreshHook) -> Self {
        self.on_refresh = Some(hook);
        self
    }

    async fn resolve_auth(&self) -> Result<(String, Option<String>)> {
        let needs_refresh = {
            let guard = self.oauth.read().await;
            guard.as_ref().and_then(|t| {
                if (t.access_token.is_empty() || t.is_expiring_soon(60))
                    && !t.refresh_token.is_empty()
                {
                    Some((t.refresh_token.clone(), t.account_id.clone()))
                } else {
                    None
                }
            })
        };

        if let Some((refresh_tok, prev_account)) = needs_refresh {
            let refreshed = refresh_oauth_token(&refresh_tok, prev_account).await?;
            if let Some(hook) = &self.on_refresh {
                hook(&refreshed);
            }
            let out = (refreshed.access_token.clone(), refreshed.account_id.clone());
            *self.oauth.write().await = Some(refreshed);
            return Ok(out);
        }

        let guard = self.oauth.read().await;
        if let Some(tok) = guard.as_ref()
            && !tok.access_token.trim().is_empty()
        {
            return Ok((tok.access_token.clone(), tok.account_id.clone()));
        }

        if !self.config.api_key.trim().is_empty() {
            let acct = extract_chatgpt_account_id(&self.config.api_key);
            return Ok((self.config.api_key.clone(), acct));
        }

        bail!("ChatGPT account is not signed in. Run `/login chatgpt` to connect your account.")
    }

    fn build_input(messages: &[Message]) -> Vec<Value> {
        let mut out = Vec::new();
        for msg in messages {
            match msg.role {
                Role::System => {
                    out.push(json!({
                        "type": "message",
                        "role": "developer",
                        "content": [{"type": "input_text", "text": msg.content}],
                    }));
                }
                Role::User => {
                    let mut parts = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({"type": "input_text", "text": msg.content}));
                    }
                    for img in &msg.images {
                        parts.push(json!({
                            "type": "input_image",
                            "image_url": format!("data:{};base64,{}", img.mime_type, img.base64_data),
                        }));
                    }
                    if !parts.is_empty() {
                        out.push(json!({
                            "type": "message",
                            "role": "user",
                            "content": parts,
                        }));
                    }
                }
                Role::Assistant => {
                    if !msg.content.is_empty() {
                        out.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": msg.content}],
                        }));
                    }
                    for tc in &msg.tool_calls {
                        out.push(json!({
                            "type": "function_call",
                            "call_id": tc.id,
                            "name": tc.name,
                            "arguments": serde_json::to_string(&tc.arguments).unwrap_or_else(|_| "{}".into()),
                        }));
                    }
                }
                Role::Tool => {
                    if let Some(res) = &msg.tool_result {
                        out.push(json!({
                            "type": "function_call_output",
                            "call_id": res.tool_call_id,
                            "output": res.output,
                        }));
                        if !res.images.is_empty() {
                            let mut parts = vec![json!({
                                "type": "input_text",
                                "text": format!("[Image attachment(s) returned by tool `{}`]", res.tool_name),
                            })];
                            for img in &res.images {
                                parts.push(json!({
                                    "type": "input_image",
                                    "image_url": format!("data:{};base64,{}", img.mime_type, img.base64_data),
                                }));
                            }
                            out.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": parts,
                            }));
                        }
                    }
                }
            }
        }
        out
    }

    fn build_tools(tools: &[ToolDefinition]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect()
    }
}

#[derive(Default)]
struct PartialResponseCall {
    call_id: String,
    name: String,
    arguments: String,
}

#[async_trait]
impl LlmProvider for ChatGptProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::ChatGpt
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
        let (access_token, account_id) = self.resolve_auth().await?;
        let url = format!("{}/responses", self.config.base_url.trim_end_matches('/'));
        let instructions = if system_prompt.trim().is_empty() {
            "You are a helpful coding assistant."
        } else {
            system_prompt
        };

        let mut body = json!({
            "model": self.config.model,
            "instructions": instructions,
            "input": Self::build_input(messages),
            "store": false,
            "stream": true,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(Self::build_tools(tools));
            body["tool_choice"] = json!("auto");
            body["parallel_tool_calls"] = json!(true);
        }

        let resp = send_with_retry("ChatGPT", || {
            let mut req = self
                .client
                .post(&url)
                .bearer_auth(&access_token)
                .header("Accept", "text/event-stream")
                .header("OpenAI-Beta", "responses=experimental")
                .header("Originator", "codex_cli_rs")
                .json(&body);
            if let Some(acct) = &account_id {
                req = req.header("ChatGPT-Account-Id", acct);
            }
            req
        })
        .await?;

        let mut full_content = String::new();
        let mut partial_calls: BTreeMap<usize, PartialResponseCall> = BTreeMap::new();
        let mut item_id_to_index: HashMap<String, usize> = HashMap::new();
        let mut usage = TokenUsage::default();

        consume_sse_stream(resp, "ChatGPT", |ev| {
            process_responses_event(
                ev.event.as_deref(),
                &ev.data,
                &delta_tx,
                &mut full_content,
                &mut partial_calls,
                &mut item_id_to_index,
                &mut usage,
            )
        })
        .await?;

        let mut tool_calls = Vec::new();
        for c in partial_calls.into_values() {
            if c.name.is_empty() {
                continue;
            }
            let id = if c.call_id.is_empty() {
                format!("call_{}", uuid::Uuid::new_v4().simple())
            } else {
                c.call_id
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

fn process_responses_event(
    event_name: Option<&str>,
    data: &str,
    delta_tx: &mpsc::UnboundedSender<String>,
    full_content: &mut String,
    partial_calls: &mut BTreeMap<usize, PartialResponseCall>,
    item_id_to_index: &mut HashMap<String, usize>,
    usage: &mut TokenUsage,
) -> Result<()> {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return Ok(());
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(());
    };
    let kind = val
        .get("type")
        .and_then(|v| v.as_str())
        .or(event_name)
        .unwrap_or("");

    match kind {
        "response.output_text.delta" => {
            if let Some(delta) = val.get("delta").and_then(|v| v.as_str())
                && !delta.is_empty()
            {
                full_content.push_str(delta);
                let _ = delta_tx.send(delta.to_string());
            }
        }
        "response.output_item.added" => {
            if let Some(item) = val.get("item")
                && item.get("type").and_then(|v| v.as_str()) == Some("function_call")
            {
                let idx = val
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize)
                    .unwrap_or(partial_calls.len());
                if let Some(item_id) = item.get("id").and_then(|v| v.as_str()) {
                    item_id_to_index.insert(item_id.to_string(), idx);
                }
                let entry = partial_calls.entry(idx).or_default();
                if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                    entry.call_id = call_id.to_string();
                }
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    entry.name = name.to_string();
                }
                if let Some(args) = item.get("arguments").and_then(|v| v.as_str())
                    && !args.is_empty()
                {
                    entry.arguments.push_str(args);
                }
            }
        }
        "response.function_call_arguments.delta" => {
            let idx = resolve_call_index(&val, item_id_to_index, partial_calls.len());
            let entry = partial_calls.entry(idx).or_default();
            if let Some(delta) = val.get("delta").and_then(|v| v.as_str()) {
                entry.arguments.push_str(delta);
            }
        }
        "response.function_call_arguments.done" => {
            let idx = resolve_call_index(&val, item_id_to_index, partial_calls.len());
            let entry = partial_calls.entry(idx).or_default();
            if let Some(args) = val.get("arguments").and_then(|v| v.as_str()) {
                entry.arguments = args.to_string();
            }
        }
        "response.output_item.done" => {
            if let Some(item) = val.get("item")
                && item.get("type").and_then(|v| v.as_str()) == Some("function_call")
            {
                let idx = val
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize)
                    .or_else(|| {
                        item.get("id")
                            .and_then(|v| v.as_str())
                            .and_then(|id| item_id_to_index.get(id).copied())
                    })
                    .unwrap_or(partial_calls.len());
                let entry = partial_calls.entry(idx).or_default();
                if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                    entry.call_id = call_id.to_string();
                }
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    entry.name = name.to_string();
                }
                if let Some(args) = item.get("arguments").and_then(|v| v.as_str()) {
                    entry.arguments = args.to_string();
                }
            }
        }
        "response.completed" => {
            if let Some(u) = val.get("response").and_then(|r| r.get("usage")) {
                usage.input_tokens = u
                    .get("input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(usage.input_tokens);
                usage.output_tokens = u
                    .get("output_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(usage.output_tokens);
                usage.cache_read_tokens = u
                    .get("input_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(usage.cache_read_tokens);
            }
        }
        "response.failed" | "error" => {
            let msg = val
                .get("response")
                .and_then(|r| r.get("error"))
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .or_else(|| {
                    val.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                })
                .or_else(|| val.get("message").and_then(|m| m.as_str()))
                .unwrap_or("ChatGPT Responses stream failed");
            bail!("{msg}");
        }
        _ => {}
    }

    Ok(())
}

fn resolve_call_index(
    val: &Value,
    item_id_to_index: &HashMap<String, usize>,
    fallback: usize,
) -> usize {
    if let Some(idx) = val.get("output_index").and_then(|v| v.as_u64()) {
        return idx as usize;
    }
    if let Some(item_id) = val.get("item_id").and_then(|v| v.as_str())
        && let Some(&idx) = item_id_to_index.get(item_id)
    {
        return idx;
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_and_authorize_url_are_well_formed() {
        let pkce = PkceChallenge::generate().unwrap();
        assert!(!pkce.verifier.is_empty());
        assert!(!pkce.challenge.is_empty());
        assert_ne!(pkce.verifier, pkce.challenge);
        let url = build_authorize_url(&pkce);
        assert!(url.starts_with(CHATGPT_AUTH_URL));
        assert!(url.contains("client_id=app_EMoamEEZ73f0CkXaXp7hrann"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("codex_cli_simplified_flow=true"));
    }

    #[test]
    fn extracts_code_from_callback_url_and_validates_state() {
        let code = extract_code_from_callback(
            "http://localhost:1455/auth/callback?code=ac_12345&state=st_ok",
            Some("st_ok"),
        )
        .unwrap();
        assert_eq!(code, "ac_12345");

        let err = extract_code_from_callback(
            "http://localhost:1455/auth/callback?code=ac_12345&state=wrong",
            Some("st_ok"),
        );
        assert!(err.is_err());

        let bare = extract_code_from_callback("ac_direct_code", Some("st_ok")).unwrap();
        assert_eq!(bare, "ac_direct_code");
    }

    #[test]
    fn extracts_chatgpt_account_id_from_jwt_claim() {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let payload = URL_SAFE_NO_PAD.encode(
            r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct_xyz_123"}}"#,
        );
        let jwt = format!("{header}.{payload}.sig");
        assert_eq!(
            extract_chatgpt_account_id(&jwt).as_deref(),
            Some("acct_xyz_123")
        );
    }

    #[test]
    fn responses_sse_parses_text_tool_calls_and_usage() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut full = String::new();
        let mut calls = BTreeMap::new();
        let mut ids = HashMap::new();
        let mut usage = TokenUsage::default();

        let events = [
            r#"{"type":"response.output_text.delta","delta":"Checking "}"#,
            r#"{"type":"response.output_text.delta","delta":"file."}"#,
            r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read_file","arguments":""}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"{\"path\":"}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"\"src/lib.rs\"}"}"#,
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":25,"input_tokens_details":{"cached_tokens":40}}}}"#,
        ];
        for ev in events {
            process_responses_event(None, ev, &tx, &mut full, &mut calls, &mut ids, &mut usage)
                .unwrap();
        }

        assert_eq!(full, "Checking file.");
        assert_eq!(rx.try_recv().unwrap(), "Checking ");
        assert_eq!(rx.try_recv().unwrap(), "file.");
        assert_eq!(calls.len(), 1);
        let c = calls.get(&1).unwrap();
        assert_eq!(c.call_id, "call_1");
        assert_eq!(c.name, "read_file");
        assert_eq!(c.arguments, r#"{"path":"src/lib.rs"}"#);
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 25);
        assert_eq!(usage.cache_read_tokens, 40);
    }
}
