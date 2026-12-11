//! TDD tests for the HF GGUF downloader (mock endpoint — no real network).

use std::sync::Arc;

use ai_studio_agent::provider::hf::{DownloadProgress, HfDownloader};
use tokio::sync::mpsc;

/// Serve `bytes` at `/{repo}/resolve/main/{file}` with Range support.
async fn spawn_hf_mock(repo: &str, file: &str, payload: Arc<Vec<u8>>) -> String {
    use axum::body::Body;
    use axum::http::{HeaderName, HeaderValue, StatusCode};

    let repo = repo.to_string();
    let file = file.to_string();
    let app = axum::Router::new().route(
        &format!("/{repo}/resolve/main/{file}"),
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let payload = payload.clone();
            async move {
                let total = payload.len();
                let range = headers
                    .get(HeaderName::from_static("range"))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|r| r.split('-').next())
                    .and_then(|n| n.parse::<usize>().ok());

                match range {
                    Some(start) if start < total => {
                        let slice = payload[start..].to_vec();
                        let resp = axum::response::Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(
                                "content-range",
                                format!("bytes {start}-{}/{}", total - 1, total),
                            )
                            .header("content-length", slice.len())
                            .body(Body::from(slice))
                            .unwrap();
                        resp
                    }
                    Some(start) if start >= total => axum::response::Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .body(Body::from(vec![]))
                        .unwrap(),
                    _ => axum::response::Response::builder()
                        .header("content-length", total)
                        .header(
                            HeaderName::from_static("x-total-bytes"),
                            HeaderValue::from(total),
                        )
                        .body(Body::from(payload.as_ref().clone()))
                        .unwrap(),
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn download_writes_full_file_and_reports_progress() {
    let payload: Arc<Vec<u8>> = Arc::new((0..250u32).map(|i| (i % 251) as u8).collect());
    let base = spawn_hf_mock("test/model", "model.gguf", payload.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(base);

    let (tx, mut rx) = mpsc::channel(64);
    let path = dl
        .download("test/model", "model.gguf", tx)
        .await
        .expect("download ok");

    let on_disk = std::fs::read(&path).unwrap();
    assert_eq!(on_disk, *payload);

    // Progress must have been reported with the total.
    let mut last = DownloadProgress {
        downloaded: 0,
        total: Some(0),
    };
    while let Some(p) = rx.recv().await {
        last = p;
    }
    assert_eq!(last.total, Some(250));
    assert_eq!(last.downloaded, 250);
}

#[tokio::test]
async fn download_resumes_partial_file() {
    let payload: Arc<Vec<u8>> = Arc::new(vec![7u8; 400]);
    let base = spawn_hf_mock("test/resume", "m.gguf", payload.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(base);

    // Pre-existing partial download of the first 100 bytes.
    let target = dl.target_path("test/resume", "m.gguf");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let partial_path = dl.partial_path("test/resume", "m.gguf");
    std::fs::write(&partial_path, &payload[..100]).unwrap();

    let (tx, _rx) = mpsc::channel(64);
    let path = dl
        .download("test/resume", "m.gguf", tx)
        .await
        .expect("resumed download ok");

    let on_disk = std::fs::read(&path).unwrap();
    assert_eq!(
        on_disk.len(),
        400,
        "partial file must be completed to full length"
    );
    assert_eq!(on_disk, *payload);
    assert!(!partial_path.exists(), "partial file must be cleaned up");
}

#[tokio::test]
async fn download_missing_file_is_an_error() {
    let base = spawn_hf_mock("test/none", "nope.gguf", Arc::new(vec![])).await;
    // Route exists but the mock returns 416 for empty payload ranges; use a
    // genuinely missing route instead.
    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(base);

    let (tx, _rx) = mpsc::channel(64);
    let err = dl
        .download("test/other", "missing.gguf", tx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("status"));
}

// ---- Round 3 audit fixes (S-1 path traversal) -------------------------------

#[tokio::test]
async fn download_rejects_traversal_file() {
    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf());
    let (tx, _rx) = mpsc::channel(4);

    let err = dl
        .download("test/repo", "../../escape-probe-r3.bin", tx)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ai_studio_agent::provider::hf::HfError::BadName(_)),
        "got {err}"
    );
    // nothing outside the cache dir
    assert!(!dir
        .path()
        .parent()
        .unwrap()
        .join("escape-probe-r3.bin")
        .exists());
}

#[tokio::test]
async fn download_rejects_absolute_file() {
    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf());
    let (tx, _rx) = mpsc::channel(4);

    let err = dl
        .download("test/repo", "/etc/passwd", tx)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ai_studio_agent::provider::hf::HfError::BadName(_)),
        "got {err}"
    );
}

