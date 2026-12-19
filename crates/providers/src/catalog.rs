use rustcode_core::{ProviderKind, TokenUsage};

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
    if lower.contains("gemini-2.5-pro") {
        return Some(ModelInfo {
            provider: ProviderKind::Gemini,
            id: "gemini-2.5-pro",
            context_window: 1_000_000,
            input_cost_per_million: 1.25,
            output_cost_per_million: 10.0,
            cache_read_cost_per_million: 0.31,
        });
    }
    if lower.contains("gemini-2.5") || lower.contains("gemini-2.0") {
        return Some(ModelInfo {
            provider: ProviderKind::Gemini,
            id: "gemini-flash",
            context_window: 1_000_000,
            input_cost_per_million: 0.15,
            output_cost_per_million: 0.60,
            cache_read_cost_per_million: 0.04,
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
}
