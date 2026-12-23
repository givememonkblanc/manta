pub mod catalog;
pub mod clients;
pub mod transport;

// Re-export module paths for clean, backwards-compatible imports.
pub use clients::{anthropic, chatgpt, gemini, openai};
pub use transport::{retry, sse};

use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use rustcode_core::{LlmProvider, ProviderConfig, ProviderKind};

pub(crate) fn build_http_client() -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(120))
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub fn create_provider(config: ProviderConfig) -> Arc<dyn LlmProvider> {
    create_provider_with_oauth_hook(config, None)
}

pub fn create_provider_with_oauth_hook(
    config: ProviderConfig,
    on_refresh: Option<chatgpt::TokenRefreshHook>,
) -> Arc<dyn LlmProvider> {
    match config.kind {
        ProviderKind::OpenAi | ProviderKind::Ollama => {
            Arc::new(openai::OpenAiProvider::new(config))
        }
        ProviderKind::ChatGpt => {
            let mut provider = chatgpt::ChatGptProvider::new(config);
            if let Some(hook) = on_refresh {
                provider = provider.with_refresh_hook(hook);
            }
            Arc::new(provider)
        }
        ProviderKind::Anthropic => Arc::new(anthropic::AnthropicProvider::new(config)),
        ProviderKind::Gemini => Arc::new(gemini::GeminiProvider::new(config)),
    }
}
