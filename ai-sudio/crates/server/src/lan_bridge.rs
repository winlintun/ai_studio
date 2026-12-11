use crate::state::AppState;
use ai_studio_core::protocol::{Message, ProviderChunk, Role};
use ai_studio_core::security::constant_time_eq;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

fn verify_bearer(headers: &HeaderMap, expected_key: Option<&str>) -> bool {
    let Some(expected) = expected_key.filter(|k| !k.trim().is_empty()) else {
        return true;
    };
    let Some(auth) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(token) = auth.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(token.as_bytes(), expected.as_bytes())
}

fn client_key(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("local")
        .to_string()
}

pub async fn v1_models(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cfg = state.config.read().await.clone();
    if !cfg.lan_server.enabled {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "LAN server bridge is disabled" })),
        ));
    }
    if !verify_bearer(&headers, cfg.lan_server.api_key.as_deref()) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Invalid or missing Bearer token" })),
        ));
    }

    let provider = state.active_provider().await;
    let models = match provider.list_models().await {
        Ok(models) => models,
        Err(err) => {
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": err.to_string() })),
            ));
        }
    };
    let data: Vec<Value> = if models.is_empty() {
        vec![json!({ "id": cfg.model, "object": "model", "owned_by": "ai-studio" })]
    } else {
        models
            .into_iter()
            .map(|m| json!({ "id": m.id, "object": "model", "owned_by": m.provider }))
            .collect()
    };
    Ok(Json(json!({ "object": "list", "data": data })))
}

#[derive(Debug, Deserialize)]
pub struct OpenAiChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub struct OpenAiChatRequest {
    pub model: Option<String>,
    pub messages: Vec<OpenAiChatMessage>,
    #[serde(default)]
    pub stream: bool,
}

pub async fn v1_chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<OpenAiChatRequest>,
) -> Response {
    let cfg = state.config.read().await.clone();
    if !cfg.lan_server.enabled {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "LAN server bridge is disabled" })),
        )
            .into_response();
    }
    if !verify_bearer(&headers, cfg.lan_server.api_key.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Invalid or missing Bearer token" })),
        )
            .into_response();
    }
    if !state
        .check_rate_limit(&client_key(&headers), cfg.lan_server.rate_limit_per_min)
        .await
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Rate limit exceeded" })),
        )
            .into_response();
    }

    let Ok(permit) = state.lan_semaphore.clone().try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Server busy: max concurrent requests reached" })),
        )
            .into_response();
    };

    let model = req
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(cfg.model);
    let mapped_msgs: Vec<Message> = req
        .messages
        .into_iter()
        .map(|m| {
            let role = match m.role.as_str() {
                "system" => Role::System,
                "assistant" => Role::Assistant,
                _ => Role::User,
            };
            Message {
                role,
                content: m.content,
                thought: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                timestamp_ms: Message::now_ms(),
            }
        })
        .collect();

    let provider = state.active_provider().await;

    if req.stream {
        let (tx, rx) = mpsc::channel::<ProviderChunk>(64);
        let model_for_stream = model.clone();
        tokio::spawn(async move {
            let _hold_permit = permit;
            let _ = provider
                .chat_stream(&model_for_stream, &mapped_msgs, &[], tx)
                .await;
        });

        let stream = ReceiverStream::new(rx).filter_map(move |chunk| {
            let model_name = model.clone();
            match chunk {
                ProviderChunk::TextDelta { text } => {
                    let frame = json!({
                        "id": "chatcmpl-aistudio",
                        "object": "chat.completion.chunk",
                        "model": model_name,
                        "choices": [{ "index": 0, "delta": { "content": text }, "finish_reason": null }]
                    });
                    Some(Ok::<Event, Infallible>(
                        Event::default().data(frame.to_string()),
                    ))
                }
                ProviderChunk::ThoughtDelta { text } => {
                    let frame = json!({
                        "id": "chatcmpl-aistudio",
                        "object": "chat.completion.chunk",
                        "model": model_name,
                        "choices": [{ "index": 0, "delta": { "reasoning_content": text }, "finish_reason": null }]
                    });
                    Some(Ok::<Event, Infallible>(
                        Event::default().data(frame.to_string()),
                    ))
                }
                ProviderChunk::Done => {
                    Some(Ok::<Event, Infallible>(Event::default().data("[DONE]")))
                }
                _ => None,
            }
        });

        return Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response();
    }

    // Non-streaming response.
    let (tx, mut rx) = mpsc::channel::<ProviderChunk>(64);
    let _hold_permit = permit;
    if let Err(e) = provider.chat_stream(&model, &mapped_msgs, &[], tx).await {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let mut content = String::new();
    while let Some(chunk) = rx.recv().await {
        if let ProviderChunk::TextDelta { text } = chunk {
            content.push_str(&text);
        }
    }

    Json(json!({
        "id": "chatcmpl-aistudio",
        "object": "chat.completion",
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    }))
    .into_response()
}
