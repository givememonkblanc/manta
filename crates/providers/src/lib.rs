pub mod catalog;
pub mod clients;
pub mod transport;

// Re-export module paths for clean, backwards-compatible imports.
pub use clients::{anthropic, gemini, openai};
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
    match config.kind {
        ProviderKind::OpenAi | ProviderKind::Ollama => {
            Arc::new(openai::OpenAiProvider::new(config))
        }
        ProviderKind::Anthropic => Arc::new(anthropic::AnthropicProvider::new(config)),
        ProviderKind::Gemini => Arc::new(gemini::GeminiProvider::new(config)),
    }
}
