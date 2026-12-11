use crate::state::{AppState, HttpApprovalHook};
use ai_studio_core::agent::AgentRunner;
use ai_studio_core::config::{AppConfig, ApprovalMode, ProviderKind, SandboxMode};
use ai_studio_core::protocol::{AgentEvent, ApprovalDecision};
use ai_studio_core::session::SessionStore;
use ai_studio_core::tools::{fs as tool_fs, shell as tool_shell, ToolExecutor};
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub provider: ProviderKind,
    pub model: String,
    pub workspace_dir: String,
    pub approval_mode: ApprovalMode,
    pub lan_enabled: bool,
}

pub async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    let cfg = state.config.read().await;
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        provider: cfg.provider.clone(),
        model: cfg.model.clone(),
        workspace_dir: cfg.workspace_dir.display().to_string(),
        approval_mode: cfg.approval_mode,
        lan_enabled: cfg.lan_server.enabled,
    })
}

fn mask_opt(opt: &Option<String>) -> Option<String> {
    opt.as_ref()
        .filter(|s| !s.trim().is_empty())
        .map(|_| "********".to_string())
}

pub async fn get_config(State(state): State<AppState>) -> Json<AppConfig> {
    let mut cfg = state.config.read().await.clone();
    cfg.openai_api_key = mask_opt(&cfg.openai_api_key);
    cfg.gemini_api_key = mask_opt(&cfg.gemini_api_key);
    cfg.lan_server.api_key = mask_opt(&cfg.lan_server.api_key);
    Json(cfg)
}

#[derive(Debug, Deserialize)]
pub struct ConfigPatch {
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    pub ollama_url: Option<String>,
    pub openai_base_url: Option<String>,
    pub openai_api_key: Option<String>,
    pub gemini_base_url: Option<String>,
    pub gemini_api_key: Option<String>,
    pub gguf_model_path: Option<String>,
    pub workspace_dir: Option<String>,
    pub approval_mode: Option<ApprovalMode>,
    pub sandbox_mode: Option<SandboxMode>,
}

pub async fn update_config(
    State(state): State<AppState>,
    Json(patch): Json<ConfigPatch>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cfg = state.config.write().await;
    if let Some(p) = patch.provider {
        cfg.provider = p;
    }
    if let Some(m) = patch.model {
        if !m.trim().is_empty() {
            cfg.model = m.trim().to_string();
        }
    }
    if let Some(u) = patch.ollama_url {
        if !u.trim().is_empty() {
            cfg.ollama_url = u.trim().to_string();
        }
    }
    if let Some(u) = patch.openai_base_url {
        if !u.trim().is_empty() {
            cfg.openai_base_url = u.trim().to_string();
        }
    }
    if let Some(k) = patch.openai_api_key {
        if k != "********" {
            cfg.openai_api_key = if k.trim().is_empty() { None } else { Some(k) };
        }
    }
    if let Some(u) = patch.gemini_base_url {
        if !u.trim().is_empty() {
            cfg.gemini_base_url = u.trim().to_string();
        }
    }
    if let Some(k) = patch.gemini_api_key {
        if k != "********" {
            cfg.gemini_api_key = if k.trim().is_empty() { None } else { Some(k) };
        }
    }
    if let Some(g) = patch.gguf_model_path {
        cfg.gguf_model_path = if g.trim().is_empty() { None } else { Some(g) };
    }
    if let Some(ws) = patch.workspace_dir {
        let p = PathBuf::from(&ws);
        if !p.exists() || !p.is_dir() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("Workspace directory does not exist: {ws}") })),
            ));
        }
        cfg.workspace_dir = p;
    }
    if let Some(mode) = patch.approval_mode {
        cfg.approval_mode = mode;
    }
    if let Some(sb) = patch.sandbox_mode {
        cfg.sandbox_mode = sb;
    }

    if let Err(e) = cfg.save_atomic(&state.config_path) {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        ));
    }

    Ok(Json(json!({ "ok": true })))
}

