//! TDD tests for the OpenAI-compatible server mode (伺服器模式).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ai_studio_agent::provider::{ChatRequest, ChatResponse, LlmProvider, ProviderError};
use ai_studio_agent::server::{router, ServerConfig};
use serde_json::{json, Value};

struct ScriptedMock {
    queue: Mutex<VecDeque<ChatResponse>>,
    calls: Mutex<Vec<ChatRequest>>,
}

impl ScriptedMock {
    fn new(responses: Vec<ChatResponse>) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedMock {
    fn name(&self) -> &str {
        "scripted"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.calls.lock().unwrap().push(req.clone());
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ProviderError::BadResponse("script exhausted".into()))
    }
}

async fn spawn_server(mock: Arc<ScriptedMock>, cfg: ServerConfig) -> String {
    let app = router(mock, cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn health_returns_ok() {
    let base = spawn_server(ScriptedMock::new(vec![]), ServerConfig::default()).await;
    let resp = reqwest::get(format!("{base}/health"))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(resp["status"], "ok");
}

#[tokio::test]
async fn models_endpoint_lists_configured_models() {
    let cfg = ServerConfig {
        models: vec!["qwen2.5:7b".into(), "llama3:8b".into()],
        ..Default::default()
    };
    let base = spawn_server(ScriptedMock::new(vec![]), cfg).await;

    let resp = reqwest::get(format!("{base}/v1/models"))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(resp["object"], "list");
    assert_eq!(resp["data"][0]["id"], "qwen2.5:7b");
    assert_eq!(resp["data"][1]["id"], "llama3:8b");
}

#[tokio::test]
async fn completions_returns_openai_shape() {
    let mock = ScriptedMock::new(vec![ChatResponse::text("hi there from backend")]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let client = reqwest::Client::new();
    let resp: Value = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "local-model",
            "messages": [{"role": "user", "content": "hello"}],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(resp["choices"][0]["message"]["role"], "assistant");
    assert_eq!(
        resp["choices"][0]["message"]["content"],
        "hi there from backend"
    );
    assert!(resp["id"].as_str().unwrap().starts_with("chatcmpl-"));
}

#[tokio::test]
async fn completions_forwards_messages_to_backend() {
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock.clone(), ServerConfig::default()).await;

    let client = reqwest::Client::new();
    let _: Value = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "qwen2.5-coder",
            "messages": [{"role": "user", "content": "read the file"}],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let calls = mock.calls.lock().unwrap();
    let req = calls.last().unwrap();
    assert_eq!(req.model, "qwen2.5-coder");
    assert_eq!(req.messages[0].content, "read the file");
}

#[tokio::test]
async fn completions_converts_tool_calls_to_openai_format() {
    let mock = ScriptedMock::new(vec![ChatResponse {
        content: String::new(),
        tool_calls: vec![ai_studio_agent::provider::ToolCall {
            id: "call_9".into(),
            name: "read_file".into(),
            arguments: json!({"path": "Cargo.toml"}),
        }],
    }]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let client = reqwest::Client::new();
    let resp: Value = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": [{"role": "user", "content": "go"}]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let tc = &resp["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(tc["id"], "call_9");
    assert_eq!(tc["function"]["name"], "read_file");
    // OpenAI format: arguments is a JSON string.
    assert_eq!(
        tc["function"]["arguments"],
        json!({"path": "Cargo.toml"}).to_string()
    );
}

#[tokio::test]
async fn completions_stream_returns_sse() {
    let mock = ScriptedMock::new(vec![ChatResponse::text("streamed answer")]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(
            &json!({"model": "m", "stream": true, "messages": [{"role": "user", "content": "hi"}]}),
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        resp.starts_with("data: "),
        "SSE body must start with a data line"
    );
    assert!(
        resp.contains("streamed answer"),
        "content must appear in a chunk"
    );
    assert!(
        resp.trim_end().ends_with("data: [DONE]"),
        "SSE must end with [DONE]"
    );
}

#[tokio::test]
async fn api_key_is_enforced_when_set() {
    let cfg = ServerConfig {
        api_key: Some("lan-secret".into()),
        ..Default::default()
    };
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock, cfg).await;

    let client = reqwest::Client::new();
    let body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});

    // No token → 401.
    let status = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);

    // Valid token → 200.
    let status = client
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth("lan-secret")
        .json(&body)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, reqwest::StatusCode::OK);
}

