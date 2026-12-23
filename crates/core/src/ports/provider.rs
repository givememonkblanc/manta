use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::types::{Message, TokenUsage, ToolCall, ToolDefinition};

// Per-future scopes keep concurrent ACP sessions and overlapping model attempts separate.
tokio::task_local! {
    pub static TURN_TRACE: uuid::Uuid;
    pub(crate) static REQUEST_IDS: std::cell::RefCell<Vec<uuid::Uuid>>;
}

/// Allocate a distinct ledger key for each HTTP send, including transport retries.
pub fn remora_request() -> Option<(uuid::Uuid, uuid::Uuid)> {
    let trace = TURN_TRACE.try_with(|id| *id).ok()?;
    let request = uuid::Uuid::new_v4();
    let _ = REQUEST_IDS.try_with(|ids| ids.borrow_mut().push(request));
    Some((trace, request))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthToken {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_at_epoch_secs: u64,
    #[serde(default)]
    pub account_id: Option<String>,
}

impl OAuthToken {
    pub fn is_expiring_soon(&self, leeway_secs: u64) -> bool {
        if self.expires_at_epoch_secs == 0 {
            return false;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_add(leeway_secs) >= self.expires_at_epoch_secs
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    OpenAi,
    ChatGpt,
    Anthropic,
    Gemini,
    Ollama,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::ChatGpt => "chatgpt",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-4o",
            Self::ChatGpt => "gpt-5.3-codex",
            Self::Anthropic => "claude-sonnet-4-20250514",
            Self::Gemini => "gemini-2.5-flash",
            Self::Ollama => "qwen2.5-coder:7b",
        }
    }

    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::ChatGpt => "https://chatgpt.com/backend-api/codex",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Gemini => "https://generativelanguage.googleapis.com",
            Self::Ollama => "http://localhost:11434/v1",
        }
    }
}

impl FromStr for ProviderKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" | "openrouter" | "openai-compat" => Ok(Self::OpenAi),
            "chatgpt" | "chatgpt-oauth" | "openai-oauth" => Ok(Self::ChatGpt),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "gemini" | "google" => Ok(Self::Gemini),
            "ollama" | "local" => Ok(Self::Ollama),
            other => bail!(
                "Unsupported provider '{}'. Choose one of: chatgpt, openai, anthropic, gemini, ollama",
                other
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub model: String,
    pub api_key: String,
    pub base_url: String,
    pub max_tokens: u32,
    pub prompt_caching: bool,
    pub oauth: Option<OAuthToken>,
}

impl ProviderConfig {
    pub fn new(kind: ProviderKind, api_key: impl Into<String>) -> Self {
        Self {
            kind,
            model: kind.default_model().to_string(),
            api_key: api_key.into(),
            base_url: kind.default_base_url().to_string(),
            max_tokens: 8192,
            prompt_caching: true,
            oauth: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;
    fn model(&self) -> &str;

    async fn stream_chat(
        &self,
        system_prompt: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        delta_tx: mpsc::UnboundedSender<String>,
    ) -> Result<ChatResponse>;
}

/// A malformed batch was rejected before dispatch. Keep usage but never retain raw arguments.
#[derive(Debug)]
pub struct InvalidToolBatch(pub TokenUsage);

impl std::fmt::Display for InvalidToolBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Invalid tool batch: every call needs a name and a JSON object of arguments")
    }
}

impl std::error::Error for InvalidToolBatch {}

impl InvalidToolBatch {
    pub fn parse(name: &str, raw: &str, usage: &TokenUsage) -> Result<serde_json::Value> {
        let invalid = || Self(usage.clone());
        if name.trim().is_empty() {
            return Err(invalid().into());
        }
        if raw.trim().is_empty() {
            return Ok(serde_json::json!({}));
        }
        let value: serde_json::Value = serde_json::from_str(raw).map_err(|_| invalid())?;
        if !value.is_object() {
            return Err(invalid().into());
        }
        Ok(value)
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    #[test]
    fn invalid_calls_retain_usage_without_disclosing_arguments() {
        let usage = TokenUsage {
            output_tokens: 6,
            ..Default::default()
        };
        for (name, args) in [
            (" ", "{}"),
            ("tool", "null"),
            ("tool", "[]"),
            ("tool", "private-input"),
        ] {
            let err = InvalidToolBatch::parse(name, args, &usage).unwrap_err();
            assert_eq!(
                err.downcast_ref::<InvalidToolBatch>()
                    .unwrap()
                    .0
                    .output_tokens,
                6
            );
            assert!(!format!("{err:?}").contains("private-input"));
        }
        for args in ["", "{}"] {
            assert_eq!(
                InvalidToolBatch::parse("tool", args, &usage).unwrap(),
                serde_json::json!({})
            );
        }
    }
}
