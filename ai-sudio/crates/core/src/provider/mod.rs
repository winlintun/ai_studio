pub mod gemini;
pub mod gguf;
pub mod hf;
pub mod ollama;
pub mod openai;

use crate::config::{AppConfig, ProviderKind};
use crate::protocol::{CoreResult, Message, ProviderChunk, ToolDefinition};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;

    async fn list_models(&self) -> CoreResult<Vec<ModelInfo>>;

    async fn chat_stream(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        tx: mpsc::Sender<ProviderChunk>,
    ) -> CoreResult<()>;
}

pub fn build_provider(cfg: &AppConfig) -> Arc<dyn LlmProvider> {
    match cfg.provider {
        ProviderKind::Ollama => Arc::new(ollama::OllamaProvider::new(&cfg.ollama_url)),
        ProviderKind::OpenAiCompat => Arc::new(openai::OpenAiCompatProvider::new(
            &cfg.openai_base_url,
            cfg.openai_api_key.clone(),
        )),
        ProviderKind::Gemini => Arc::new(gemini::GeminiProvider::new(
            &cfg.gemini_base_url,
            cfg.gemini_api_key.clone().unwrap_or_default(),
        )),
        ProviderKind::Gguf => Arc::new(openai::OpenAiCompatProvider::new(
            format!("http://127.0.0.1:{}/v1", cfg.gguf_port),
            None,
        )),
    }
}