#[tokio::test]
async fn download_rejects_traversal_repo() {
    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf());
    let (tx, _rx) = mpsc::channel(4);

    let err = dl.download("../evil/repo", "m.gguf", tx).await.unwrap_err();
    assert!(
        matches!(err, ai_studio_agent::provider::hf::HfError::BadName(_)),
        "got {err}"
    );
}

// ---- v0.2: HF_TOKEN auth + skip-when-cached --------------------------------

#[tokio::test]
async fn download_forwards_hf_token_as_bearer_header() {
    use axum::http::StatusCode;
    use std::sync::Mutex;

    let captured_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let cap = captured_auth.clone();
    let app = axum::Router::new().route(
        "/gated/repo/resolve/main/model.gguf",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let cap = cap.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(String::from);
                *cap.lock().unwrap() = auth.clone();
                if auth.as_deref() == Some("Bearer hf_test_secret_123") {
                    (StatusCode::OK, "gguf-bytes").into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
                }
            }
        }),
    );
    use axum::response::IntoResponse;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf())
        .with_base_url(format!("http://{addr}"))
        .with_token(Some("hf_test_secret_123".into()));

    let (tx, _rx) = mpsc::channel(8);
    let path = dl
        .download("gated/repo", "model.gguf", tx)
        .await
        .expect("authorized download must succeed");
    assert_eq!(std::fs::read(&path).unwrap(), b"gguf-bytes");
    assert_eq!(
        captured_auth.lock().unwrap().as_deref(),
        Some("Bearer hf_test_secret_123")
    );
}

#[tokio::test]
async fn download_if_missing_skips_when_already_cached() {
    let dir = tempfile::tempdir().unwrap();
    // Point base_url to an unreachable port so any network call would fail.
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url("http://127.0.0.1:1");
    let target = dl.target_path("org/repo", "cached.gguf");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"already-here").unwrap();

    let (tx, mut rx) = mpsc::channel(8);
    let (path, skipped) = dl
        .download_if_missing("org/repo", "cached.gguf", tx)
        .await
        .expect("cached file must skip network");
    assert!(skipped, "must report skipped=true");
    assert_eq!(path, target);
    let prog = rx.recv().await.expect("progress notice emitted");
    assert_eq!(prog.downloaded, 12);
    assert_eq!(prog.total, Some(12));
}

// ---- Round 4 audit fix (S-11) -------------------------------------------------

#[test]
fn hf_cache_key_has_no_repo_collision() {
    // S-11: `a/b` and `a--b` must not map to the same cache directory.
    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf());
    assert_ne!(
        dl.target_path("a/b", "m.gguf"),
        dl.target_path("a--b", "m.gguf"),
        "distinct repo ids must have distinct cache keys"
    );
}

#[tokio::test]
async fn zero_byte_existing_file_is_not_trusted() {
    // S-11: a 0-byte leftover must not count as a completed download.
    let payload: Arc<Vec<u8>> = Arc::new(vec![9u8; 32]);
    let base = spawn_hf_mock("test/zero", "m.gguf", payload.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(base);
    let target = dl.target_path("test/zero", "m.gguf");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"").unwrap(); // 0-byte leftover

    let (tx, _rx) = mpsc::channel(8);
    let (path, cached) = dl
        .download_if_missing("test/zero", "m.gguf", tx)
        .await
        .expect("download should proceed");
    assert!(!cached, "0-byte file must not be reported as cached");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        *payload,
        "real payload must replace the leftover"
    );
}

// ---- Safetensors repo support (single + sharded model.safetensors) -----------

