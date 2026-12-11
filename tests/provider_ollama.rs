//! TDD tests for the Ollama provider client (mock server, no real Ollama needed).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai_studio_agent::provider::ollama::OllamaClient;
use ai_studio_agent::provider::{ChatRequest, LlmProvider, Message, ToolSpec};
use serde_json::{json, Value};

/// Spawn a mock Ollama server; returns (base_url, captured request bodies).
async fn spawn_mock(response: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let resp = Arc::new(response);

    let app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let cap = cap.clone();
            let resp = resp.clone();
            async move {
                if let Ok(mut c) = cap.lock() {
                    c.push(body);
                }
                axum::Json(resp.as_ref().clone())
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), captured)
}

fn sample_request() -> ChatRequest {
    ChatRequest {
        model: "qwen2.5:7b".into(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
        ..Default::default()
    }
}

#[tokio::test]
async fn ollama_chat_returns_content() {
    let (base, _cap) = spawn_mock(json!({
        "model": "qwen2.5:7b",
        "message": {"role": "assistant", "content": "hello from ollama"},
        "done": true
    }))
    .await;

    let client = OllamaClient::new(base);
    let resp = tokio::time::timeout(Duration::from_secs(5), client.chat(&sample_request()))
        .await
        .expect("no timeout")
        .expect("chat should succeed");
    assert_eq!(resp.content, "hello from ollama");
    assert!(resp.tool_calls.is_empty());
}

#[tokio::test]
async fn ollama_chat_sends_expected_body() {
    let (base, cap) = spawn_mock(json!({
        "message": {"role": "assistant", "content": "ok"}, "done": true
    }))
    .await;

    let client = OllamaClient::new(base);
    client.chat(&sample_request()).await.expect("chat ok");

    let bodies = cap.lock().unwrap();
    let body = bodies.last().expect("one request captured");
    assert_eq!(body["model"], "qwen2.5:7b");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "hi");
}

#[tokio::test]
async fn ollama_chat_parses_tool_calls() {
    let (base, _cap) = spawn_mock(json!({
        "message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [
                {"function": {"name": "read_file", "arguments": {"path": "README.md"}}}
            ]
        },
        "done": true
    }))
    .await;

    let client = OllamaClient::new(base);
    let resp = client.chat(&sample_request()).await.expect("chat ok");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].name, "read_file");
    assert_eq!(resp.tool_calls[0].arguments["path"], "README.md");
}

#[tokio::test]
async fn ollama_chat_includes_tools_in_body() {
    let (base, cap) = spawn_mock(json!({
        "message": {"role": "assistant", "content": "ok"}, "done": true
    }))
    .await;

    let mut req = sample_request();
    req.tools.push(ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    });

    let client = OllamaClient::new(base);
    client.chat(&req).await.expect("chat ok");

    let bodies = cap.lock().unwrap();
    let body = bodies.last().expect("one request captured");
    assert!(body["tools"].is_array(), "tools must be sent when provided");
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
}

// ---- Round 3 audit fixes (A-4, B-8) -----------------------------------------

#[tokio::test]
async fn ollama_forwards_sampling_params_when_set() {
    let (base, cap) = spawn_mock(json!({
        "message": {"role": "assistant", "content": "ok"}, "done": true
    }))
    .await;

    let mut req = sample_request();
    req.temperature = Some(0.5);
    req.top_p = Some(0.9);
    req.max_tokens = Some(64);
    req.stop = vec!["END".into()];

    let client = OllamaClient::new(base);
    client.chat(&req).await.expect("chat ok");

    let bodies = cap.lock().unwrap();
    let body = bodies.last().unwrap();
    // N-3 (Round 4): Ollama reads sampling params from `options`, not the root.
    assert_eq!(body["options"]["temperature"], 0.5, "body: {body}");
    assert_eq!(body["options"]["top_p"], 0.9);
    assert_eq!(
        body["options"]["num_predict"], 64,
        "ollama maps max_tokens to options.num_predict"
    );
    assert_eq!(body["options"]["stop"], json!(["END"]));
    assert!(
        body["temperature"].is_null(),
        "root-level params are ignored by Ollama"
    );
}