#[tokio::test]
async fn blank_api_key_disables_auth() {
    // Regression (error.md 2.3): Some("") must not lock the LAN server.
    let cfg = ServerConfig {
        api_key: Some("   ".into()),
        ..Default::default()
    };
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock, cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "blank key ⇒ auth disabled"
    );
}

#[tokio::test]
async fn stream_includes_tool_calls_finish_reason_and_valid_done_frame() {
    // Regression (error.md 2.7): SSE must carry tool_calls + finish_reason,
    // and end with a spec-compliant `data: [DONE]\n\n` frame.
    let mock = ScriptedMock::new(vec![ChatResponse {
        content: "calling tools".into(),
        tool_calls: vec![ai_studio_agent::provider::ToolCall {
            id: "call_2".into(),
            name: "execute".into(),
            arguments: json!({"command": "ls"}),
        }],
    }]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(
            &json!({"model": "m", "stream": true, "messages": [{"role": "user", "content": "go"}]}),
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(resp.contains("calling tools"));
    assert!(
        resp.contains("\"tool_calls\""),
        "streamed delta must include tool_calls"
    );
    assert!(resp.contains("\"execute\""));
    assert!(
        resp.contains("\"finish_reason\":\"tool_calls\""),
        "finish_reason must be present"
    );
    assert!(
        resp.ends_with("data: [DONE]\n\n"),
        "SSE must end with [DONE] + blank line, got: {resp:?}"
    );
}

// ---- Round 2 audit fixes ---------------------------------------------------

#[tokio::test]
async fn nonstream_finish_reason_is_tool_calls_when_tools_present() {
    // Round 2 audit 2.3: non-streaming must not hardcode "stop".
    let mock = ScriptedMock::new(vec![ChatResponse {
        content: String::new(),
        tool_calls: vec![ai_studio_agent::provider::ToolCall {
            id: "call_x".into(),
            name: "read_file".into(),
            arguments: json!({"path": "x"}),
        }],
    }]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let resp: Value = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": [{"role": "user", "content": "go"}]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
}

#[tokio::test]
async fn stream_assigns_unique_indices_to_parallel_tool_calls() {
    // Round 2 audit 2.3: every streamed tool call needs its own index.
    let mock = ScriptedMock::new(vec![ChatResponse {
        content: String::new(),
        tool_calls: vec![
            ai_studio_agent::provider::ToolCall {
                id: "call_a".into(),
                name: "read_file".into(),
                arguments: json!({"path": "a"}),
            },
            ai_studio_agent::provider::ToolCall {
                id: "call_b".into(),
                name: "execute".into(),
                arguments: json!({"command": "ls"}),
            },
        ],
    }]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(
            &json!({"model": "m", "stream": true, "messages": [{"role": "user", "content": "go"}]}),
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(resp.contains("\"index\":0"), "first tool call at index 0");
    assert!(resp.contains("\"index\":1"), "second tool call at index 1");
    assert!(resp.contains("call_a") && resp.contains("call_b"));
}

#[tokio::test]
async fn models_endpoint_enforces_api_key_when_set() {
    // Round 2 audit item 8: /v1/models must respect Bearer auth.
    let cfg = ServerConfig {
        api_key: Some("lan-secret".into()),
        ..Default::default()
    };
    let mock = ScriptedMock::new(vec![]);
    let base = spawn_server(mock, cfg).await;

    let client = reqwest::Client::new();
    let unauth = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(unauth, reqwest::StatusCode::UNAUTHORIZED, "no token → 401");

    let authed = client
        .get(format!("{base}/v1/models"))
        .bearer_auth("lan-secret")
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(authed, reqwest::StatusCode::OK, "valid token → 200");
}

// ---- Round 3 audit fixes (A-1..A-6, S-3/S-4/S-6, P-7) -----------------------

#[tokio::test]
async fn content_array_concatenates_text_parts() {
    // A-1: multi-part content must not be silently emptied.
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock.clone(), ServerConfig::default()).await;

    let resp: Value = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "m",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "hello "},
                {"type": "text", "text": "array world"},
            ]}],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(resp["choices"][0]["message"]["content"], "ok");
    let calls = mock.calls.lock().unwrap();
    assert_eq!(
        calls.last().unwrap().messages[0].content,
        "hello array world"
    );
}

