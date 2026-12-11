pub mod api;
pub mod lan_bridge;
pub mod state;
pub mod workbench;

use crate::state::AppState;
use ai_studio_core::security::bind_allowed;
use axum::http::{header, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use tokio::net::TcpListener;

/// Simple permissive CORS middleware for local Vite/Tauri dev origins.
async fn cors_middleware(req: axum::extract::Request, next: Next) -> Response {
    if req.method() == Method::OPTIONS {
        let mut resp = Response::new(axum::body::Body::empty());
        add_cors_headers(resp.headers_mut());
        return resp;
    }
    let mut resp = next.run(req).await;
    add_cors_headers(resp.headers_mut());
    resp
}

fn add_cors_headers(headers: &mut axum::http::HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type, Authorization"),
    );
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(api::health))
        .route("/api/config", get(api::get_config).post(api::update_config))
        .route("/api/models", get(api::list_models))
        .route("/api/provider/test", post(api::test_provider_connection))
        .route("/api/sessions", get(api::list_sessions))
        .route(
            "/api/sessions/{id}",
            get(api::get_session).delete(api::delete_session),
        )
        .route("/api/sessions/{id}/branch", post(api::branch_session))
        .route("/api/chat/stream", post(api::chat_stream))
        .route("/api/approvals/{id}", post(api::resolve_approval))
        .route("/api/workspace/browse", post(api::browse_workspace_folder))
        .route("/api/workspace/tree", get(api::workspace_tree))
        .route("/api/workspace/file", get(api::workspace_file))
        .route("/api/workspace/git-diff", get(api::workspace_git_diff))
        .route(
            "/api/workspace/snapshots",
            get(api::list_workspace_snapshots),
        )
        .route(
            "/api/workspace/undo/{id}",
            post(api::undo_workspace_snapshot),
        )
        .route(
            "/api/tasks",
            get(workbench::list_tasks).post(workbench::create_task),
        )
        .route(
            "/api/tasks/{id}/status",
            post(workbench::update_task_status),
        )
        .route(
            "/api/memory",
            get(workbench::get_memory).post(workbench::append_memory),
        )
        .route("/api/wiki", get(workbench::repo_wiki))
        .route("/api/security/scan", get(workbench::security_scan))
        .route("/api/canvas/export", post(workbench::canvas_export))
        .route("/api/goal", post(workbench::run_goal))
        .route(
            "/api/goal/runs",
            get(workbench::list_goal_runs).post(workbench::start_goal_run),
        )
        .route("/api/goal/runs/{id}/pause", post(workbench::pause_goal_run))
        .route(
            "/api/goal/runs/{id}/resume",
            post(workbench::resume_goal_run),
        )
        .route(
            "/api/goal/runs/{id}/approve",
            post(workbench::approve_goal_run),
        )
        .route(
            "/api/goal/runs/{id}/diff",
            get(workbench::goal_run_worktree_diff),
        )
        .route(
            "/api/goal/runs/{id}/merge",
            post(workbench::merge_goal_run_worktree),
        )
        .route(
            "/api/goal/runs/{id}/worktree",
            axum::routing::delete(workbench::discard_goal_run_worktree),
        )
        .route("/api/skills", get(workbench::list_project_skills))
        .route("/api/forge", post(workbench::run_forge))
        .route("/api/hf/files", get(workbench::hf_list_files))
        .route("/api/hf/download", post(workbench::hf_download))
        .route("/api/gguf/start", post(workbench::gguf_start))
        .route("/api/gguf/stop", post(workbench::gguf_stop))
        .route("/api/gguf/browse-file", post(workbench::gguf_browse_file))
        .route(
            "/api/gguf/browse-folder",
            post(workbench::gguf_browse_folder),
        )
        .route("/api/gguf/scan", get(workbench::gguf_scan_folder))
        .route("/v1/models", get(lan_bridge::v1_models))
        .route(
            "/v1/chat/completions",
            post(lan_bridge::v1_chat_completions),
        )
        .fallback(api::serve_frontend)
        .layer(middleware::from_fn(cors_middleware))
        .with_state(state)
}

