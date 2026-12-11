//! End-to-end release smoke tests verifying the Project Charter success metrics:
//! 1. Agent completes a real `read_file -> edit_file -> execute` workflow in a
//!    workspace and persists history with step numbers.
//! 2. Client mode (`OpenAiCompatClient`) connects to server mode (`server::router`)
//!    with Bearer auth, lists models, and completes a streaming tool-calling turn.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ai_studio_agent::agent::history;
use ai_studio_agent::agent::runner::{Agent, AgentEvent};
use ai_studio_agent::agent::tools::ToolExecutor;
use ai_studio_agent::provider::openai::OpenAiCompatClient;
use ai_studio_agent::provider::{
    ChatRequest, ChatResponse, LlmProvider, Message, ProviderError, ToolCall,
};
use ai_studio_agent::server::{router, ServerConfig};
use serde_json::json;

struct ScriptedBackend {
    queue: Mutex<VecDeque<ChatResponse>>,
}

impl ScriptedBackend {
    fn new(responses: Vec<ChatResponse>) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(responses.into()),
        })
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedBackend {
    fn name(&self) -> &str {
        "scripted-e2e"
    }

    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ProviderError::BadResponse("script exhausted".into()))
    }
}

#[tokio::test]
async fn e2e_agent_completes_read_edit_execute_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("greet.sh");
    std::fs::write(&script, "echo hello-v1\n").unwrap();

    let backend = ScriptedBackend::new(vec![
        ChatResponse {
            content: "Reading greet.sh".into(),
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "greet.sh"}),
            }],
        },
        ChatResponse {
            content: "Updating to v2".into(),
            tool_calls: vec![ToolCall {
                id: "c2".into(),
                name: "edit_file".into(),
                arguments: json!({
                    "path": "greet.sh",
                    "old_text": "hello-v1",
                    "new_text": "hello-v2"
                }),
            }],
        },
        ChatResponse {
            content: "Running script".into(),
            tool_calls: vec![ToolCall {
                id: "c3".into(),
                name: "execute".into(),
                arguments: json!({"command": "sh greet.sh"}),
            }],
        },
        ChatResponse::text("Updated greet.sh and verified output: hello-v2"),
    ]);

    let agent = Agent::new(backend, ToolExecutor::new(dir.path()));
    let outcome = agent
        .run("qwen2.5-coder:7b", &[Message::user("bump greet.sh to v2")])
        .await
        .expect("e2e workflow must succeed");

    assert_eq!(outcome.steps.len(), 3);
    assert_eq!(outcome.steps[0].tool_name, "read_file");
    assert_eq!(outcome.steps[1].tool_name, "edit_file");
    assert_eq!(outcome.steps[2].tool_name, "execute");
    assert!(outcome.steps[2].result.contains("hello-v2"));
    assert!(outcome.final_text.contains("hello-v2"));

    // Persist and verify step numbers survive round-trip.
    let hist_path = dir.path().join("history.jsonl");
    let stored = history::from_outcome_tail(1, 0, &outcome.messages);
    history::append_batch(&hist_path, &stored).unwrap();
    let loaded = history::load_all(&hist_path).unwrap();
    assert!(loaded.iter().any(|m| m.role == "tool" && m.step == Some(3)));
}

#[tokio::test]
async fn e2e_client_mode_connects_to_server_mode_with_auth_and_streaming() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("status.txt"), "lan-ready").unwrap();

    let upstream = ScriptedBackend::new(vec![
        ChatResponse {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "lan_1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "status.txt"}),
            }],
        },
        ChatResponse::text("LAN peer confirmed: lan-ready"),
    ]);

    let cfg = ServerConfig {
        models: vec!["qwen2.5-coder:7b".into()],
        api_key: Some("lan-shared-secret".into()),
        rate_limit_per_min: Some(60),
        max_concurrent: 4,
    };
    let app = router(upstream, cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Second machine connects via OpenAiCompatClient (client mode).
    let client =
        OpenAiCompatClient::new(format!("http://{addr}"), Some("lan-shared-secret".into()));
    let models = client.list_models().await.expect("list_models over LAN");
    assert_eq!(models, vec!["qwen2.5-coder:7b"]);

    let agent = Agent::new(client, ToolExecutor::new(dir.path()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let outcome = agent
        .run_streaming(
            "qwen2.5-coder:7b",
            &[Message::user("check status.txt")],
            &tx,
        )
        .await
        .expect("streaming turn over server mode must succeed");
    drop(tx);

    assert_eq!(outcome.final_text, "LAN peer confirmed: lan-ready");
    let mut saw_token = false;
    let mut saw_finished = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            AgentEvent::Token(t) if t.contains("lan-ready") => saw_token = true,
            AgentEvent::Finished { .. } => saw_finished = true,
            _ => {}
        }
    }
    assert!(saw_token, "client must receive streamed tokens from server");
    assert!(saw_finished, "client must receive Finished event");
}
