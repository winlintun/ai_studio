//! Ollama backend (`/api/chat`).

use super::{
    next_call_id, ChatRequest, ChatResponse, LlmProvider, Message, ProviderError, StreamEvent,
    ToolCall,
};
use serde_json::{json, Value};

pub struct OllamaClient {
    pub base_url: String,
    http: reqwest::Client,
}

impl OllamaClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_timeouts(
            base_url,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(600),
        )
    }

    pub fn with_timeouts(
        base_url: impl Into<String>,
        connect_timeout: std::time::Duration,
        timeout: std::time::Duration,
    ) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.into(),
            http,
        }
    }
}

fn encode_messages(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            let mut v = json!({"role": m.role, "content": m.content});
            if !m.tool_calls.is_empty() {
                v["tool_calls"] = Value::Array(
                    m.tool_calls
                        .iter()
                        .map(|tc| json!({"function": {"name": tc.name, "arguments": tc.arguments}}))
                        .collect(),
                );
            }
            if let Some(id) = &m.tool_call_id {
                v["tool_call_id"] = json!(id);
            }
            v
        })
        .collect()
}

fn encode_tools(req: &ChatRequest) -> Option<Vec<Value>> {
    if req.tools.is_empty() {
        return None;
    }
    Some(
        req.tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect(),
    )
}

fn parse_tool_calls(msg: &Value) -> Vec<ToolCall> {
    let mut out = Vec::new();
    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
        for tc in tcs.iter() {
            let func = tc.get("function").cloned().unwrap_or(Value::Null);
            out.push(ToolCall {
                id: tc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(String::from)
                    // B-8: globally unique fallback ids (backend omitted one).
                    .unwrap_or_else(next_call_id),
                name: func
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: func.get("arguments").cloned().unwrap_or_else(|| json!({})),
            });
        }
    }
    out
}

fn build_body(req: &ChatRequest, stream: bool) -> Value {
    let mut body = json!({
        "model": req.model,
        "messages": encode_messages(&req.messages),
        "stream": stream,
    });
    // A-4: forward sampling parameters when set — Ollama reads them from the
    // `options` object, NOT the request root (N-3, Round 4).
    let mut options = json!({});
    if let Some(t) = req.temperature {
        options["temperature"] = json!(t);
    }
    if let Some(t) = req.top_p {
        options["top_p"] = json!(t);
    }
    if let Some(m) = req.max_tokens {
        options["num_predict"] = json!(m);
    }
    if !req.stop.is_empty() {
        options["stop"] = json!(req.stop);
    }
    if options.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
        body["options"] = options;
    }
    if let Some(tools) = encode_tools(req) {
        body["tools"] = Value::Array(tools);
    }
    body
}

#[async_trait::async_trait]
impl LlmProvider for OllamaClient {
    fn name(&self) -> &str {
        "ollama"
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let body = build_body(req, false);
        let url = format!("{}/api/chat", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        let v: Value = resp.json().await?;

        let msg = v
            .get("message")
            .ok_or_else(|| ProviderError::BadResponse("missing `message` field".into()))?;
        Ok(ChatResponse {
            content: msg
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_calls: parse_tool_calls(msg),
        })
    }

    async fn chat_stream(
        &self,
        req: &ChatRequest,
        events: tokio::sync::mpsc::Sender<StreamEvent>,
    ) -> Result<ChatResponse, ProviderError> {
        let body = build_body(req, true);
        let url = format!("{}/api/chat", self.base_url.trim_end_matches('/'));
        let mut resp = self
            .http
            .post(url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;

        let mut content = String::new();
        let mut tool_calls = Vec::new();
        let mut buf: Vec<u8> = Vec::new();

        while let Some(chunk) = resp.chunk().await? {
            buf.extend_from_slice(&chunk);
            while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = buf.drain(..=nl).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(msg) = v.get("message") {
                        if let Some(delta) = msg.get("content").and_then(Value::as_str) {
                            if !delta.is_empty() {
                                content.push_str(delta);
                                let _ = events.send(StreamEvent::Token(delta.to_string())).await;
                            }
                        }
                        tool_calls.extend(parse_tool_calls(msg));
                    }
                }
            }
        }
        // Handle any trailing NDJSON object without a final newline.
        if !buf.is_empty() {
            let line = String::from_utf8_lossy(&buf);
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(msg) = v.get("message") {
                        if let Some(delta) = msg.get("content").and_then(Value::as_str) {
                            if !delta.is_empty() {
                                content.push_str(delta);
                                let _ = events.send(StreamEvent::Token(delta.to_string())).await;
                            }
                        }
                        tool_calls.extend(parse_tool_calls(msg));
                    }
                }
            }
        }

        Ok(ChatResponse {
            content,
            tool_calls,
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let url = format!("{}/api/tags", self.base_url.trim_end_matches('/'));
        let resp = self.http.get(url).send().await?.error_for_status()?;
        let v: Value = resp.json().await?;
        let models = v
            .get("models")
            .and_then(Value::as_array)
            .ok_or_else(|| ProviderError::BadResponse("missing `models` array".into()))?;
        Ok(models
            .iter()
            .filter_map(|m| m.get("name").and_then(Value::as_str).map(String::from))
            .collect())
    }
}