#[tokio::test]
async fn ollama_fallback_tool_call_ids_are_globally_unique() {
    // B-8: two round-trips without backend ids must never collide.
    let (base, _cap) = spawn_mock(json!({
        "message": {"role": "assistant", "content": "", "tool_calls": [
            {"function": {"name": "read_file", "arguments": {}}}
        ]},
        "done": true
    }))
    .await;

    let client = OllamaClient::new(base);
    let r1 = client.chat(&sample_request()).await.unwrap();
    let r2 = client.chat(&sample_request()).await.unwrap();
    assert_ne!(
        r1.tool_calls[0].id, r2.tool_calls[0].id,
        "fallback ids must be globally unique"
    );
}

// ---- v0.2: Model picker (GET /api/tags) ------------------------------------

#[tokio::test]
async fn ollama_list_models_parses_api_tags() {
    let app = axum::Router::new().route(
        "/api/tags",
        axum::routing::get(|| async {
            axum::Json(json!({
                "models": [
                    {"name": "qwen2.5-coder:7b", "size": 1234},
                    {"name": "llama3.2:3b", "size": 5678}
                ]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = OllamaClient::new(format!("http://{addr}"));
    let models = client.list_models().await.expect("list_models ok");
    assert_eq!(models, vec!["qwen2.5-coder:7b", "llama3.2:3b"]);
}

// ---- v0.3: True NDJSON token streaming -------------------------------------

#[tokio::test]
async fn ollama_chat_stream_emits_tokens_and_done() {
    use ai_studio_agent::provider::StreamEvent;

    let app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(|| async {
            let ndjson = concat!(
                "{\"message\":{\"role\":\"assistant\",\"content\":\"hel\"},\"done\":false}\n",
                "{\"message\":{\"role\":\"assistant\",\"content\":\"lo!\"},\"done\":false}\n",
                "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n"
            );
            axum::response::Response::builder()
                .header("content-type", "application/x-ndjson")
                .body(axum::body::Body::from(ndjson))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = OllamaClient::new(format!("http://{addr}"));
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let resp = client
        .chat_stream(&sample_request(), tx)
        .await
        .expect("stream ok");
    assert_eq!(resp.content, "hello!");

    let mut tokens = Vec::new();
    while let Some(ev) = rx.recv().await {
        let StreamEvent::Token(t) = ev;
        tokens.push(t);
    }
    assert_eq!(tokens, vec!["hel", "lo!"]);
}

#[tokio::test]
async fn ollama_retries_without_tools_on_500_and_surfaces_error_body() {
    use ai_studio_agent::provider::{StreamEvent, ToolSpec};
    use axum::response::IntoResponse;

    let app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
            if body.get("tools").is_some() {
                return (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(json!({"error": "registry.ollama.ai/library/model does not support tools"})),
                )
                    .into_response();
            }
            if body.get("stream").and_then(|v| v.as_bool()) == Some(true) {
                let ndjson = "{\"message\":{\"role\":\"assistant\",\"content\":\"fallback ok\"},\"done\":true}\n";
                return axum::response::Response::builder()
                    .header("content-type", "application/x-ndjson")
                    .body(axum::body::Body::from(ndjson))
                    .unwrap();
            }
            axum::Json(json!({
                "message": {"role": "assistant", "content": "fallback ok"},
                "done": true
            }))
            .into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut req = sample_request();
    req.tools = vec![ToolSpec {
        name: "read_file".into(),
        description: "read".into(),
        parameters: json!({"type": "object"}),
    }];

    let client = OllamaClient::new(format!("http://{addr}"));
    let resp = client.chat(&req).await.expect("chat fallback must succeed");
    assert_eq!(resp.content, "fallback ok");

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let stream_resp = client
        .chat_stream(&req, tx)
        .await
        .expect("stream fallback must succeed");
    assert_eq!(stream_resp.content, "fallback ok");
    let Some(StreamEvent::Token(t)) = rx.recv().await else {
        panic!("expected streamed token");
    };
    assert_eq!(t, "fallback ok");

    // When Ollama genuinely fails (e.g. OOM), the error message must include Ollama's body.
    let oom_app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(|| async {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"error": "model requires more system memory (4.8 GiB)"})),
            )
        }),
    );
    let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a2 = l2.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l2, oom_app).await.unwrap() });

    let c2 = OllamaClient::new(format!("http://{a2}"));
    let err = c2.chat(&sample_request()).await.unwrap_err();
    assert!(
        err.to_string().contains("more system memory"),
        "expected Ollama error body, got: {err}"
    );
}