#[tokio::test]
async fn unsupported_content_part_is_rejected() {
    let mock = ScriptedMock::new(vec![]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "m",
            "messages": [{"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "http://x"}},
            ]}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn auth_error_uses_openai_envelope_with_www_authenticate() {
    // A-2 + S-4 + S-6.
    let cfg = ServerConfig {
        api_key: Some("k".into()),
        ..Default::default()
    };
    let mock = ScriptedMock::new(vec![]);
    let base = spawn_server(mock, cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(
        resp.headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok()),
        Some("Bearer")
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "authentication_error");
    assert!(
        body["error"]["message"].as_str().unwrap().len() < 200,
        "generic, no upstream detail"
    );
}

#[tokio::test]
async fn sampling_params_are_forwarded_to_backend() {
    // A-4.
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock.clone(), ServerConfig::default()).await;

    let _: Value = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "m",
            "temperature": 0.7,
            "top_p": 0.9,
            "max_tokens": 512,
            "stop": ["END"],
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let calls = mock.calls.lock().unwrap();
    let req = calls.last().unwrap();
    assert_eq!(req.temperature, Some(0.7));
    assert_eq!(req.top_p, Some(0.9));
    assert_eq!(req.max_tokens, Some(512));
    assert_eq!(req.stop, vec!["END".to_string()]);
}

#[tokio::test]
async fn unknown_model_is_rejected_when_list_configured() {
    // A-5.
    let cfg = ServerConfig {
        models: vec!["good-model".into()],
        ..Default::default()
    };
    let mock = ScriptedMock::new(vec![]);
    let base = spawn_server(mock, cfg).await;

    let resp: Value = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "bad-model", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        resp["error"]["type"].as_str().unwrap().contains("model"),
        "body: {resp}"
    );
}