pub async fn run_server(state: AppState) -> Result<(), String> {
    let (host, port, api_key) = {
        let cfg = state.config.read().await;
        (
            cfg.lan_server.host.clone(),
            cfg.lan_server.port,
            cfg.lan_server.api_key.clone(),
        )
    };

    if !bind_allowed(&host, api_key.as_deref()) {
        return Err(format!(
            "Refusing to bind non-loopback address '{host}' without a configured LAN API key."
        ));
    }

    let addr = format!("{host}:{port}");
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("Failed to bind {addr}: {e}"))?;
    let router = build_router(state);
    axum::serve(listener, router)
        .await
        .map_err(|e| format!("Server error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_studio_core::config::AppConfig;
    use ai_studio_core::protocol::{CoreResult, Message, ProviderChunk, ToolDefinition};
    use ai_studio_core::provider::{LlmProvider, ModelInfo};
    use ai_studio_core::session::SessionStore;
    use async_trait::async_trait;
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::sync::mpsc;

    struct StaticProvider;

    struct FailingListProvider;

    #[async_trait]
    impl LlmProvider for FailingListProvider {
        fn provider_name(&self) -> &'static str {
            "failing"
        }

        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Err(ai_studio_core::protocol::CoreError::Provider {
                status: 502,
                message: "mock provider unreachable".into(),
            })
        }

        async fn chat_stream(
            &self,
            _model: &str,
            _messages: &[ai_studio_core::protocol::Message],
            _tools: &[ai_studio_core::protocol::ToolDefinition],
            _tx: mpsc::Sender<ProviderChunk>,
        ) -> CoreResult<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl LlmProvider for StaticProvider {
        fn provider_name(&self) -> &'static str {
            "static"
        }
        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Ok(vec![ModelInfo {
                id: "qwen2.5-coder:7b".into(),
                provider: "static".into(),
                size_bytes: None,
            }])
        }
        async fn chat_stream(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            tx: mpsc::Sender<ProviderChunk>,
        ) -> CoreResult<()> {
            let _ = tx
                .send(ProviderChunk::TextDelta {
                    text: "Hello from LAN bridge!".into(),
                })
                .await;
            let _ = tx.send(ProviderChunk::Done).await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn server_health_and_lan_bridge_auth_work() {
        let dir = tempdir().unwrap();
        let mut cfg = AppConfig {
            workspace_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        cfg.lan_server.api_key = Some("topsecret".into());

        let store = SessionStore::new(dir.path().join("sessions")).unwrap();
        let mut state = AppState::new(cfg, dir.path().join("config.toml"), store, None);
        state.provider_override = Some(Arc::new(StaticProvider));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let health: serde_json::Value = client
            .get(format!("http://{addr}/api/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["status"], "ok");

        // Unauthorized LAN request is rejected.
        let unauth = client
            .get(format!("http://{addr}/v1/models"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Authorized LAN chat completion succeeds.
        let ok_resp: serde_json::Value = client
            .post(format!("http://{addr}/v1/chat/completions"))
            .bearer_auth("topsecret")
            .json(&serde_json::json!({
                "model": "qwen2.5-coder:7b",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            ok_resp["choices"][0]["message"]["content"],
            "Hello from LAN bridge!"
        );
    }

    #[tokio::test]
    async fn lan_models_surfaces_provider_errors() {
        let dir = tempdir().unwrap();
        let mut cfg = AppConfig {
            workspace_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        cfg.lan_server.enabled = true;
        cfg.lan_server.api_key = Some("topsecret".into());

        let store = SessionStore::new(dir.path().join("sessions")).unwrap();
        let mut state = AppState::new(cfg, dir.path().join("config.toml"), store, None);
        state.provider_override = Some(Arc::new(FailingListProvider));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let res = reqwest::Client::new()
            .get(format!("http://{addr}/v1/models"))
            .bearer_auth("topsecret")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::BAD_GATEWAY);
        let body: serde_json::Value = res.json().await.unwrap();
        assert!(body["error"]
            .as_str()
            .is_some_and(|text| text.contains("mock provider unreachable")));
    }

    #[tokio::test]
    async fn chat_stream_and_interactive_approval_end_to_end() {
        use ai_studio_core::protocol::ToolCall;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ToolCallingProvider {
            step: AtomicUsize,
        }

        #[async_trait]
        impl LlmProvider for ToolCallingProvider {
            fn provider_name(&self) -> &'static str {
                "mock_tool"
            }
            async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
                Ok(vec![])
            }
            async fn chat_stream(
                &self,
                _model: &str,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                tx: mpsc::Sender<ProviderChunk>,
            ) -> CoreResult<()> {
                if self.step.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = tx
                        .send(ProviderChunk::ToolCall {
                            call: ToolCall {
                                id: "tc1".into(),
                                name: "write_file".into(),
                                arguments: serde_json::json!({
                                    "path": "approved.txt",
                                    "content": "approved-ok\n"
                                }),
                            },
                        })
                        .await;
                } else {
                    let _ = tx
                        .send(ProviderChunk::TextDelta {
                            text: "File created.".into(),
                        })
                        .await;
                }
                let _ = tx.send(ProviderChunk::Done).await;
                Ok(())
            }
        }

        let dir = tempdir().unwrap();
        let cfg = AppConfig {
            workspace_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        let store = SessionStore::new(dir.path().join("sessions")).unwrap();
        let mut state = AppState::new(cfg, dir.path().join("config.toml"), store, None);
        state.provider_override = Some(Arc::new(ToolCallingProvider {
            step: AtomicUsize::new(0),
        }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let mut resp = client
            .post(format!("http://{addr}/api/chat/stream"))
            .json(&serde_json::json!({
                "session_id": "s-e2e",
                "prompt": "write approved.txt"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let mut buf = String::new();
        let mut approved = false;
        let mut saw_done = false;

        while let Some(bytes) = resp.chunk().await.unwrap() {
            buf.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim().to_string();
                buf.drain(..=pos);
                if let Some(raw) = line.strip_prefix("data:") {
                    let raw = raw.trim();
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
                        if val["type"] == "approval_required" && !approved {
                            let id = val["pending"]["approval_id"].as_str().unwrap().to_string();
                            approved = true;
                            let c2 = client.clone();
                            tokio::spawn(async move {
                                let _ = c2
                                    .post(format!("http://{addr}/api/approvals/{id}"))
                                    .json(&serde_json::json!("allow_once"))
                                    .send()
                                    .await;
                            });
                        } else if val["type"] == "done" {
                            saw_done = true;
                        }
                    }
                }
            }
        }

        assert!(approved);
        assert!(saw_done);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("approved.txt")).unwrap(),
            "approved-ok\n"
        );

        // Verify pre-edit snapshot was recorded and one-click undo removes the created file.
        let snaps: serde_json::Value = client
            .get(format!("http://{addr}/api/workspace/snapshots"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let snap_id = snaps["snapshots"][0]["id"].as_str().unwrap().to_string();
        let undo_resp = client
            .post(format!("http://{addr}/api/workspace/undo/{snap_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(undo_resp.status(), reqwest::StatusCode::OK);
        assert!(!dir.path().join("approved.txt").exists());
    }

    #[tokio::test]
    async fn audit_e001_e002_e006_e007_e008_regression_tests() {
        use ai_studio_core::protocol::ToolCall;

        struct BlockingApprovalProvider;

        #[async_trait]
        impl LlmProvider for BlockingApprovalProvider {
            fn provider_name(&self) -> &'static str {
                "blocking"
            }
            async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
                Ok(vec![])
            }
            async fn chat_stream(
                &self,
                _model: &str,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                tx: mpsc::Sender<ProviderChunk>,
            ) -> CoreResult<()> {
                let _ = tx
                    .send(ProviderChunk::ToolCall {
                        call: ToolCall {
                            id: "tc-abort".into(),
                            name: "write_file".into(),
                            arguments: serde_json::json!({
                                "path": "should_not_exist.txt",
                                "content": "aborted"
                            }),
                        },
                    })
                    .await;
                let _ = tx.send(ProviderChunk::Done).await;
                Ok(())
            }
        }

        let dir = tempdir().unwrap();
        let cfg = AppConfig {
            workspace_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        let store = SessionStore::new(dir.path().join("sessions")).unwrap();
        let mut state = AppState::new(cfg, dir.path().join("config.toml"), store, None);
        state.provider_override = Some(Arc::new(BlockingApprovalProvider));
        let state_check = state.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();

        // E-006: invalid memory scope returns 400 Bad Request and does not write project memory.
        let bad_mem = client
            .post(format!("http://{addr}/api/memory"))
            .json(&serde_json::json!({ "scope": "invalid", "note": "secret" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_mem.status(), reqwest::StatusCode::BAD_REQUEST);
        assert!(state_check.memory.read_project(dir.path()).is_empty());

        // E-007: non-git workspace returns ok: false with error message.
        let git_json: serde_json::Value = client
            .get(format!("http://{addr}/api/workspace/git-diff"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(git_json["ok"], false);
        assert!(git_json["error"].as_str().unwrap_or("").len() > 3);

        // E-008: stopping GGUF when none is running returns 404.
        let gguf_stop = client
            .post(format!("http://{addr}/api/gguf/stop"))
            .send()
            .await
            .unwrap();
        assert_eq!(gguf_stop.status(), reqwest::StatusCode::NOT_FOUND);

        // E-002: invalid session_id emits structured error + done events on SSE stream.
        let sse_body = client
            .post(format!("http://{addr}/api/chat/stream"))
            .json(&serde_json::json!({
                "session_id": "../escape",
                "prompt": "hello"
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(sse_body.contains("\"type\":\"error\""));
        assert!(sse_body.contains("\"type\":\"done\""));

        // E-001: dropping SSE stream while waiting for approval cancels task & cleans up approval.
        {
            let mut resp = client
                .post(format!("http://{addr}/api/chat/stream"))
                .json(&serde_json::json!({
                    "session_id": "s-abort",
                    "prompt": "write file"
                }))
                .send()
                .await
                .unwrap();
            let mut buf = String::new();
            while let Some(bytes) = resp.chunk().await.unwrap() {
                buf.push_str(&String::from_utf8_lossy(&bytes));
                if buf.contains("\"type\":\"approval_required\"") {
                    break;
                }
            }
            // Drop `resp` here to abort the HTTP connection!
        }

        // Give drop handler a moment to cancel and clean up pending_approvals.
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(state_check.pending_approvals.lock().await.is_empty());
        assert!(!dir.path().join("should_not_exist.txt").exists());
    }

    #[test]
    fn gguf_scan_dir_finds_only_gguf_models() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("qwen-q4.gguf"), b"gguf-bytes").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"ignore").unwrap();
        let sub = dir.path().join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("coder.GGUF"), b"12345").unwrap();

        let files = workbench::scan_gguf_dir(dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|f| f.filename == "qwen-q4.gguf"));
        assert!(files.iter().any(|f| f.filename == "coder.GGUF"));
    }
}
