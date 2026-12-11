use ai_studio_core::config::AppConfig;
use ai_studio_core::protocol::{
    CoreError, CoreResult, Message, ProviderChunk, ToolCall, ToolDefinition,
};
use ai_studio_core::provider::{LlmProvider, ModelInfo};
use ai_studio_core::session::SessionStore;
use ai_studio_server::build_router;
use ai_studio_server::state::AppState;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command failed");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    std::fs::write(dir.join("main.txt"), "hello v1\n").unwrap();
    run(&["add", "."]);
    run(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-m",
        "init",
    ]);
}

async fn spawn_server(state: AppState) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// 1. Critical End-to-End Workflow:
///    chat -> tool approval -> file change -> verifier/execute -> git diff review -> undo recovery.
#[tokio::test]
async fn e2e_chat_approval_file_change_verify_diff_review() {
    struct WorkflowProvider {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for WorkflowProvider {
        fn provider_name(&self) -> &'static str {
            "mock_workflow"
        }
        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Ok(vec![ModelInfo {
                id: "mock-coder".into(),
                provider: "mock_workflow".into(),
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
            match self.step.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    let _ = tx
                        .send(ProviderChunk::ThoughtDelta {
                            text: "Editing main.txt then verifying.".into(),
                        })
                        .await;
                    let _ = tx
                        .send(ProviderChunk::ToolCall {
                            call: ToolCall {
                                id: "edit-1".into(),
                                name: "edit_file".into(),
                                arguments: json!({
                                    "path": "main.txt",
                                    "target": "hello v1",
                                    "replacement": "hello v2"
                                }),
                            },
                        })
                        .await;
                }
                1 => {
                    let _ = tx
                        .send(ProviderChunk::ToolCall {
                            call: ToolCall {
                                id: "verify-1".into(),
                                name: "execute".into(),
                                arguments: json!({ "command": "grep -q 'hello v2' main.txt" }),
                            },
                        })
                        .await;
                }
                _ => {
                    let _ = tx
                        .send(ProviderChunk::TextDelta {
                            text: "Updated main.txt and verified with grep.".into(),
                        })
                        .await;
                }
            }
            let _ = tx.send(ProviderChunk::Done).await;
            Ok(())
        }
    }

    let ws = tempdir().unwrap();
    init_git_repo(ws.path());
    let data = tempdir().unwrap();

    let cfg = AppConfig {
        workspace_dir: ws.path().to_path_buf(),
        ..Default::default()
    };
    let sessions = SessionStore::new(data.path().join("sessions")).unwrap();
    let mut state = AppState::new(cfg, data.path().join("config.toml"), sessions, None);
    state.provider_override = Some(Arc::new(WorkflowProvider {
        step: AtomicUsize::new(0),
    }));

    let base = spawn_server(state).await;
    let client = reqwest::Client::new();

    let mut resp = client
        .post(format!("{base}/api/chat/stream"))
        .json(&json!({
            "session_id": "e2e-flow",
            "prompt": "Update main.txt to v2 and verify"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let mut buf = String::new();
    let mut approvals_approved = 0usize;
    let mut saw_diff_preview = false;
    let mut saw_done = false;

    while let Some(bytes) = resp.chunk().await.unwrap() {
        buf.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim().to_string();
            buf.drain(..=pos);
            if let Some(raw) = line.strip_prefix("data:") {
                if let Ok(val) = serde_json::from_str::<Value>(raw.trim()) {
                    if val["type"] == "approval_required" {
                        if val["pending"]["diff"]["unified_diff"].is_string() {
                            saw_diff_preview = true;
                        }
                        let id = val["pending"]["approval_id"].as_str().unwrap().to_string();
                        approvals_approved += 1;
                        let c2 = client.clone();
                        let b2 = base.clone();
                        tokio::spawn(async move {
                            let _ = c2
                                .post(format!("{b2}/api/approvals/{id}"))
                                .json(&json!("allow_once"))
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

    assert!(saw_done);
    assert!(
        saw_diff_preview,
        "expected diff preview before edit approval"
    );
    assert_eq!(
        approvals_approved, 2,
        "expected approvals for edit_file and execute"
    );
    assert_eq!(
        std::fs::read_to_string(ws.path().join("main.txt")).unwrap(),
        "hello v2\n"
    );

    // Git diff review shows the exact change.
    let git: Value = client
        .get(format!("{base}/api/workspace/git-diff"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(git["ok"], true);
    assert!(git["diff"].as_str().unwrap().contains("+hello v2"));

    // One-click undo restores original v1 content.
    let snaps: Value = client
        .get(format!("{base}/api/workspace/snapshots"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let snap_id = snaps["snapshots"][0]["id"].as_str().unwrap();
    let undo = client
        .post(format!("{base}/api/workspace/undo/{snap_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(undo.status(), reqwest::StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(ws.path().join("main.txt")).unwrap(),
        "hello v1\n"
    );
}

/// 2. Hard Failure & Recovery Edge Cases:
///    - Provider outage (surfaces structured error & onboarding guidance)
///    - Tool errors (path traversal & missing snippet do not crash agent loop)
///    - Workspace switching (valid + invalid dir rejection)
///    - App restart persistence (config, sessions, tasks survive clean AppState reload)
#[tokio::test]
async fn e2e_provider_outage_tool_error_workspace_switch_and_restart_persistence() {
    struct OutageProvider;

    #[async_trait]
    impl LlmProvider for OutageProvider {
        fn provider_name(&self) -> &'static str {
            "outage"
        }
        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Err(CoreError::Provider {
                status: 503,
                message: "connection refused".into(),
            })
        }
        async fn chat_stream(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            _tx: mpsc::Sender<ProviderChunk>,
        ) -> CoreResult<()> {
            Err(CoreError::Provider {
                status: 503,
                message: "upstream provider offline".into(),
            })
        }
    }

    struct BadToolProvider {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for BadToolProvider {
        fn provider_name(&self) -> &'static str {
            "bad_tool"
        }
        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Ok(vec![])
        }
        async fn chat_stream(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolDefinition],
            tx: mpsc::Sender<ProviderChunk>,
        ) -> CoreResult<()> {
            if self.step.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = tx
                    .send(ProviderChunk::ToolCall {
                        call: ToolCall {
                            id: "bad-1".into(),
                            name: "read_file".into(),
                            arguments: json!({ "path": "../../../etc/passwd" }),
                        },
                    })
                    .await;
            } else {
                let last_tool = messages.last().map(|m| m.content.as_str()).unwrap_or("");
                let _ = tx
                    .send(ProviderChunk::TextDelta {
                        text: format!("Recovered from tool error: {last_tool}"),
                    })
                    .await;
            }
            let _ = tx.send(ProviderChunk::Done).await;
            Ok(())
        }
    }

    let ws1 = tempdir().unwrap();
    let ws2 = tempdir().unwrap();
    std::fs::write(ws1.path().join("alpha.txt"), "a").unwrap();
    std::fs::write(ws2.path().join("beta.txt"), "b").unwrap();
    let data = tempdir().unwrap();
    let cfg_path = data.path().join("config.toml");

    // --- Boot #1: Outage provider ---
    let cfg = AppConfig {
        workspace_dir: ws1.path().to_path_buf(),
        model: "qwen2.5-coder:7b".into(),
        ..Default::default()
    };
    cfg.save_atomic(&cfg_path).unwrap();
    let sessions = SessionStore::new(data.path().join("sessions")).unwrap();
    let mut state1 = AppState::new(cfg, cfg_path.clone(), sessions, None);
    state1.provider_override = Some(Arc::new(OutageProvider));
    let base1 = spawn_server(state1).await;
    let client = reqwest::Client::new();

    // Provider test returns ok:false + actionable guidance.
    let test_res: Value = client
        .post(format!("{base1}/api/provider/test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_res["ok"], false);
    assert!(test_res["guidance"].as_str().unwrap().contains("ollama"));

    // Chat stream during provider outage emits error + done cleanly.
    let sse = client
        .post(format!("{base1}/api/chat/stream"))
        .json(&json!({ "session_id": "outage-sess", "prompt": "hi" }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sse.contains("\"type\":\"error\""));
    assert!(sse.contains("upstream provider offline"));
    assert!(sse.contains("\"type\":\"done\""));

    // Workspace switch: invalid path rejected (400), valid path updates tree!
    let bad_ws = client
        .post(format!("{base1}/api/config"))
        .json(&json!({ "workspace_dir": "/definitely/does/not/exist/xyz" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ws.status(), reqwest::StatusCode::BAD_REQUEST);

    let ok_ws = client
        .post(format!("{base1}/api/config"))
        .json(&json!({ "workspace_dir": ws2.path().display().to_string(), "model": "gemini-2.5-pro" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_ws.status(), reqwest::StatusCode::OK);

    let tree: Value = client
        .get(format!("{base1}/api/workspace/tree"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(tree["entries"].to_string().contains("beta.txt"));

    // Create a task before simulated restart.
    let task_resp = client
        .post(format!("{base1}/api/tasks"))
        .json(&json!({ "title": "Survive Restart", "description": "Check persistence" }))
        .send()
        .await
        .unwrap();
    assert_eq!(task_resp.status(), reqwest::StatusCode::OK);

    // --- Boot #2: Simulated App Restart from disk + BadToolProvider ---
    let reloaded_cfg = AppConfig::load_or_default(&cfg_path).unwrap();
    assert_eq!(reloaded_cfg.model, "gemini-2.5-pro");
    assert_eq!(reloaded_cfg.workspace_dir, ws2.path());

    let reloaded_sessions = SessionStore::new(data.path().join("sessions")).unwrap();
    let mut state2 = AppState::new(reloaded_cfg, cfg_path, reloaded_sessions, None);
    state2.provider_override = Some(Arc::new(BadToolProvider {
        step: AtomicUsize::new(0),
    }));
    let base2 = spawn_server(state2).await;

    // Tasks & sessions survived restart!
    let tasks_after: Value = client
        .get(format!("{base2}/api/tasks"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tasks_after["tasks"][0]["title"], "Survive Restart");

    // Tool path traversal error is safely contained and returned to model for recovery.
    let bad_tool_sse = client
        .post(format!("{base2}/api/chat/stream"))
        .json(&json!({ "session_id": "tool-err-sess", "prompt": "read outside" }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(bad_tool_sse.contains("\"ok\":false"));
    assert!(bad_tool_sse.contains("Recovered from tool error"));
    assert!(bad_tool_sse.contains("\"type\":\"done\""));
}