#[tokio::test]
async fn models_list_has_standard_fields() {
    let cfg = ServerConfig {
        models: vec!["good-model".into()],
        ..Default::default()
    };
    let base = spawn_server(ScriptedMock::new(vec![]), cfg).await;

    let resp: Value = reqwest::get(format!("{base}/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let m = &resp["data"][0];
    assert_eq!(m["id"], "good-model");
    assert!(m["created"].as_u64().is_some(), "created must be set");
    assert_eq!(m["owned_by"], "local");
}

#[tokio::test]
async fn legacy_function_role_is_mapped_and_empty_messages_rejected() {
    // A-6.
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock.clone(), ServerConfig::default()).await;

    let _: Value = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": [
            {"role": "user", "content": "go"},
            {"role": "function", "name": "read_file", "content": "body"},
        ]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let req = {
        let calls = mock.calls.lock().unwrap();
        calls.last().unwrap().clone()
    };
    assert_eq!(req.messages[1].role, ai_studio_agent::provider::Role::Tool);
    assert_eq!(req.messages[1].tool_call_id.as_deref(), Some("read_file"));

    // Empty conversation → 400.
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "m", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn stream_chunks_carry_model_created_and_no_cache_headers() {
    // A-3 metadata/headers (buffered streaming documented).
    let mock = ScriptedMock::new(vec![ChatResponse::text("hi")]);
    let base = spawn_server(
        mock,
        ServerConfig {
            models: vec!["m".into()],
            ..Default::default()
        },
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(
            &json!({"model": "m", "stream": true, "messages": [{"role": "user", "content": "hi"}]}),
        )
        .send()
        .await
        .unwrap();

    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    assert_eq!(
        resp.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("\"model\":\"m\""),
        "chunk must carry model: {body}"
    );
    assert!(
        body.contains("\"created\":"),
        "chunk must carry created: {body}"
    );
}

// ---- v0.4: Typed 400 for unsupported params + per-IP rate limiting ---------

#[tokio::test]
async fn unsupported_stream_options_and_response_format_return_typed_400() {
    let mock = ScriptedMock::new(vec![]);
    let base = spawn_server(mock, ServerConfig::default()).await;
    let client = reqwest::Client::new();

    for param in ["stream_options", "response_format"] {
        let resp = client
            .post(format!("{base}/v1/chat/completions"))
            .json(&json!({
                "model": "m",
                "messages": [{"role": "user", "content": "hi"}],
                param: {"type": "json_object"},
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{param} must return 400"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains(param),
            "body: {body}"
        );
    }
}

#[tokio::test]
async fn rate_limit_enforces_per_ip_quota_with_429() {
    let cfg = ServerConfig {
        rate_limit_per_min: Some(2),
        ..Default::default()
    };
    let mock = ScriptedMock::new(vec![
        ChatResponse::text("1"),
        ChatResponse::text("2"),
        ChatResponse::text("3"),
    ]);
    let base = spawn_server(mock, cfg).await;
    let client = reqwest::Client::new();
    let body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});

    for expected in [
        reqwest::StatusCode::OK,
        reqwest::StatusCode::OK,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
    ] {
        let status = client
            .post(format!("{base}/v1/chat/completions"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, expected);
    }
}

// ---- Round 4 audit fixes (N-1, L-5) -----------------------------------------

#[tokio::test]
async fn null_content_with_tool_calls_is_accepted() {
    // N-1: canonical OpenAI tool loop — assistant leg carries `content: null`.
    let mock = ScriptedMock::new(vec![ChatResponse::text("ok")]);
    let base = spawn_server(mock.clone(), ServerConfig::default()).await;

    let resp: Value = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "m",
            "messages": [
                {"role": "user", "content": "list the files"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "list_dir", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "a.txt\nb.txt"},
            ],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        resp["choices"][0]["message"]["content"], "ok",
        "body: {resp}"
    );
    let calls = mock.calls.lock().unwrap();
    let req = calls.last().unwrap();
    assert_eq!(
        req.messages[1].content, "",
        "null content maps to empty string"
    );
    assert_eq!(req.messages[1].tool_calls.len(), 1);
}

#[tokio::test]
async fn invalid_tool_arguments_json_is_rejected() {
    // L-5: silently replacing bad `arguments` JSON with {} is confusing.
    let mock = ScriptedMock::new(vec![]);
    let base = spawn_server(mock, ServerConfig::default()).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "m",
            "messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "not-json{"}}
                ]},
            ],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sse_first_chunk_arrives_before_provider_completes() {
    use ai_studio_agent::provider::StreamEvent;
    use tokio::sync::Notify;

    struct GatedStreamMock {
        gate: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for GatedStreamMock {
        fn name(&self) -> &str {
            "gated-stream-mock"
        }

        async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            Ok(ChatResponse {
                content: "hello world".into(),
                tool_calls: vec![],
            })
        }

        async fn chat_stream(
            &self,
            _req: &ChatRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> Result<ChatResponse, ProviderError> {
            let _ = tx.send(StreamEvent::Token("hello".into())).await;
            // Hold the stream open until the test confirms the client received "hello".
            self.gate.notified().await;
            let _ = tx.send(StreamEvent::Token(" world".into())).await;
            Ok(ChatResponse {
                content: "hello world".into(),
                tool_calls: vec![],
            })
        }
    }

    let gate = Arc::new(Notify::new());
    let mock: Arc<dyn LlmProvider> = Arc::new(GatedStreamMock { gate: gate.clone() });
    let app = router(mock, ServerConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut resp = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        reqwest::Client::new()
            .post(format!("http://{addr}/v1/chat/completions"))
            .json(&json!({
                "model": "m",
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}],
            }))
            .send(),
    )
    .await
    .expect("SSE response headers must arrive before provider finishes")
    .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // Must receive the first token BEFORE notifying the gate (proves true streaming, R5-A1).
    let first = tokio::time::timeout(std::time::Duration::from_millis(500), resp.chunk())
        .await
        .expect("first SSE chunk must arrive before provider finishes")
        .unwrap()
        .expect("non-empty first chunk");
    let first_str = String::from_utf8_lossy(&first);
    assert!(
        first_str.contains("hello"),
        "expected first token in chunk, got: {first_str}"
    );

    gate.notify_one();

    let mut rest = String::new();
    while let Some(chunk) = resp.chunk().await.unwrap() {
        rest.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(rest.contains(" world"), "missing second token: {rest}");
    assert!(rest.contains("[DONE]"), "missing [DONE] frame: {rest}");
}
