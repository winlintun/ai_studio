//! TDD tests for the GGUF backend launcher.

use std::time::Duration;

use ai_studio_agent::provider::gguf::{wait_ready, GgufLauncher};

#[test]
fn build_args_contains_model_and_port() {
    let mut launcher = GgufLauncher::new("lu-llama-server", "/models/qwen.gguf", 8123);
    launcher.extra_args.push("-c".into());
    launcher.extra_args.push("2048".into());

    let args = launcher.build_args();
    let joined = args.join(" ");
    assert!(joined.contains("-m /models/qwen.gguf"), "args: {joined}");
    assert!(joined.contains("--port 8123"), "args: {joined}");
    assert!(joined.contains("-c 2048"), "extra args must be forwarded");
}

#[test]
fn base_url_uses_local_port() {
    let launcher = GgufLauncher::new("llama-server", "x.gguf", 9001);
    assert_eq!(launcher.base_url(), "http://127.0.0.1:9001");
}

#[tokio::test]
async fn wait_ready_succeeds_when_health_is_up() {
    let app = axum::Router::new().route("/health", axum::routing::get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let base = format!("http://{addr}");
    wait_ready(&base, Duration::from_secs(5))
        .await
        .expect("ready server must pass");
}

#[tokio::test]
async fn wait_ready_times_out_when_nothing_listens() {
    // Bind then immediately drop so the port is (almost certainly) closed.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let err = wait_ready(&format!("http://{addr}"), Duration::from_millis(300)).await;
    assert!(err.is_err(), "no server → NotReady error");
}

#[tokio::test]
async fn start_stop_lifecycle_with_stub_binary() {
    // `sh -c "sleep 30"` stands in for the llama server process.
    let mut launcher = GgufLauncher::new("sh", "fake.gguf", 0);
    launcher.extra_args.push("-c".into());
    launcher.extra_args.push("sleep 30".into());

    launcher.start().await.expect("stub process should spawn");
    assert!(launcher.is_running());

    launcher.stop().await;
    assert!(!launcher.is_running());
}
