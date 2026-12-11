//! LLM provider layer (供應層) — Ollama + OpenAI-compatible backends.
//!
//! All backends implement [`LlmProvider`] so the agent loop is backend-agnostic.

pub mod gguf;
pub mod hf;
pub mod ollama;
pub mod openai;

use serde::{Deserialize, Serialize};

/// Chat role (角色).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// A single conversation message.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Tool calls requested by the assistant (assistant messages only).
    pub tool_calls: Vec<ToolCall>,
    /// Which tool call this result answers (tool messages only).
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
        }
    }
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

/// Tool definition advertised to the model (工具定義).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the `arguments` object.
    pub parameters: serde_json::Value,
}

/// A concrete tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// One round-trip request to a provider.
#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// Sampling parameters forwarded by server mode (Round 3 audit A-4).
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: Option<u64>,
    pub stop: Vec<String>,
}

/// One round-trip response from a provider.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
}

impl ChatResponse {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            tool_calls: Vec::new(),
        }
    }
}

/// Errors from any provider.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("bad response: {0}")]
    BadResponse(String),
    #[error("not implemented yet")]
    NotImplemented,
}

/// Live streaming event emitted by [`LlmProvider::chat_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Incremental assistant text delta.
    Token(String),
}

/// Backend-agnostic chat interface.
#[async_trait::async_trait]
pub trait LlmProvider: Send + Sync {
    /// Human-readable backend name (e.g. "ollama", "openai-compat").
    fn name(&self) -> &str;
    /// Non-streaming chat round-trip.
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError>;
    /// Streaming chat round-trip: emits live [`StreamEvent::Token`] deltas
    /// through `events` and returns the complete assembled [`ChatResponse`].
    async fn chat_stream(
        &self,
        req: &ChatRequest,
        events: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<ChatResponse, ProviderError> {
        let resp = self.chat(req).await?;
        if !resp.content.is_empty() {
            let _ = events.send(StreamEvent::Token(resp.content.clone())).await;
        }
        Ok(resp)
    }
    /// List available model identifiers from the backend (for GUI model picker).
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(Vec::new())
    }
}

/// Blanket impl so `Arc<dyn LlmProvider>` can be used where a provider is expected.
#[async_trait::async_trait]
impl<T: LlmProvider + ?Sized> LlmProvider for std::sync::Arc<T> {
    fn name(&self) -> &str {
        (**self).name()
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        (**self).chat(req).await
    }
    async fn chat_stream(
        &self,
        req: &ChatRequest,
        events: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<ChatResponse, ProviderError> {
        (**self).chat_stream(req, events).await
    }
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        (**self).list_models().await
    }
}

/// Globally unique fallback tool-call id (Round 3 audit B-8): backends that
/// omit ids must never produce duplicates across round-trips.
pub fn next_call_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("call_{}", SEQ.fetch_add(1, Ordering::Relaxed))
}
