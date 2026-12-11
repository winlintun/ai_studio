//! OpenAI-compatible server mode (伺服器模式) — share the model over LAN.
//!
//! Bridges the OpenAI wire format (`/v1/chat/completions`, `/v1/models`) to any
//! [`LlmProvider`] backend, so other machines (or our own client mode) can use
//! the model hosted on this machine.

use std::sync::Arc;

use axum::{extract::State, routing::get, routing::post, Json, Router};
use serde_json::{json, Value};

use crate::provider::{ChatRequest, LlmProvider, Message, Role, StreamEvent, ToolCall, ToolSpec};

/// Server configuration.
#[derive(Debug, Clone, Default)]
pub struct ServerConfig {
    /// Model names advertised via `/v1/models`; **empty list ⇒ accept any
    /// model** (A-5 validates only when a list is explicitly configured).
    pub models: Vec<String>,
    /// Optional bearer token; when set, requests must carry `Authorization: Bearer <key>`.
    pub api_key: Option<String>,
    /// Optional per-IP fixed-window request quota per 60s (v0.4 item 7).
    pub rate_limit_per_min: Option<u32>,
    /// Max concurrent upstream completions (0 falls back to 4).
    pub max_concurrent: usize,
}

/// S-3: a non-loopback bind requires an API key — refuse to expose the
/// model to the whole LAN without one.
pub fn bind_allowed(bind: &str, api_key: Option<&str>) -> bool {
    let host = bind.rsplit_once(':').map(|(h, _)| h).unwrap_or(bind);
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    let has_key = api_key.map(str::trim).is_some_and(|k| !k.is_empty());
    loopback || has_key
}

/// Shared state passed to all handlers.
#[derive(Clone)]
struct AppState {
    provider: Arc<dyn LlmProvider>,
    cfg: ServerConfig,
    /// P-7: bounds concurrent upstream completions.
    permits: Arc<tokio::sync::Semaphore>,
    /// v0.4: per-IP fixed-window rate limiter `(window_start, count)`.
    rate_limiter:
        Arc<std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, u32)>>>,
}

/// Build the server router around a provider backend.
pub fn router(provider: Arc<dyn LlmProvider>, cfg: ServerConfig) -> Router {
    let permits = if cfg.max_concurrent == 0 {
        4
    } else {
        cfg.max_concurrent
    };
    let state = AppState {
        provider,
        cfg,
        permits: Arc::new(tokio::sync::Semaphore::new(permits)),
        rate_limiter: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    };
    Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(state)
}

fn check_rate_limit(state: &AppState, client_ip: &str) -> bool {
    let Some(limit) = state.cfg.rate_limit_per_min else {
        return true;
    };
    // R5-B7: recover poisoned mutex instead of failing open.
    let mut map = state.rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let window = std::time::Duration::from_secs(60);
    // Periodically prune stale entries so memory stays bounded.
    if map.len() > 1024 {
        map.retain(|_, (start, _)| now.duration_since(*start) < window);
    }
    let entry = map.entry(client_ip.to_string()).or_insert((now, 0));
    if now.duration_since(entry.0) >= window {
        *entry = (now, 1);
        true
    } else if entry.1 < limit {
        entry.1 += 1;
        true
    } else {
        false
    }
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

/// Blank keys count as disabled (Round 1 audit 2.3).
fn effective_api_key(cfg: &ServerConfig) -> Option<&str> {
    cfg.api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
}

/// Bearer check shared by every endpoint (Round 2 audit item 8), using a
/// constant-time comparison (Round 3 audit S-4).
fn auth_ok(headers: &axum::http::HeaderMap, cfg: &ServerConfig) -> bool {
    match effective_api_key(cfg) {
        None => true,
        Some(key) => headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| constant_time_eq(v.as_bytes(), format!("Bearer {key}").as_bytes()))
            .unwrap_or(false),
    }
}

/// Constant-time byte comparison (no early exit on mismatch).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// OpenAI-shaped error envelope (Round 3 audit A-2 / S-6): generic message to
/// remote clients, optional `WWW-Authenticate` on 401.
fn openai_error(
    status: axum::http::StatusCode,
    err_type: &str,
    message: &str,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let body = json!({"error": {"message": message, "type": err_type}});
    let mut resp = (status, Json(body)).into_response();
    if status == axum::http::StatusCode::UNAUTHORIZED {
        resp.headers_mut().insert(
            "www-authenticate",
            axum::http::HeaderValue::from_static("Bearer"),
        );
    }
    resp
}

