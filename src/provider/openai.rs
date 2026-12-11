//! OpenAI-compatible backend (`/v1/chat/completions`).
//!
//! Works with llama.cpp `llama-server`, our own server mode, LM Studio, and
//! any other OpenAI-style endpoint.

use super::{
    next_call_id, ChatRequest, ChatResponse, LlmProvider, Message, ProviderError, ToolCall,
};
use serde_json::{json, Value};

pub struct OpenAiCompatClient {
    pub base_url: String,
    pub api_key: Option<String>,
    http: reqwest::Client,
}

impl OpenAiCompatClient {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        // Timeouts (Round 2 audit 3.5): 5s to connect, 10 min for long local
        // generations — a hung LAN peer must not freeze the GUI forever.
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(600))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.into(),
            api_key,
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
                // OpenAI format: `arguments` is a JSON *string*.
                v["tool_calls"] = Value::Array(
                    m.tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": {"name": tc.name, "arguments": tc.arguments.to_string()},
                            })
                        })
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
            // `arguments` arrives as a JSON string; parse it back to a value.
            let arguments = match func.get("arguments") {
                Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                Some(other) => other.clone(),
                None => json!({}),
            };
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
                arguments,
            });
        }
    }
    out
}

#[async_trait::async_trait]
impl LlmProvider for OpenAiCompatClient {
    fn name(&self) -> &str {
        "openai-compat"
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let mut body = json!({
            "model": req.model,
            "messages": encode_messages(&req.messages),
            "stream": false,
        });
        // A-4: forward sampling parameters when set.
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(t) = req.top_p {
            body["top_p"] = json!(t);
        }
        if let Some(m) = req.max_tokens {
            body["max_tokens"] = json!(m);
        }
        if !req.stop.is_empty() {
            body["stop"] = json!(req.stop);
        }
        if let Some(tools) = encode_tools(req) {
            body["tools"] = Value::Array(tools);
        }

        let url = format!(
            "{}/v1/chat/completions",
            self.base_url.trim_end_matches('/')
        );
        let mut request = self.http.post(url).json(&body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let resp = request.send().await?.error_for_status()?;
        let v: Value = resp.json().await?;

        let msg = v
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .ok_or_else(|| ProviderError::BadResponse("missing `choices[0].message`".into()))?;
        Ok(ChatResponse {
            content: msg
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_calls: parse_tool_calls(msg),
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let url = format!("{}/v1/models", self.base_url.trim_end_matches('/'));
        let mut request = self.http.get(url);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let resp = request.send().await?.error_for_status()?;
        let v: Value = resp.json().await?;
        let data = v
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| ProviderError::BadResponse("missing `data` array".into()))?;
        Ok(data
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
            .collect())
    }
}
