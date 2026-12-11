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