async fn list_models(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !auth_ok(&headers, &st.cfg) {
        return openai_error(
            axum::http::StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid or missing API key",
        );
    }
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Json(json!({
        "object": "list",
        "data": st.cfg.models.iter().map(|m| json!({
            "id": m,
            "object": "model",
            "created": created,
            "owned_by": "local",
            "root": m,
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

/// Content field → plain text. OpenAI multi-part arrays keep their text
/// parts concatenated; any unsupported part type rejects the request
/// (Round 3 audit A-1 — never silently emptied).
fn content_to_string(m: &Value) -> Option<String> {
    // N-1 (Round 4): OpenAI tool loops send `"content": null` (or omit it)
    // on assistant tool-call legs — that is valid and maps to "".
    match m.get("content") {
        None | Some(Value::Null) => Some(String::new()),
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let mut out = String::new();
            for p in parts {
                match p.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        out.push_str(p.get("text").and_then(Value::as_str).unwrap_or(""))
                    }
                    _ => return None, // image_url etc. → unsupported
                }
            }
            Some(out)
        }
        _ => None, // numbers etc. → malformed
    }
}

/// Convert an OpenAI wire-format request body into our [`ChatRequest`].
fn convert_request(body: &Value) -> Option<ChatRequest> {
    let model = body.get("model")?.as_str()?.to_string();
    let mut messages = Vec::new();
    for m in body.get("messages")?.as_array()? {
        // A-6: legacy "function" role maps to a tool result keyed by name.
        let raw_role = m.get("role")?.as_str()?;
        let role = match raw_role {
            "system" => Role::System,
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "tool" | "function" => Role::Tool,
            _ => return None,
        };
        let content = content_to_string(m)?;
        let mut tool_calls = Vec::new();
        if let Some(tcs) = m.get("tool_calls").and_then(Value::as_array) {
            for tc in tcs.iter() {
                let func = tc.get("function").cloned().unwrap_or(Value::Null);
                // L-5 (Round 4): invalid `arguments` JSON is a 400, not a
                // silent `{}` that produces confusing empty-argument errors.
                let arguments = match func.get("arguments") {
                    Some(Value::String(s)) => serde_json::from_str(s).ok()?,
                    Some(Value::Null) | None => json!({}),
                    Some(other) => other.clone(),
                };
                tool_calls.push(ToolCall {
                    // B-8: globally unique fallback ids.
                    id: tc
                        .get("id")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(crate::provider::next_call_id),
                    name: func
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    arguments,
                });
            }
        }
        let tool_call_id = match raw_role {
            "function" => m.get("name").and_then(Value::as_str).map(String::from),
            _ => m
                .get("tool_call_id")
                .and_then(Value::as_str)
                .map(String::from),
        };
        messages.push(Message {
            role,
            content,
            tool_calls,
            tool_call_id,
        });
    }
    // A-6: an empty conversation is malformed, not a chat.
    if messages.is_empty() {
        return None;
    }
    let mut tools = Vec::new();
    if let Some(list) = body.get("tools").and_then(Value::as_array) {
        for t in list {
            if let Some(func) = t.get("function") {
                tools.push(ToolSpec {
                    name: func
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    description: func
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    parameters: func
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                });
            }
        }
    }
    // A-4: parse and forward the common sampling parameters.
    let temperature = body.get("temperature").and_then(Value::as_f64);
    let top_p = body.get("top_p").and_then(Value::as_f64);
    let max_tokens = body.get("max_tokens").and_then(Value::as_u64);
    let stop: Vec<String> = body
        .get("stop")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some(ChatRequest {
        model,
        messages,
        tools,
        temperature,
        top_p,
        max_tokens,
        stop,
    })
}

/// Convert our [`crate::provider::ChatResponse`] into an OpenAI wire-format message.
fn response_to_openai(resp: &crate::provider::ChatResponse) -> Value {
    let mut message = json!({"role": "assistant", "content": resp.content});
    if !resp.tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(
            resp.tool_calls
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
    message
}

async fn chat_completions(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    extensions: axum::http::Extensions,
    Json(body): Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    // Bearer auth shared by every endpoint (Round 2 audit item 8).
    if !auth_ok(&headers, &st.cfg) {
        return openai_error(
            axum::http::StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid or missing API key",
        );
    }

    // v0.4: per-IP rate limiting when configured.
    let client_ip = extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .or_else(|| {
            headers
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(',').next())
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| "local".to_string());
    if !check_rate_limit(&st, &client_ip) {
        let mut resp = openai_error(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "rate limit exceeded — try again shortly",
        );
        // D-2 (Round 4): include Retry-After header on 429.
        resp.headers_mut()
            .insert("retry-after", axum::http::HeaderValue::from_static("60"));
        return resp;
    }

    // v0.4: explicitly reject unsupported OpenAI parameters with typed 400s.
    for unsupported in ["stream_options", "response_format"] {
        if body.get(unsupported).is_some_and(|v| !v.is_null()) {
            return openai_error(
                axum::http::StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("unsupported parameter: {unsupported}"),
            );
        }
    }

    let Some(req) = convert_request(&body) else {
        return openai_error(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid request body",
        );
    };

    // A-5: validate the model against the configured list.
    if !st.cfg.models.is_empty() && !st.cfg.models.contains(&req.model) {
        return openai_error(
            axum::http::StatusCode::NOT_FOUND,
            "model_not_found",
            &format!("the model `{}` does not exist", req.model),
        );
    }

    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    if stream {
        // P-7 + R5-A1: acquire owned semaphore permit held for the lifetime of
        // the streaming task, and stream SSE frames incrementally via Body::from_stream.
        let Ok(permit) = st.permits.clone().acquire_owned().await else {
            return openai_error(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                "server shutting down",
            );
        };
        let (sse_tx, sse_rx) =
            tokio::sync::mpsc::channel::<Result<String, std::convert::Infallible>>(64);
        let provider = st.provider.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let id = format!("chatcmpl-{}", uuid_like());
            let (tok_tx, mut tok_rx) = tokio::sync::mpsc::channel::<StreamEvent>(64);
            let chat_fut = provider.chat_stream(&req, tok_tx);
            let mut emitted_any = false;
            let sse_tx_fwd = sse_tx.clone();
            let model_fwd = req.model.clone();
            let id_fwd = id.clone();
            let forward_fut = async {
                while let Some(StreamEvent::Token(delta)) = tok_rx.recv().await {
                    let mut delta_obj = json!({"content": delta});
                    if !emitted_any {
                        delta_obj["role"] = json!("assistant");
                        emitted_any = true;
                    }
                    let chunk = json!({
                        "id": id_fwd,
                        "object": "chat.completion.chunk",
                        "model": model_fwd,
                        "created": created,
                        "choices": [{
                            "index": 0,
                            "delta": delta_obj,
                            "finish_reason": Value::Null,
                        }],
                    });
                    if sse_tx_fwd
                        .send(Ok(format!("data: {chunk}\n\n")))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            let (res, ()) = tokio::join!(chat_fut, forward_fut);
            match res {
                Ok(resp) => {
                    let finish_reason = if resp.tool_calls.is_empty() {
                        "stop"
                    } else {
                        "tool_calls"
                    };
                    let tool_calls_val = if !resp.tool_calls.is_empty() {
                        Some(Value::Array(
                            resp.tool_calls
                                .iter()
                                .enumerate()
                                .map(|(i, tc)| {
                                    json!({
                                        "index": i,
                                        "id": tc.id,
                                        "type": "function",
                                        "function": {
                                            "name": tc.name,
                                            "arguments": tc.arguments.to_string()
                                        },
                                    })
                                })
                                .collect(),
                        ))
                    } else {
                        None
                    };
                    let mut final_delta = if emitted_any {
                        json!({})
                    } else {
                        json!({"role": "assistant", "content": resp.content})
                    };
                    if let Some(tcs) = tool_calls_val {
                        final_delta["tool_calls"] = tcs;
                    }
                    let final_chunk = json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "model": req.model,
                        "created": created,
                        "choices": [{
                            "index": 0,
                            "delta": final_delta,
                            "finish_reason": finish_reason,
                        }],
                    });
                    let _ = sse_tx
                        .send(Ok(format!("data: {final_chunk}\n\ndata: [DONE]\n\n")))
                        .await;
                }
                Err(e) => {
                    eprintln!("[server] upstream provider error: {e}");
                    let err_chunk = json!({
                        "error": {
                            "message": "the upstream model provider failed",
                            "type": "api_error"
                        }
                    });
                    let _ = sse_tx
                        .send(Ok(format!("data: {err_chunk}\n\ndata: [DONE]\n\n")))
                        .await;
                }
            }
        });
        match axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .header("x-accel-buffering", "no")
            .body(axum::body::Body::from_stream(ReceiverStream(sse_rx)))
        {
            Ok(resp) => resp,
            // B-13: never panic in a handler.
            Err(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        // P-7: cap concurrent upstream calls so LAN clients cannot saturate the
        // (usually single) local model.
        let _permit = st.permits.acquire().await;
        match st.provider.chat(&req).await {
            Ok(resp) => {
                let finish_reason = if resp.tool_calls.is_empty() {
                    "stop"
                } else {
                    "tool_calls"
                };
                Json(json!({
                    "id": format!("chatcmpl-{}", uuid_like()),
                    "object": "chat.completion",
                    "model": req.model,
                    "created": created,
                    "choices": [{"index": 0, "message": response_to_openai(&resp), "finish_reason": finish_reason}],
                }))
                .into_response()
            }
            // S-6: generic message to the client; details stay in the local log.
            Err(e) => {
                eprintln!("[server] upstream provider error: {e}");
                openai_error(
                    axum::http::StatusCode::BAD_GATEWAY,
                    "api_error",
                    "the upstream model provider failed",
                )
            }
        }
    }
}

/// Cheap id generator without extra deps (time + counter). B-13: clock
/// failures degrade to a plain counter instead of panicking.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{millis}-{n}")
}

/// Bind and serve on the given address (e.g. `0.0.0.0:11434`).
pub async fn serve(
    provider: Arc<dyn LlmProvider>,
    cfg: ServerConfig,
    bind: &str,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let app = router(provider, cfg);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .map_err(std::io::Error::other)
}

/// Minimal `futures_core::Stream` adapter over a Tokio mpsc receiver for true incremental SSE (R5-A1).
struct ReceiverStream(tokio::sync::mpsc::Receiver<Result<String, std::convert::Infallible>>);

impl futures_core::Stream for ReceiverStream {
    type Item = Result<String, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}