pub async fn list_models(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = state.active_provider().await;
    match provider.list_models().await {
        Ok(models) => Ok(Json(json!({ "models": models }))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct SessionSearchQuery {
    pub q: Option<String>,
}

pub async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<SessionSearchQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let res = match query.q {
        Some(ref q) if !q.trim().is_empty() => state.sessions.search(q),
        _ => state.sessions.list(),
    };
    match res {
        Ok(sessions) => Ok(Json(json!({ "sessions": sessions }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn get_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.sessions.load(&session_id) {
        Ok(messages) => Ok(Json(json!({
            "session_id": session_id,
            "messages": messages
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn delete_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.sessions.delete(&session_id) {
        Ok(deleted) => Ok(Json(json!({
            "ok": true,
            "session_id": session_id,
            "deleted": deleted
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn branch_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let new_id = SessionStore::new_session_id();
    match state.sessions.branch(&session_id, &new_id) {
        Ok(count) => Ok(Json(json!({
            "source_session_id": session_id,
            "new_session_id": new_id,
            "copied_messages": count
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct ChatStreamRequest {
    pub session_id: Option<String>,
    pub prompt: String,
    pub model: Option<String>,
    pub approval_mode: Option<ApprovalMode>,
}

struct AbortOnDropStream {
    inner: ReceiverStream<AgentEvent>,
    task: JoinHandle<()>,
    pending_approvals: Arc<
        Mutex<std::collections::HashMap<String, tokio::sync::oneshot::Sender<ApprovalDecision>>>,
    >,
    owned_approval_ids: Arc<Mutex<Vec<String>>>,
}

impl Stream for AbortOnDropStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx).map(|opt| {
            opt.map(|ev| {
                let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                Ok(Event::default().data(payload))
            })
        })
    }
}

impl Drop for AbortOnDropStream {
    fn drop(&mut self) {
        self.task.abort();
        let pending = self.pending_approvals.clone();
        let owned = self.owned_approval_ids.clone();
        tokio::spawn(async move {
            let ids: Vec<String> = {
                let mut guard = owned.lock().await;
                std::mem::take(&mut *guard)
            };
            if !ids.is_empty() {
                let mut map = pending.lock().await;
                for id in ids {
                    map.remove(&id);
                }
            }
        });
    }
}

pub async fn chat_stream(
    State(state): State<AppState>,
    Json(req): Json<ChatStreamRequest>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let session_id = req
        .session_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(SessionStore::new_session_id);

    let (tx, rx) = mpsc::channel::<AgentEvent>(128);
    let state_clone = state.clone();
    let prompt = req.prompt;
    let model_override = req.model;
    let mode_override = req.approval_mode;
    let owned_approval_ids = Arc::new(Mutex::new(Vec::new()));
    let owned_for_hook = owned_approval_ids.clone();

    let task = tokio::spawn(async move {
        let cfg = state_clone.config.read().await.clone();
        let provider = state_clone.active_provider().await;
        let model = model_override
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(cfg.model);
        let approval_mode = mode_override.unwrap_or(cfg.approval_mode);

        let runner = AgentRunner {
            provider,
            model,
            executor: ToolExecutor::new(
                &cfg.workspace_dir,
                cfg.sandbox_mode,
                cfg.max_output_bytes,
                cfg.command_timeout_secs,
            )
            .with_recovery(state_clone.recovery.clone()),
            approval_mode,
            max_turns: cfg.max_turns,
            system_prompt: AgentRunner::default_system_prompt(&cfg.workspace_dir),
        };

        let hook = Arc::new(HttpApprovalHook {
            pending: state_clone.pending_approvals.clone(),
            owned_ids: owned_for_hook,
        });

        if let Err(err) = runner
            .run_turn(
                &state_clone.sessions,
                &session_id,
                &prompt,
                hook,
                tx.clone(),
            )
            .await
        {
            let _ = tx
                .send(AgentEvent::Error {
                    message: err.to_string(),
                })
                .await;
            let _ = tx
                .send(AgentEvent::Done {
                    session_id,
                    final_text: String::new(),
                })
                .await;
        }
    });

    let stream = AbortOnDropStream {
        inner: ReceiverStream::new(rx),
        task,
        pending_approvals: state.pending_approvals.clone(),
        owned_approval_ids,
    };

    Sse::new(stream).keep_alive(KeepAlive::default())
}

pub async fn resolve_approval(
    State(state): State<AppState>,
    Path(approval_id): Path<String>,
    Json(decision): Json<ApprovalDecision>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let tx = {
        let mut map = state.pending_approvals.lock().await;
        map.remove(&approval_id)
    };
    if let Some(sender) = tx {
        let _ = sender.send(decision);
        Ok(Json(json!({ "ok": true, "approval_id": approval_id })))
    } else {
        Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Pending approval '{approval_id}' not found") })),
        ))
    }
}

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    pub path: Option<String>,
}

pub async fn browse_workspace_folder(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let start_dir = state.config.read().await.workspace_dir.clone();
    let start_str = format!("{}/", start_dir.display());

    let candidates: Vec<(&str, Vec<String>)> = vec![
        (
            "zenity",
            vec![
                "--file-selection".into(),
                "--directory".into(),
                "--title=Open Project Workspace Folder".into(),
                format!("--filename={start_str}"),
            ],
        ),
        (
            "kdialog",
            vec![
                "--getexistingdirectory".into(),
                start_dir.display().to_string(),
            ],
        ),
    ];

    for (bin, args) in candidates {
        match tokio::process::Command::new(bin).args(&args).output().await {
            Ok(out) => {
                if out.status.success() {
                    let selected = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if selected.is_empty() {
                        return Ok(Json(
                            json!({ "ok": true, "cancelled": true, "workspace_dir": null }),
                        ));
                    }
                    let path = PathBuf::from(&selected);
                    if !path.exists() || !path.is_dir() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            Json(
                                json!({ "error": format!("Selected path is not a directory: {selected}") }),
                            ),
                        ));
                    }
                    {
                        let mut cfg = state.config.write().await;
                        cfg.workspace_dir = path;
                        if let Err(e) = cfg.save_atomic(&state.config_path) {
                            return Err((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({ "error": e.to_string() })),
                            ));
                        }
                    }
                    return Ok(Json(json!({
                        "ok": true,
                        "cancelled": false,
                        "workspace_dir": selected
                    })));
                }
                return Ok(Json(
                    json!({ "ok": true, "cancelled": true, "workspace_dir": null }),
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("Failed to launch {bin}: {e}") })),
                ));
            }
        }
    }

    Err((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "No native folder picker found (install `zenity` or `kdialog`, or type the folder path and click Switch)."
        })),
    ))
}

pub async fn workspace_tree(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cfg = state.config.read().await;
    let rel = query.path.unwrap_or_else(|| ".".to_string());
    match tool_fs::list_workspace_dir(&cfg.workspace_dir, &rel, 300) {
        Ok(entries) => Ok(Json(json!({
            "path": rel,
            "workspace_dir": cfg.workspace_dir.display().to_string(),
            "entries": entries
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn workspace_file(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cfg = state.config.read().await;
    let rel = query.path.unwrap_or_default();
    match tool_fs::read_workspace_file(&cfg.workspace_dir, &rel, None, None, cfg.max_output_bytes) {
        Ok(content) => Ok(Json(json!({ "path": rel, "content": content }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn workspace_git_diff(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cfg = state.config.read().await.clone();
    let status_res = tool_shell::execute_command(
        &cfg.workspace_dir,
        "git status --short",
        SandboxMode::Host,
        10,
        cfg.max_output_bytes,
    )
    .await;

    let diff_res = tool_shell::execute_command(
        &cfg.workspace_dir,
        "git diff",
        SandboxMode::Host,
        10,
        cfg.max_output_bytes,
    )
    .await;

    let mut errors = Vec::new();
    let status = match status_res {
        Ok(r) if r.exit_code == 0 && !r.timed_out => r.output,
        Ok(r) => {
            errors.push(format!(
                "git status failed (exit {}): {}",
                r.exit_code,
                r.output.trim()
            ));
            String::new()
        }
        Err(e) => {
            errors.push(format!("git status error: {e}"));
            String::new()
        }
    };

    let diff = match diff_res {
        Ok(r) if r.exit_code == 0 && !r.timed_out => r.output,
        Ok(r) => {
            errors.push(format!(
                "git diff failed (exit {}): {}",
                r.exit_code,
                r.output.trim()
            ));
            String::new()
        }
        Err(e) => {
            errors.push(format!("git diff error: {e}"));
            String::new()
        }
    };

    let error = if errors.is_empty() {
        None
    } else {
        Some(errors.join("\n"))
    };

    Ok(Json(json!({
        "ok": error.is_none(),
        "status": status,
        "diff": diff,
        "error": error
    })))
}

pub async fn list_workspace_snapshots(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "snapshots": state.recovery.list() }))
}

pub async fn undo_workspace_snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let ws = state.config.read().await.workspace_dir.clone();
    match state.recovery.restore(&ws, &id) {
        Ok(message) => Ok(Json(json!({ "ok": true, "message": message }))),
        Err(e) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub fn provider_troubleshooting_guidance(provider: &ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Ollama => {
            "Start Ollama with `ollama serve`, verify http://127.0.0.1:11434 is reachable, and pull a model (e.g. `ollama pull qwen2.5-coder:7b`)."
        }
        ProviderKind::OpenAiCompat => {
            "Verify your OpenAI-compatible Base URL (ending in /v1, e.g. http://127.0.0.1:8000/v1) and check that your API key is valid."
        }
        ProviderKind::Gemini => {
            "Paste a valid Google AI Studio API key (or set GEMINI_API_KEY) and confirm outbound HTTPS access to generativelanguage.googleapis.com."
        }
        ProviderKind::Gguf => {
            "Select a local .gguf file and start llama-server from Settings -> HuggingFace & GGUF before testing connection."
        }
    }
}

pub async fn test_provider_connection(State(state): State<AppState>) -> Json<Value> {
    let cfg = state.config.read().await.clone();
    let provider = state.active_provider().await;
    let start = std::time::Instant::now();
    match provider.list_models().await {
        Ok(models) => Json(json!({
            "ok": true,
            "provider": cfg.provider,
            "model": cfg.model,
            "latency_ms": start.elapsed().as_millis() as u64,
            "models": models,
            "error": null,
            "guidance": null
        })),
        Err(err) => Json(json!({
            "ok": false,
            "provider": cfg.provider,
            "model": cfg.model,
            "latency_ms": start.elapsed().as_millis() as u64,
            "models": [],
            "error": err.to_string(),
            "guidance": provider_troubleshooting_guidance(&cfg.provider)
        })),
    }
}

fn resolve_frontend_target(dist_dir: &std::path::Path, rel_path: &str) -> Option<PathBuf> {
    let canonical_dist = std::fs::canonicalize(dist_dir).ok()?;
    let fallback = canonical_dist.join("index.html");
    let candidate = canonical_dist.join(rel_path);
    let resolved = if candidate.is_file() {
        std::fs::canonicalize(candidate).ok()?
    } else {
        std::fs::canonicalize(&fallback).ok()?
    };
    resolved.starts_with(&canonical_dist).then_some(resolved)
}

/// Safe static asset server for the built React frontend (`frontend/dist`), with SPA fallback.
pub async fn serve_frontend(State(state): State<AppState>, uri: Uri) -> Response {
    let Some(ref dist_dir) = state.frontend_dist else {
        return Html(FALLBACK_HTML).into_response();
    };

    let raw_path = uri.path().trim_start_matches('/');
    let rel_path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    if rel_path.contains("..") || rel_path.contains('\\') {
        return (StatusCode::BAD_REQUEST, "Invalid path").into_response();
    }

    let Some(target) = resolve_frontend_target(dist_dir, rel_path) else {
        return (StatusCode::NOT_FOUND, "Asset not found").into_response();
    };

    match tokio::fs::read(&target).await {
        Ok(bytes) => {
            let mime = mime_for_path(&target);
            ([(header::CONTENT_TYPE, mime)], bytes).into_response()
        }
        Err(_) => Html(FALLBACK_HTML).into_response(),
    }
}

fn mime_for_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|s| s.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "json" => "application/json",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

const FALLBACK_HTML: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>AI Studio v2 Server</title>
<style>body{font-family:system-ui,sans-serif;background:#0b1020;color:#e5e7eb;padding:3rem;max-width:720px;margin:auto}code{background:#182038;padding:2px 6px;border-radius:4px}</style>
</head><body>
<h1>AI Studio v2 Backend Running</h1>
<p>The Rust API &amp; LAN OpenAI bridge are online. Build the React frontend with <code>cd frontend &amp;&amp; npm install &amp;&amp; npm run build</code> to load the full desktop/web workbench.</p>
<p>API health: <a href="/api/health" style="color:#818cf8">/api/health</a></p>
</body></html>"#;

#[cfg(test)]
mod frontend_asset_tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn frontend_target_rejects_symlink_escape() {
        let dist = tempdir().unwrap();
        let outside = tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dist.path().join("escape.txt"),
        )
        .unwrap();

        #[cfg(unix)]
        assert!(resolve_frontend_target(dist.path(), "escape.txt").is_none());
    }
}
