use std::time::Duration;

use rustcode_core::{ProviderConfig, ProviderKind, TokenUsage};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct ModelInfo {
    pub provider: ProviderKind,
    pub id: &'static str,
    pub context_window: usize,
    /// USD per 1M input tokens.
    pub input_cost_per_million: f64,
    /// USD per 1M output tokens.
    pub output_cost_per_million: f64,
    /// USD per 1M cached-read input tokens.
    pub cache_read_cost_per_million: f64,
}

impl ModelInfo {
    pub fn estimate_cost_usd(&self, usage: &TokenUsage) -> f64 {
        let non_cached_in = usage
            .input_tokens
            .saturating_sub(usage.cache_read_tokens)
            .saturating_sub(usage.cache_creation_tokens) as f64;
        let cached_read = usage.cache_read_tokens as f64;
        let cached_write = usage.cache_creation_tokens as f64;
        let out = usage.output_tokens as f64;

        (non_cached_in * self.input_cost_per_million
            + cached_read * self.cache_read_cost_per_million
            + cached_write * (self.input_cost_per_million * 1.25)
            + out * self.output_cost_per_million)
            / 1_000_000.0
    }
}

fn matches_model_token(lower: &str, token: &str) -> bool {
    lower == token
        || lower.starts_with(&format!("{token}-"))
        || lower.starts_with(&format!("{token}/"))
        || lower.contains(&format!("/{token}"))
}

/// Built-in catalog of common model specs (context windows and pricing).
pub fn lookup_model(id: &str) -> Option<ModelInfo> {
    let lower = id.to_ascii_lowercase();
    if lower.contains("claude-opus") {
        return Some(ModelInfo {
            provider: ProviderKind::Anthropic,
            id: "claude-opus",
            context_window: 200_000,
            input_cost_per_million: 15.0,
            output_cost_per_million: 75.0,
            cache_read_cost_per_million: 1.5,
        });
    }
    if lower.contains("claude-sonnet") || lower.contains("claude-3-7") {
        return Some(ModelInfo {
            provider: ProviderKind::Anthropic,
            id: "claude-sonnet",
            context_window: 200_000,
            input_cost_per_million: 3.0,
            output_cost_per_million: 15.0,
            cache_read_cost_per_million: 0.3,
        });
    }
    if lower.contains("claude-haiku") {
        return Some(ModelInfo {
            provider: ProviderKind::Anthropic,
            id: "claude-haiku",
            context_window: 200_000,
            input_cost_per_million: 0.8,
            output_cost_per_million: 4.0,
            cache_read_cost_per_million: 0.08,
        });
    }
    if lower.contains("gemini-4") || lower.contains("gemini-2.5-pro") {
        return Some(ModelInfo {
            provider: ProviderKind::Gemini,
            id: "gemini-pro",
            context_window: 1_000_000,
            input_cost_per_million: 1.25,
            output_cost_per_million: 10.0,
            cache_read_cost_per_million: 0.31,
        });
    }
    if lower.contains("gemini-3.5") || lower.contains("flash-lite") {
        return Some(ModelInfo {
            provider: ProviderKind::Gemini,
            id: "gemini-flash-lite",
            context_window: 1_000_000,
            input_cost_per_million: 0.25,
            output_cost_per_million: 1.50,
            cache_read_cost_per_million: 0.06,
        });
    }
    if lower.contains("gemini-2.5") || lower.contains("gemini-2.0") || lower.contains("gemini") {
        return Some(ModelInfo {
            provider: ProviderKind::Gemini,
            id: "gemini-flash",
            context_window: 1_000_000,
            input_cost_per_million: 0.15,
            output_cost_per_million: 0.60,
            cache_read_cost_per_million: 0.04,
        });
    }
    if lower.contains("deepseek") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "deepseek",
            context_window: 128_000,
            input_cost_per_million: 0.28,
            output_cost_per_million: 0.42,
            cache_read_cost_per_million: 0.07,
        });
    }
    if lower == "remora-gate"
        || lower.ends_with("-auto")
        || lower.starts_with("coding-")
        || lower == "remora/auto"
    {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "remora-gate",
            context_window: 200_000,
            input_cost_per_million: 0.90,
            output_cost_per_million: 4.50,
            cache_read_cost_per_million: 0.22,
        });
    }
    if lower.contains("gpt-4o-mini") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "gpt-4o-mini",
            context_window: 128_000,
            input_cost_per_million: 0.15,
            output_cost_per_million: 0.60,
            cache_read_cost_per_million: 0.075,
        });
    }
    if lower.contains("gpt-4.1") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "gpt-4.1",
            context_window: 1_000_000,
            input_cost_per_million: 2.0,
            output_cost_per_million: 8.0,
            cache_read_cost_per_million: 0.5,
        });
    }
    if matches_model_token(&lower, "o4-mini") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "o4-mini",
            context_window: 200_000,
            input_cost_per_million: 1.1,
            output_cost_per_million: 4.4,
            cache_read_cost_per_million: 0.275,
        });
    }
    if matches_model_token(&lower, "o3") || matches_model_token(&lower, "o4") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "o3",
            context_window: 200_000,
            input_cost_per_million: 2.0,
            output_cost_per_million: 8.0,
            cache_read_cost_per_million: 0.5,
        });
    }
    if lower.contains("gpt-5") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "gpt-5",
            context_window: 272_000,
            input_cost_per_million: 2.5,
            output_cost_per_million: 15.0,
            cache_read_cost_per_million: 0.625,
        });
    }
    if lower.contains("gpt-4o") {
        return Some(ModelInfo {
            provider: ProviderKind::OpenAi,
            id: "gpt-4o",
            context_window: 128_000,
            input_cost_per_million: 2.5,
            output_cost_per_million: 10.0,
            cache_read_cost_per_million: 1.25,
        });
    }
    None
}

