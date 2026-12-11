//! End-to-end tests: spawn the real binary in headless mode against an
//! in-process OpenAI-compatible mock server.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

/// Mock server replaying `responses` in order; returns (base_url, hit counter).
async fn spawn_mock(responses: Vec<Value>) -> (String, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let responses = Arc::new(responses);
    let hits = counter.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let responses = responses.clone();
            let hits = hits.clone();
            async move {
                let index = hits.fetch_add(1, Ordering::SeqCst);
                let body = responses
                    .get(index.min(responses.len().saturating_sub(1)))
                    .cloned()
                    .unwrap_or_else(|| json!({"choices": [{"message": {"content": "done"}}]}));
                Json(body)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), counter)
}

fn tool_call_response(name: &str, arguments: &str) -> Value {
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": name, "arguments": arguments}
                }]
            }
        }]
    })
}

fn text_response(text: &str) -> Value {
    json!({
        "choices": [{"message": {"role": "assistant", "content": text}}]
    })
}

async fn run_binary(
    base_url: &str,
    workspace: &std::path::Path,
    home: &std::path::Path,
    extra: &[&str],
) -> std::process::Output {
    let bin = env!("CARGO_BIN_EXE_ai-studio-agent");
    let mut command = tokio::process::Command::new(bin);
    command
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("OPENAI_BASE_URL", base_url)
        .env("OPENAI_MODEL", "mock-model")
        .arg("run")
        .arg("--workspace")
        .arg(workspace)
        .args(extra);
    tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .expect("headless binary timed out")
        .expect("spawn headless binary")
}

fn json_events(stdout: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_reads_a_workspace_file_through_the_mock_model() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("note.txt"), "payload-42").unwrap();

    let (base, hits) = spawn_mock(vec![
        tool_call_response("read_file", "{\"path\":\"note.txt\"}"),
        text_response("done: payload-42"),
    ])
    .await;

    let output = run_binary(
        &base,
        workspace.path(),
        home.path(),
        &[
            "--json",
            "--no-stream",
            "--approval",
            "yolo",
            "--prompt",
            "read note.txt and report the payload",
        ],
    )
    .await;

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = json_events(&output.stdout);
    let tool_end = events
        .iter()
        .find(|event| event["type"] == "tool_end")
        .unwrap_or_else(|| panic!("no tool_end event in {:?}", events));
    assert!(tool_end["result"].as_str().unwrap().contains("payload-42"));
    let final_event = events
        .iter()
        .find(|event| event["type"] == "final")
        .expect("final event");
    assert!(final_event["text"].as_str().unwrap().contains("payload-42"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_denies_shell_without_yolo_and_reports_the_reason() {
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();

    let (base, _hits) = spawn_mock(vec![
        tool_call_response("execute", "{\"command\":\"git status\"}"),
        text_response("shell was blocked"),
    ])
    .await;

    let output = run_binary(
        &base,
        workspace.path(),
        home.path(),
        &["--json", "--no-stream", "--prompt", "run git status"],
    )
    .await;

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = json_events(&output.stdout);
    let tool_end = events
        .iter()
        .find(|event| event["type"] == "tool_end")
        .unwrap_or_else(|| panic!("no tool_end event in {:?}", events));
    let result = tool_end["result"].as_str().unwrap();
    assert!(result.contains("needs confirmation"), "{result}");
    assert!(result.contains("--yolo"), "{result}");
}
