//! TDD tests for the OpenAI-compatible provider client (mock server).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai_studio_agent::provider::openai::OpenAiCompatClient;
use ai_studio_agent::provider::{ChatRequest, LlmProvider, Message, ToolSpec};
use serde_json::{json, Value};

/// Spawn a mock OpenAI-compatible server; returns (base_url, captured bodies, captured headers).
async fn spawn_mock(
    response: Value,
) -> (
    String,
    Arc<Mutex<Vec<Value>>>,
    Arc<Mutex<Vec<axum::http::HeaderMap>>>,
) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let headers: Arc<Mutex<Vec<axum::http::HeaderMap>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = captured.clone();
    let hdr = headers.clone();
    let resp = Arc::new(response);

    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let cap = cap.clone();
                let hdr = hdr.clone();
                let resp = resp.clone();
                async move {
                    if let Ok(mut c) = cap.lock() {
                        c.push(body);
                    }
                    if let Ok(mut h) = hdr.lock() {
                        h.push(headers);
                    }
                    axum::Json(resp.as_ref().clone())
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), captured, headers)
}

fn sample_request() -> ChatRequest {
    ChatRequest {
        model: "qwen2.5-coder:7b".into(),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
        ..Default::default()
    }
}

#[tokio::test]
async fn openai_chat_returns_content() {
    let (base, _cap, _hdr) = spawn_mock(json!({
        "choices": [{"message": {"role": "assistant", "content": "hello from llama-server"}}]
    }))
    .await;

    let client = OpenAiCompatClient::new(base, None);
    let resp = tokio::time::timeout(Duration::from_secs(5), client.chat(&sample_request()))
        .await
        .expect("no timeout")
        .expect("chat should succeed");
    assert_eq!(resp.content, "hello from llama-server");
}

#[tokio::test]
async fn openai_chat_sends_expected_body() {
    let (base, cap, _hdr) = spawn_mock(json!({
        "choices": [{"message": {"role": "assistant", "content": "ok"}}]
    }))
    .await;

    let client = OpenAiCompatClient::new(base, None);
    client.chat(&sample_request()).await.expect("chat ok");

    let bodies = cap.lock().unwrap();
    let body = bodies.last().expect("one request captured");
    assert_eq!(body["model"], "qwen2.5-coder:7b");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "hi");
}

#[tokio::test]
async fn openai_chat_parses_tool_calls() {
    let (base, _cap, _hdr) = spawn_mock(json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "read_file", "arguments": "{\"path\": \"Cargo.toml\"}"}
                }]
            }
        }]
    }))
    .await;

    let client = OpenAiCompatClient::new(base, None);
    let resp = client.chat(&sample_request()).await.expect("chat ok");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "call_1");
    assert_eq!(resp.tool_calls[0].name, "read_file");
    // `arguments` is a JSON *string* in OpenAI format and must be parsed to a value.
    assert_eq!(resp.tool_calls[0].arguments["path"], "Cargo.toml");
}

#[tokio::test]
async fn openai_chat_includes_tools_in_body() {
    let (base, cap, _hdr) = spawn_mock(json!({
        "choices": [{"message": {"role": "assistant", "content": "ok"}}]
    }))
    .await;

    let mut req = sample_request();
    req.tools.push(ToolSpec {
        name: "execute".into(),
        description: "Run a shell command".into(),
        parameters: json!({"type": "object", "properties": {"command": {"type": "string"}}}),
    });

    let client = OpenAiCompatClient::new(base, None);
    client.chat(&req).await.expect("chat ok");

    let bodies = cap.lock().unwrap();
    let body = bodies.last().expect("one request captured");
    assert_eq!(body["tools"][0]["function"]["name"], "execute");
    assert_eq!(body["tools"][0]["type"], "function");
}

