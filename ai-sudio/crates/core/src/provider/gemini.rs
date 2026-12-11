use crate::protocol::{
    CoreError, CoreResult, Message, ProviderChunk, Role, ToolCall, ToolDefinition,
};
use crate::provider::{LlmProvider, ModelInfo};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct GeminiProvider {
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl GeminiProvider {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            client: reqwest::Client::new(),
        }
    }

    fn build_request_body(messages: &[Message], tools: &[ToolDefinition]) -> Value {
        let mut system_parts = Vec::new();
        let mut contents = Vec::new();

        for m in messages {
            match m.role {
                Role::System => {
                    system_parts.push(json!({ "text": m.content }));
                }
                Role::User => {
                    contents.push(json!({
                        "role": "user",
                        "parts": [{ "text": m.content }]
                    }));
                }
                Role::Assistant => {
                    let mut parts = Vec::new();
                    if !m.content.is_empty() {
                        parts.push(json!({ "text": m.content }));
                    }
                    for tc in &m.tool_calls {
                        parts.push(json!({
                            "functionCall": {
                                "name": tc.name,
                                "args": tc.arguments
                            }
                        }));
                    }
                    if !parts.is_empty() {
                        contents.push(json!({ "role": "model", "parts": parts }));
                    }
                }
                Role::Tool => {
                    let name = m.tool_name.clone().unwrap_or_else(|| "tool".to_string());
                    contents.push(json!({
                        "role": "user",
                        "parts": [{
                            "functionResponse": {
                                "name": name,
                                "response": { "output": m.content }
                            }
                        }]
                    }));
                }
            }
        }

        let mut body = json!({ "contents": contents });
        if !system_parts.is_empty() {
            body["systemInstruction"] = json!({ "parts": system_parts });
        }
        if !tools.is_empty() {
            let decls: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": decls }]);
        }
        body
    }
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    fn provider_name(&self) -> &'static str {
        "gemini"
    }

    async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
        if self.api_key.trim().is_empty() {
            return Err(CoreError::Config("GEMINI_API_KEY is not configured".into()));
        }
        let url = format!("{}/v1beta/models", self.base_url);
        let resp = self
            .client
            .get(&url)
            .header("x-goog-api-key", &self.api_key)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Provider {
                status: status.as_u16(),
                message: text,
            });
        }
        let payload: Value = resp.json().await?;
        let mut models = Vec::new();
        if let Some(arr) = payload.get("models").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    let clean = name.trim_start_matches("models/").to_string();
                    models.push(ModelInfo {
                        id: clean,
                        provider: "gemini".to_string(),
                        size_bytes: None,
                    });
                }
            }
        }
        Ok(models)
    }

    async fn chat_stream(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        tx: mpsc::Sender<ProviderChunk>,
    ) -> CoreResult<()> {
        if self.api_key.trim().is_empty() {
            return Err(CoreError::Config("GEMINI_API_KEY is not configured".into()));
        }
        let clean_model = model.trim_start_matches("models/");
        let url = format!(
            "{}/v1beta/models/{clean_model}:streamGenerateContent?alt=sse",
            self.base_url
        );
        let body = Self::build_request_body(messages, tools);

        let mut resp = self
            .client
            .post(&url)
            .header("x-goog-api-key", &self.api_key)
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Provider {
                status: status.as_u16(),
                message: text,
            });
        }

        let mut buffer = String::new();
        let mut call_idx = 0usize;

        while let Some(bytes) = resp.chunk().await? {
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_string();
                buffer.drain(..=pos);
                if !line.starts_with("data:") {
                    continue;
                }
                let data = line.trim_start_matches("data:").trim();
                let Ok(val) = serde_json::from_str::<Value>(data) else {
                    continue;
                };

                if let Some(usage) = val.get("usageMetadata") {
                    let prompt_tokens = usage
                        .get("promptTokenCount")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let completion_tokens = usage
                        .get("candidatesTokenCount")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    if prompt_tokens > 0 || completion_tokens > 0 {
                        let _ = tx
                            .send(ProviderChunk::Usage {
                                prompt_tokens,
                                completion_tokens,
                            })
                            .await;
                    }
                }

                if let Some(parts) = val
                    .get("candidates")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("content"))
                    .and_then(|c| c.get("parts"))
                    .and_then(|p| p.as_array())
                {
                    for part in parts {
                        let is_thought = part
                            .get("thought")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                            if !text.is_empty() {
                                if is_thought {
                                    let _ = tx
                                        .send(ProviderChunk::ThoughtDelta {
                                            text: text.to_string(),
                                        })
                                        .await;
                                } else {
                                    let _ = tx
                                        .send(ProviderChunk::TextDelta {
                                            text: text.to_string(),
                                        })
                                        .await;
                                }
                            }
                        }
                        if let Some(fc) = part.get("functionCall") {
                            if let Some(name) = fc.get("name").and_then(|v| v.as_str()) {
                                call_idx += 1;
                                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                                let _ = tx
                                    .send(ProviderChunk::ToolCall {
                                        call: ToolCall {
                                            id: format!("gemini_call_{call_idx}"),
                                            name: name.to_string(),
                                            arguments: args,
                                        },
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
        }

        let _ = tx.send(ProviderChunk::Done).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn gemini_sse_parses_thoughts_text_and_function_calls() {
        let app = Router::new().route(
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent",
            post(|| async {
                let sse = concat!(
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"analyzing\"}]}}]}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Answer\"}]}}]}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}}}]}}]}\n\n"
                );
                (axum::http::StatusCode::OK, sse)
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let provider = GeminiProvider::new(format!("http://{addr}"), "test-key");
        let (tx, mut rx) = mpsc::channel(16);
        provider
            .chat_stream("gemini-2.5-pro", &[Message::user("check")], &[], tx)
            .await
            .unwrap();

        let mut thought = String::new();
        let mut text = String::new();
        let mut calls = Vec::new();
        while let Some(c) = rx.recv().await {
            match c {
                ProviderChunk::ThoughtDelta { text: t } => thought.push_str(&t),
                ProviderChunk::TextDelta { text: t } => text.push_str(&t),
                ProviderChunk::ToolCall { call } => calls.push(call),
                _ => {}
            }
        }
        assert_eq!(thought, "analyzing");
        assert_eq!(text, "Answer");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
    }
}
