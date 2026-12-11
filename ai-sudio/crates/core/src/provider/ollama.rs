use crate::protocol::{
    CoreError, CoreResult, Message, ProviderChunk, Role, ToolCall, ToolDefinition,
};
use crate::provider::{LlmProvider, ModelInfo};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct OllamaProvider {
    base_url: String,
    client: reqwest::Client,
}

impl OllamaProvider {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            client: reqwest::Client::new(),
        }
    }

    fn map_messages(messages: &[Message]) -> Vec<Value> {
        messages
            .iter()
            .map(|m| match m.role {
                Role::System => json!({ "role": "system", "content": m.content }),
                Role::User => json!({ "role": "user", "content": m.content }),
                Role::Assistant => json!({ "role": "assistant", "content": m.content }),
                Role::Tool => json!({ "role": "tool", "content": m.content }),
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

    async fn send_chat(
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
        let url = format!("{}/api/chat", self.base_url);
        Ok(self.client.post(&url).json(&body).send().await?)
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn provider_name(&self) -> &'static str {
        "ollama"
    }

    async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
        let url = format!("{}/api/tags", self.base_url);
        let resp = self.client.get(&url).send().await?;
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
                    models.push(ModelInfo {
                        id: name.to_string(),
                        provider: "ollama".to_string(),
                        size_bytes: item.get("size").and_then(|v| v.as_u64()),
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
        let mut resp = self.send_chat(model, messages, tools).await?;
        if !resp.status().is_success() && !tools.is_empty() {
            let status = resp.status().as_u16();
            let err_body = resp.text().await.unwrap_or_default();
            if status == 400 || status == 500 {
                resp = self.send_chat(model, messages, &[]).await?;
                if !resp.status().is_success() {
                    let retry_status = resp.status().as_u16();
                    let retry_body = resp.text().await.unwrap_or_default();
                    return Err(CoreError::Provider {
                        status: retry_status,
                        message: format!(
                            "Ollama tools error ({status}: {err_body}); fallback failed: {retry_body}"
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
        let mut call_counter = 0usize;

        while let Some(bytes) = resp.chunk().await? {
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_string();
                buffer.drain(..=pos);
                if line.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(msg) = val.get("message") {
                    if let Some(thinking) = msg.get("thinking").and_then(|v| v.as_str()) {
                        if !thinking.is_empty() {
                            let _ = tx
                                .send(ProviderChunk::ThoughtDelta {
                                    text: thinking.to_string(),
                                })
                                .await;
                        }
                    }
                    if let Some(content) = msg.get("content").and_then(|v| v.as_str()) {
                        if !content.is_empty() {
                            let _ = tx
                                .send(ProviderChunk::TextDelta {
                                    text: content.to_string(),
                                })
                                .await;
                        }
                    }
                    if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                        for tc in tcs {
                            if let Some(func) = tc.get("function") {
                                if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                    call_counter += 1;
                                    let arguments =
                                        func.get("arguments").cloned().unwrap_or_else(|| json!({}));
                                    let _ = tx
                                        .send(ProviderChunk::ToolCall {
                                            call: ToolCall {
                                                id: format!("ollama_call_{call_counter}"),
                                                name: name.to_string(),
                                                arguments,
                                            },
                                        })
                                        .await;
                                }
                            }
                        }
                    }
                }
                if val.get("done").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let prompt_tokens = val
                        .get("prompt_eval_count")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let completion_tokens =
                        val.get("eval_count").and_then(|v| v.as_u64()).unwrap_or(0);
                    if prompt_tokens > 0 || completion_tokens > 0 {
                        let _ = tx
                            .send(ProviderChunk::Usage {
                                prompt_tokens,
                                completion_tokens,
                            })
                            .await;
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn ollama_handles_500_tools_fallback_and_ndjson() {
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        let app = Router::new().route(
            "/api/chat",
            post(move |axum::Json(body): axum::Json<Value>| {
                let n = c2.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 && body.get("tools").is_some() {
                        return (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            "{\"error\":\"does not support tools\"}",
                        );
                    }
                    let ndjson = concat!(
                        "{\"message\":{\"role\":\"assistant\",\"thinking\":\"plan\",\"content\":\"ok\"},\"done\":false}\n",
                        "{\"message\":{\"role\":\"assistant\",\"content\":\"!\"},\"done\":true,\"prompt_eval_count\":10,\"eval_count\":5}\n"
                    );
                    (axum::http::StatusCode::OK, ndjson)
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let p = OllamaProvider::new(format!("http://{addr}"));
        let (tx, mut rx) = mpsc::channel(16);
        let tools = vec![ToolDefinition {
            name: "list_dir".into(),
            description: "List".into(),
            parameters: json!({"type":"object"}),
        }];
        p.chat_stream("llama3", &[Message::user("hi")], &tools, tx)
            .await
            .unwrap();

        let mut text = String::new();
        let mut thought = String::new();
        while let Some(c) = rx.recv().await {
            match c {
                ProviderChunk::TextDelta { text: t } => text.push_str(&t),
                ProviderChunk::ThoughtDelta { text: t } => thought.push_str(&t),
                _ => {}
            }
        }
        assert_eq!(thought, "plan");
        assert_eq!(text, "ok!");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