#[tokio::test]
async fn openai_chat_sends_bearer_token_when_key_set() {
    let (base, _cap, hdr) = spawn_mock(json!({
        "choices": [{"message": {"role": "assistant", "content": "ok"}}]
    }))
    .await;

    let client = OpenAiCompatClient::new(base, Some("secret-key".into()));
    client.chat(&sample_request()).await.expect("chat ok");

    let headers = hdr.lock().unwrap();
    let h = headers.last().expect("one request captured");
    assert_eq!(
        h.get("authorization").and_then(|v| v.to_str().ok()),
        Some("Bearer secret-key")
    );
}

// ---- Round 3 audit fixes (A-4, B-8) -----------------------------------------

#[tokio::test]
async fn openai_forwards_sampling_params_when_set() {
    let (base, cap, _hdr) = spawn_mock(json!({
        "choices": [{"message": {"role": "assistant", "content": "ok"}}]
    }))
    .await;

    let mut req = sample_request();
    req.temperature = Some(0.5);
    req.top_p = Some(0.9);
    req.max_tokens = Some(64);
    req.stop = vec!["END".into()];

    let client = OpenAiCompatClient::new(base, None);
    client.chat(&req).await.expect("chat ok");

    let bodies = cap.lock().unwrap();
    let body = bodies.last().unwrap();
    assert_eq!(body["temperature"], 0.5);
    assert_eq!(body["top_p"], 0.9);
    assert_eq!(body["max_tokens"], 64);
    assert_eq!(body["stop"], json!(["END"]));
}

#[tokio::test]
async fn openai_fallback_tool_call_ids_are_globally_unique() {
    // B-8.
    let (base, _cap, _hdr) = spawn_mock(json!({
        "choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
            {"type": "function", "function": {"name": "read_file", "arguments": "{}"}}
        ]}}]
    }))
    .await;

    let client = OpenAiCompatClient::new(base, None);
    let r1 = client.chat(&sample_request()).await.unwrap();
    let r2 = client.chat(&sample_request()).await.unwrap();
    assert_ne!(
        r1.tool_calls[0].id, r2.tool_calls[0].id,
        "fallback ids must be globally unique"
    );
}

// ---- v0.2: Model picker (GET /v1/models) -----------------------------------

#[tokio::test]
async fn openai_list_models_parses_v1_models_with_auth() {
    let captured_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let cap = captured_auth.clone();
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let cap = cap.clone();
            async move {
                *cap.lock().unwrap() = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(String::from);
                axum::Json(json!({
                    "object": "list",
                    "data": [
                        {"id": "qwen2.5-coder:7b", "object": "model"},
                        {"id": "mistral:7b", "object": "model"}
                    ]
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = OpenAiCompatClient::new(format!("http://{addr}"), Some("lan-key".into()));
    let models = client.list_models().await.expect("list_models ok");
    assert_eq!(models, vec!["qwen2.5-coder:7b", "mistral:7b"]);
    assert_eq!(
        captured_auth.lock().unwrap().as_deref(),
        Some("Bearer lan-key")
    );
}

// ---- v0.3: True SSE token streaming ----------------------------------------

#[tokio::test]
async fn openai_chat_stream_emits_tokens_and_reassembles_tool_calls() {
    use ai_studio_agent::provider::StreamEvent;

    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|| async {
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"hi \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"there\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_42\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]}}]}\n\n",
                "data: [DONE]\n\n"
            );
            axum::response::Response::builder()
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from(sse))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = OpenAiCompatClient::new(format!("http://{addr}"), None);
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let resp = client
        .chat_stream(&sample_request(), tx)
        .await
        .expect("stream ok");
    assert_eq!(resp.content, "hi there");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "call_42");
    assert_eq!(resp.tool_calls[0].name, "read_file");
    assert_eq!(resp.tool_calls[0].arguments["path"], "a.txt");

    let mut tokens = Vec::new();
    while let Some(ev) = rx.recv().await {
        let StreamEvent::Token(t) = ev;
        tokens.push(t);
    }
    assert_eq!(tokens, vec!["hi ", "there"]);
}
