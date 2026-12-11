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

#[test]
fn detect_binary_prefers_explicit_then_lu_llama_server_then_llama_server() {
    use ai_studio_agent::provider::gguf::detect_binary_in_dirs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let dir1 = tempfile::tempdir().unwrap();
    let dir2 = tempfile::tempdir().unwrap();

    // Explicit path wins even if dirs are empty.
    assert_eq!(
        detect_binary_in_dirs(Some("/opt/custom-llama"), &[dir1.path().to_path_buf()]),
        Some("/opt/custom-llama".into())
    );
    // Empty dirs -> None.
    assert_eq!(
        detect_binary_in_dirs(None, &[dir1.path().to_path_buf()]),
        None
    );

    // Only llama-server present -> finds llama-server.
    let llama = dir2.path().join("llama-server");
    std::fs::write(&llama, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&llama, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        detect_binary_in_dirs(
            None,
            &[dir1.path().to_path_buf(), dir2.path().to_path_buf()]
        ),
        Some(llama.to_string_lossy().into_owned())
    );

    // When lu-llama-server is also present, it takes priority over llama-server.
    let lu_llama = dir1.path().join("lu-llama-server");
    std::fs::write(&lu_llama, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&lu_llama, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        detect_binary_in_dirs(
            None,
            &[dir1.path().to_path_buf(), dir2.path().to_path_buf()]
        ),
        Some(lu_llama.to_string_lossy().into_owned())
    );
}

// ---- Round 4 audit fix (N-6) --------------------------------------------------

#[tokio::test]
async fn wait_until_ready_fails_when_child_exits() {
    // N-6: a GGUF server process that dies immediately must not be reported
    // "ready" just because something else answers /health (or nothing does).
    let mut launcher = GgufLauncher::new("sh", "fake.gguf", 0);
    launcher.extra_args.push("-c".into());
    launcher.extra_args.push("exit 0".into());
    launcher.start().await.expect("stub spawns");

    let err = launcher
        .wait_until_ready(std::time::Duration::from_secs(2))
        .await
        .expect_err("child exited — must not be ready");
    assert!(
        err.to_string().to_lowercase().contains("exited"),
        "expected a child-exited error, got: {err}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stop_kills_descendant_processes_in_process_group() {
    // B-7 parity: stopping GgufLauncher must kill the whole process group.
    let mut launcher = GgufLauncher::new("sh", "fake.gguf", 0);
    launcher.extra_args.push("-c".into());
    launcher.extra_args.push("sleep 67 & wait".into());

    launcher.start().await.expect("spawn ok");
    tokio::time::sleep(Duration::from_millis(150)).await;
    launcher.stop().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let probe = std::process::Command::new("sh")
        .arg("-c")
        .arg("ps -eo args | grep -c '[s]leep 67' || true")
        .output()
        .unwrap();
    let count: u32 = String::from_utf8_lossy(&probe.stdout)
        .trim()
        .parse()
        .unwrap_or(1);
    assert_eq!(count, 0, "stop() must kill descendant `sleep 67`");
}
