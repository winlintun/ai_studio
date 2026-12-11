use crate::protocol::{
    CoreError, CoreResult, Message, ProviderChunk, Role, ToolCall, ToolDefinition,
};
use crate::provider::{LlmProvider, ModelInfo};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct OpenAiCompatProvider {
    base_url: String,
    api_key: Option<String>,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        Self {
            base_url,
            api_key,
            client: reqwest::Client::new(),
        }
    }

    fn map_messages(messages: &[Message]) -> Vec<Value> {
        messages
            .iter()
            .map(|m| match m.role {
                Role::System => json!({ "role": "system", "content": m.content }),
                Role::User => json!({ "role": "user", "content": m.content }),
                Role::Assistant => {
                    if m.tool_calls.is_empty() {
                        json!({ "role": "assistant", "content": m.content })
                    } else {
                        let calls: Vec<Value> = m
                            .tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments.to_string()
                                    }
                                })
                            })
                            .collect();
                        json!({
                            "role": "assistant",
                            "content": m.content,
                            "tool_calls": calls
                        })
                    }
                }
                Role::Tool => json!({
                    "role": "tool",
                    "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                    "content": m.content
                }),
            })
            .collect()
    }

    fn map_tools(tools: &[ToolDefinition]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters
                    }
                })
            })
            .collect()
    }

    async fn send_chat_request(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> CoreResult<reqwest::Response> {
        let mut body = json!({
            "model": model,
            "messages": Self::map_messages(messages),
            "stream": true
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(Self::map_tools(tools));
        }

        let url = format!("{}/chat/completions", self.base_url);
        let mut req = self.client.post(&url).json(&body);
        if let Some(ref key) = self.api_key {
            if !key.trim().is_empty() {
                req = req.bearer_auth(key);
            }
        }
        Ok(req.send().await?)
    }
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn provider_name(&self) -> &'static str {
        "openai_compat"
    }

    async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
        let url = format!("{}/models", self.base_url);
        let mut req = self.client.get(&url);
        if let Some(ref key) = self.api_key {
            if !key.trim().is_empty() {
                req = req.bearer_auth(key);
            }
        }
        let resp = req.send().await?;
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
        if let Some(arr) = payload.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        provider: "openai_compat".to_string(),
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
        let mut resp = self.send_chat_request(model, messages, tools).await?;
        if !resp.status().is_success() && !tools.is_empty() {
            let status = resp.status().as_u16();
            let err_body = resp.text().await.unwrap_or_default();
            // Auto-fallback without tools when upstream rejects tool schemas.
            if status == 400 || status == 422 || status == 500 {
                resp = self.send_chat_request(model, messages, &[]).await?;
                if !resp.status().is_success() {
                    let retry_status = resp.status().as_u16();
                    let retry_body = resp.text().await.unwrap_or_default();
                    return Err(CoreError::Provider {
                        status: retry_status,
                        message: format!(
                            "Initial tool request failed ({status}: {err_body}); fallback failed: {retry_body}"
                        ),
                    });
                }
            } else {
                return Err(CoreError::Provider {
                    status,
                    message: err_body,
                });
            }
        } else if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(CoreError::Provider {
                status,
                message: err_body,
            });
        }

        let mut buffer = String::new();
        let mut partials: BTreeMap<usize, PartialToolCall> = BTreeMap::new();

        while let Some(bytes) = resp.chunk().await? {
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_string();
                buffer.drain(..=pos);
                if line.is_empty() || !line.starts_with("data:") {
                    continue;
                }
                let data = line.trim_start_matches("data:").trim();
                if data == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(data) else {
                    continue;
                };

                if let Some(usage) = val.get("usage") {
                    let prompt_tokens = usage
                        .get("prompt_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let completion_tokens = usage
                        .get("completion_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let _ = tx
                        .send(ProviderChunk::Usage {
                            prompt_tokens,
                            completion_tokens,
                        })
                        .await;
                }

                if let Some(delta) = val
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                {
                    if let Some(reasoning) = delta
                        .get("reasoning_content")
                        .or_else(|| delta.get("reasoning"))
                        .and_then(|v| v.as_str())
                    {
                        if !reasoning.is_empty() {
                            let _ = tx
                                .send(ProviderChunk::ThoughtDelta {
                                    text: reasoning.to_string(),
                                })
                                .await;
                        }
                    }

                    if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
                        if !content.is_empty() {
                            let _ = tx
                                .send(ProviderChunk::TextDelta {
                                    text: content.to_string(),
                                })
                                .await;
                        }
                    }

                    if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                        for tc in tcs {
                            let idx =
                                tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let entry = partials.entry(idx).or_default();
                            if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                                entry.id = id.to_string();
                            }
                            if let Some(func) = tc.get("function") {
                                if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                    entry.name.push_str(name);
                                }
                                if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                                    entry.arguments.push_str(args);
                                }
                            }
                        }
                    }
                }
            }
        }

        for (idx, partial) in partials {
            if partial.name.is_empty() {
                continue;
            }
            let id = if partial.id.is_empty() {
                format!("call_{idx}")
            } else {
                partial.id
            };
            let arguments =
                serde_json::from_str::<Value>(&partial.arguments).unwrap_or_else(|_| json!({}));
            let _ = tx
                .send(ProviderChunk::ToolCall {
                    call: ToolCall {
                        id,
                        name: partial.name,
                        arguments,
                    },
                })
                .await;
        }

        let _ = tx.send(ProviderChunk::Done).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn openai_stream_parses_reasoning_text_and_tool_fallback() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |axum::Json(body): axum::Json<Value>| {
                let c = calls_clone.fetch_add(1, Ordering::SeqCst);
                async move {
                    // Simulate backend rejecting tools on first call, succeeding on retry without tools.
                    if c == 0 && body.get("tools").is_some() {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            "{\"error\":\"tools unsupported\"}",
                        );
                    }
                    let sse = concat!(
                        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking...\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"World\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (axum::http::StatusCode::OK, sse)
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let provider = OpenAiCompatProvider::new(format!("http://{addr}/v1"), None);
        let (tx, mut rx) = mpsc::channel(16);
        let tools = vec![ToolDefinition {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: json!({"type":"object"}),
        }];

        provider
            .chat_stream("qwen", &[Message::user("hi")], &tools, tx)
            .await
            .unwrap();

        let mut thought = String::new();
        let mut text = String::new();
        while let Some(chunk) = rx.recv().await {
            match chunk {
                ProviderChunk::ThoughtDelta { text: t } => thought.push_str(&t),
                ProviderChunk::TextDelta { text: t } => text.push_str(&t),
                _ => {}
            }
        }
        assert_eq!(thought, "thinking...");
        assert_eq!(text, "Hello World");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