#[tokio::test]
async fn list_repo_files_parses_siblings_and_detects_safetensors_bundle() {
    use ai_studio_agent::provider::hf::{
        detect_model_format, select_safetensors_bundle, HfModelFormat,
    };

    let app = axum::Router::new().route(
        "/api/models/google/gemma-mock",
        axum::routing::get(|| async {
            axum::Json(serde_json::json!({
                "siblings": [
                    { "rfilename": "README.md" },
                    { "rfilename": "config.json" },
                    { "rfilename": "tokenizer.json" },
                    { "rfilename": "model.safetensors.index.json" },
                    { "rfilename": "model-00001-of-00002.safetensors" },
                    { "rfilename": "model-00002-of-00002.safetensors" }
                ]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(format!("http://{addr}"));
    let files = dl.list_repo_files("google/gemma-mock").await.unwrap();
    assert_eq!(detect_model_format(&files), HfModelFormat::Safetensors);

    let bundle = select_safetensors_bundle(&files);
    assert!(bundle.contains(&"config.json".to_string()));
    assert!(bundle.contains(&"tokenizer.json".to_string()));
    assert!(bundle.contains(&"model.safetensors.index.json".to_string()));
    assert!(bundle.contains(&"model-00001-of-00002.safetensors".to_string()));
    assert!(bundle.contains(&"model-00002-of-00002.safetensors".to_string()));
    assert!(!bundle.contains(&"README.md".to_string()));
    srv.abort();
}

#[tokio::test]
async fn download_safetensors_repo_fetches_sharded_weights_and_config_files() {
    let app = axum::Router::new()
        .route(
            "/api/models/google/gemma-mock",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "siblings": [
                        { "rfilename": "config.json" },
                        { "rfilename": "tokenizer.json" },
                        { "rfilename": "model.safetensors" },
                        { "rfilename": "README.md" }
                    ]
                }))
            }),
        )
        .route(
            "/google/gemma-mock/resolve/main/config.json",
            axum::routing::get(|| async { r#"{"model_type":"gemma"}"# }),
        )
        .route(
            "/google/gemma-mock/resolve/main/tokenizer.json",
            axum::routing::get(|| async { r#"{"version":"1.0"}"# }),
        )
        .route(
            "/google/gemma-mock/resolve/main/model.safetensors",
            axum::routing::get(|| async { vec![42u8; 64] }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(format!("http://{addr}"));
    let (tx, _rx) = mpsc::channel(32);

    let res = dl
        .download_safetensors_repo("google/gemma-mock", tx)
        .await
        .expect("safetensors repo download ok");
    assert_eq!(res.files_downloaded, 3);
    assert_eq!(res.files_skipped, 0);
    assert_eq!(res.weight_files, vec!["model.safetensors"]);
    assert!(res.repo_dir.join("config.json").is_file());
    assert!(res.repo_dir.join("model.safetensors").is_file());
    srv.abort();
}

#[tokio::test]
async fn download_safetensors_repo_rejects_traversal_in_api_siblings() {
    let app = axum::Router::new().route(
        "/api/models/evil/repo",
        axum::routing::get(|| async {
            axum::Json(serde_json::json!({
                "siblings": [
                    { "rfilename": "../escape.safetensors" }
                ]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(format!("http://{addr}"));
    let err = dl.list_repo_files("evil/repo").await.unwrap_err();
    assert!(
        err.to_string().contains("invalid repo/file name"),
        "got: {err}"
    );
    srv.abort();
}

#[tokio::test]
async fn download_verifies_sha256_etag_and_rejects_corrupt_file() {
    use ai_studio_agent::provider::hf::{sha256_file, HfError};
    use axum::response::IntoResponse;

    // Official NIST SHA-256("abc")
    const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    let app = axum::Router::new()
        .route(
            "/org/good/resolve/main/model.gguf",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::OK,
                    [("x-linked-etag", format!("\"{SHA256_ABC}\""))],
                    b"abc".to_vec(),
                )
                    .into_response()
            }),
        )
        .route(
            "/org/bad/resolve/main/model.gguf",
            axum::routing::get(|| async {
                (
                    axum::http::StatusCode::OK,
                    [("x-linked-etag", format!("\"{SHA256_ABC}\""))],
                    b"corrupted-bytes".to_vec(),
                )
                    .into_response()
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let dl = HfDownloader::new(dir.path().to_path_buf()).with_base_url(format!("http://{addr}"));
    let (tx, _rx) = mpsc::channel(8);

    // Valid SHA-256 passes and sha256_file matches.
    let good_path = dl
        .download("org/good", "model.gguf", tx.clone())
        .await
        .expect("valid sha256 must pass");
    assert_eq!(sha256_file(&good_path).await.unwrap(), SHA256_ABC);

    // Corrupted payload must be rejected with ChecksumMismatch and target must not exist.
    let err = dl
        .download("org/bad", "model.gguf", tx)
        .await
        .expect_err("corrupted payload must fail checksum");
    assert!(
        matches!(err, HfError::ChecksumMismatch { .. }),
        "expected ChecksumMismatch, got: {err:?}"
    );
    assert!(!dl.target_path("org/bad", "model.gguf").exists());
    srv.abort();
}