pub fn estimate_usage_cost_usd(model_id: &str, usage: &TokenUsage) -> Option<f64> {
    lookup_model(model_id).map(|m| m.estimate_cost_usd(usage))
}

pub fn fallback_models(kind: ProviderKind) -> &'static [&'static str] {
    match kind {
        ProviderKind::OpenAi => &["gpt-4o", "gpt-4o-mini", "gpt-4.1", "o4-mini", "o3"],
        ProviderKind::ChatGpt => &[
            "gpt-5.3-codex",
            "gpt-5.4",
            "gpt-5.2-codex",
            "gpt-5.1-codex-mini",
        ],
        ProviderKind::Anthropic => &[
            "claude-sonnet-4-20250514",
            "claude-opus-4-20250514",
            "claude-3-7-sonnet-20250219",
            "claude-3-5-haiku-20241022",
        ],
        ProviderKind::Gemini => &["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.0-flash"],
        ProviderKind::Ollama => &[
            "qwen2.5-coder:7b",
            "qwen2.5-coder:14b",
            "deepseek-r1:8b",
            "llama3.1:8b",
        ],
    }
}

fn parse_models_json(kind: ProviderKind, body: &Value) -> Vec<String> {
    match kind {
        ProviderKind::OpenAi
        | ProviderKind::ChatGpt
        | ProviderKind::Ollama
        | ProviderKind::Anthropic => body
            .get("data")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("id").and_then(|id| id.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        ProviderKind::Gemini => body
            .get("models")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|item| {
                        item.get("supportedGenerationMethods")
                            .and_then(|m| m.as_array())
                            .is_none_or(|methods| {
                                methods
                                    .iter()
                                    .any(|m| m.as_str() == Some("generateContent"))
                            })
                    })
                    .filter_map(|item| item.get("name").and_then(|n| n.as_str()))
                    .map(|name| name.strip_prefix("models/").unwrap_or(name).trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn dedup_with_current(mut models: Vec<String>, current: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(models.len() + 1);
    let current = current.trim();
    if !current.is_empty() && !models.iter().any(|m| m == current) {
        out.push(current.to_string());
    }
    for m in models.drain(..) {
        if !m.is_empty() && !out.iter().any(|existing| existing == &m) {
            out.push(m);
        }
    }
    out
}

/// Fetches available model IDs from the configured provider endpoint (with a short timeout),
/// falling back to the built-in catalog when offline or unsupported.
pub async fn list_available_models(cfg: &ProviderConfig) -> Vec<String> {
    let fetched = fetch_live_models(cfg).await.unwrap_or_default();
    let base = if fetched.is_empty() {
        fallback_models(cfg.kind)
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        fetched
    };
    dedup_with_current(base, &cfg.model)
}

async fn fetch_live_models(cfg: &ProviderConfig) -> Option<Vec<String>> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    let base = cfg.base_url.trim_end_matches('/');

    let req = match cfg.kind {
        ProviderKind::OpenAi | ProviderKind::Ollama => {
            let mut r = client.get(format!("{base}/models"));
            if !cfg.api_key.is_empty() {
                r = r.bearer_auth(&cfg.api_key);
            }
            r
        }
        ProviderKind::ChatGpt => return None,
        ProviderKind::Anthropic => {
            if cfg.api_key.is_empty() {
                return None;
            }
            client
                .get(format!("{base}/v1/models"))
                .header("x-api-key", &cfg.api_key)
                .header("anthropic-version", "2023-06-01")
        }
        ProviderKind::Gemini => {
            if cfg.api_key.is_empty() {
                return None;
            }
            client
                .get(format!("{base}/v1beta/models"))
                .query(&[("key", cfg.api_key.as_str())])
        }
    };

    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    Some(parse_models_json(cfg.kind, &body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_estimation_accounts_for_cached_reads_and_writes() {
        let usage = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 100_000,
            cache_read_tokens: 600_000,
            cache_creation_tokens: 200_000,
        };
        // Claude Sonnet: 200k * $3 + 600k * $0.3 + 200k * $3.75 + 100k * $15
        //              = 0.6 + 0.18 + 0.75 + 1.5 = $3.03
        let cost = estimate_usage_cost_usd("claude-sonnet-4-20250514", &usage).unwrap();
        assert!((cost - 3.03).abs() < 1e-6);
        assert!(lookup_model("foo3-local").is_none());
        assert_eq!(lookup_model("o3-mini").unwrap().id, "o3");
    }

    #[test]
    fn parses_provider_model_lists_and_keeps_current_model() {
        let openai = serde_json::json!({
            "data": [{"id": "gpt-4o"}, {"id": "gpt-4.1"}, {"id": "gpt-4o"}]
        });
        assert_eq!(
            dedup_with_current(parse_models_json(ProviderKind::OpenAi, &openai), "custom-llm"),
            vec!["custom-llm", "gpt-4o", "gpt-4.1"]
        );

        let gemini = serde_json::json!({
            "models": [
                {"name": "models/gemini-2.5-pro", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/embedding-001", "supportedGenerationMethods": ["embedContent"]}
            ]
        });
        assert_eq!(
            parse_models_json(ProviderKind::Gemini, &gemini),
            vec!["gemini-2.5-pro"]
        );
    }
}
