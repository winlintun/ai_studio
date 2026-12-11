//! HuggingFace model downloader (模型下載 — GGUF & Safetensors).
//!
//! Downloads `https://huggingface.co/{repo}/resolve/main/{file}` with resume
//! support (HTTP Range) and byte-progress events. Supports both single-file
//! `.gguf` models and single/sharded `model.safetensors` repositories (including
//! `config.json` / `tokenizer*.json` / `model.safetensors.index.json`).
//! Names are validated against path traversal (Round 3 audit S-1); files are
//! stored under `models--{encoded_repo}/{file}`.

use std::path::PathBuf;

use tokio::io::AsyncWriteExt;

/// Downloader errors.
#[derive(Debug, thiserror::Error)]
pub enum HfError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("bad status: {0}")]
    BadStatus(reqwest::StatusCode),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid repo/file name (路徑越界): {0}")]
    BadName(String),
    #[error("download incomplete: got {got} of {expected} bytes")]
    Incomplete { got: u64, expected: u64 },
    #[error("checksum mismatch: expected sha256 {expected}, got {got}")]
    ChecksumMismatch { expected: String, got: String },
    #[error("no safetensors weight files found in repo `{0}`")]
    NoSafetensorsFound(String),
}

/// Detected weight format of a HuggingFace repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HfModelFormat {
    Gguf,
    Safetensors,
    Unknown,
}

/// Summary returned by [`HfDownloader::download_safetensors_repo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetensorsRepoResult {
    pub repo_dir: PathBuf,
    pub files_downloaded: usize,
    pub files_skipped: usize,
    pub weight_files: Vec<String>,
}

/// Inspect a repository's file list to determine its primary weight format.
pub fn detect_model_format(files: &[String]) -> HfModelFormat {
    if files.iter().any(|f| f.ends_with(".safetensors")) {
        HfModelFormat::Safetensors
    } else if files.iter().any(|f| f.ends_with(".gguf")) {
        HfModelFormat::Gguf
    } else {
        HfModelFormat::Unknown
    }
}

/// Select all files needed to run a local `model.safetensors` (single or sharded)
/// repository: all `*.safetensors` weights, index JSON, and essential config/tokenizer files.
pub fn select_safetensors_bundle(files: &[String]) -> Vec<String> {
    const ESSENTIAL_META: &[&str] = &[
        "config.json",
        "generation_config.json",
        "tokenizer.json",
        "tokenizer_config.json",
        "special_tokens_map.json",
        "tokenizer.model",
        "preprocessor_config.json",
        "chat_template.json",
        "chat_template.jinja",
        "model.safetensors.index.json",
    ];
    let mut selected: Vec<String> = files
        .iter()
        .filter(|f| f.ends_with(".safetensors") || ESSENTIAL_META.contains(&f.as_str()))
        .cloned()
        .collect();
    selected.sort();
    selected
}

/// Detect a local OpenAI-compatible runtime on `PATH` capable of serving
/// `model.safetensors` directories directly on Linux.
pub fn detect_safetensors_runner() -> Option<&'static str> {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    ["vllm", "sglang", "text-generation-launcher"]
        .into_iter()
        .find(|&bin| dirs.iter().any(|d| d.join(bin).is_file()))
}

/// Progress event for a download.
#[derive(Debug, Clone, Copy)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
}

pub struct HfDownloader {
    /// Base URL; override for tests or HF mirrors.
    pub base_url: String,
    /// Where finished and partial files are stored.
    pub cache_dir: PathBuf,
    /// Optional HuggingFace bearer token (defaults to `HF_TOKEN` env var).
    pub token: Option<String>,
    http: reqwest::Client,
}

impl HfDownloader {
    /// Real HuggingFace endpoint with the default cache dir (reads `HF_TOKEN` if set).
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        let token = std::env::var("HF_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            base_url: "https://huggingface.co".into(),
            cache_dir: cache_dir.into(),
            token,
            // Connect timeout only (Round 2 audit 3.5): a total request
            // timeout would kill multi-GB GGUF downloads.
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    /// Override the endpoint base (tests / mirrors).
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base_url = base.into();
        self
    }

    /// Override the bearer token (tests or explicit config).
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    /// Download endpoint for one repo file.
    pub fn url_for(&self, repo: &str, file: &str) -> String {
        format!(
            "{}/{repo}/resolve/main/{file}",
            self.base_url.trim_end_matches('/')
        )
    }

    /// Local cache directory for a repository (`models--{encoded_repo}`).
    pub fn repo_dir(&self, repo: &str) -> PathBuf {
        // S-11 (Round 4): percent-encode `/` and `%` in the repo id so `a/b`
        // and `a--b` can never collide in the cache.
        let encoded = repo.replace('%', "%25").replace('/', "%2F");
        self.cache_dir.join(format!("models--{encoded}"))
    }

    /// Local target path: `models--{encoded_repo}/{file}`.
    pub fn target_path(&self, repo: &str, file: &str) -> PathBuf {
        self.repo_dir(repo).join(file)
    }

    /// Query `{base_url}/api/models/{repo}` and return all validated repository filenames.
    pub async fn list_repo_files(&self, repo: &str) -> Result<Vec<String>, HfError> {
        Self::validate_name(repo)?;
        let url = format!("{}/api/models/{repo}", self.base_url.trim_end_matches('/'));
        let mut request = self.http.get(&url);
        if let Some(tok) = &self.token {
            request = request.bearer_auth(tok);
        }
        let resp = request.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(HfError::BadStatus(status));
        }
        let body: serde_json::Value = resp.json().await?;
        let mut files = Vec::new();
        if let Some(siblings) = body.get("siblings").and_then(|s| s.as_array()) {
            for item in siblings {
                if let Some(name) = item.get("rfilename").and_then(|v| v.as_str()) {
                    // Reject any malicious path traversal from API metadata (S-1).
                    Self::validate_name(name)?;
                    files.push(name.to_string());
                }
            }
        }
        Ok(files)
    }

    /// Download all `*.safetensors` weights (single or sharded) plus essential
    /// config/tokenizer files from a HuggingFace repo into `repo_dir(repo)`.
    pub async fn download_safetensors_repo(
        &self,
        repo: &str,
        progress: tokio::sync::mpsc::Sender<DownloadProgress>,
    ) -> Result<SafetensorsRepoResult, HfError> {
        let all_files = self.list_repo_files(repo).await?;
        let bundle = select_safetensors_bundle(&all_files);
        let weight_files: Vec<String> = bundle
            .iter()
            .filter(|f| f.ends_with(".safetensors"))
            .cloned()
            .collect();
        if weight_files.is_empty() {
            return Err(HfError::NoSafetensorsFound(repo.to_string()));
        }

        let mut files_downloaded = 0usize;
        let mut files_skipped = 0usize;
        for file in &bundle {
            let (_path, skipped) = self
                .download_if_missing(repo, file, progress.clone())
                .await?;
            if skipped {
                files_skipped += 1;
            } else {
                files_downloaded += 1;
            }
        }

        Ok(SafetensorsRepoResult {
            repo_dir: self.repo_dir(repo),
            files_downloaded,
            files_skipped,
            weight_files,
        })
    }

    /// Validate a repo or file name: no absolute paths, no `..`/`.`/empty
    /// components (Round 3 audit S-1 — path traversal).
    fn validate_name(s: &str) -> Result<(), HfError> {
        let bad = || HfError::BadName(s.to_string());
        if s.is_empty() || std::path::Path::new(s).is_absolute() {
            return Err(bad());
        }
        for comp in s.split(['/', '\\']) {
            if comp.is_empty() || comp == "." || comp == ".." {
                return Err(bad());
            }
        }
        Ok(())
    }

    /// Download a repo file with resume; sends progress to `progress`.
    /// Returns the final local path.
    pub async fn download(
        &self,
        repo: &str,
        file: &str,
        progress: tokio::sync::mpsc::Sender<DownloadProgress>,
    ) -> Result<PathBuf, HfError> {
        // S-1: names come from user/model input — never let them escape the
        // cache directory.
        Self::validate_name(repo)?;
        Self::validate_name(file)?;
        let url = self.url_for(repo, file);
        let target = self.target_path(repo, file);
        if tokio::fs::try_exists(&target).await? {
            let size = tokio::fs::metadata(&target).await?.len();
            // S-11 (Round 4): a 0-byte leftover is not a completed download.
            if size > 0 {
                let _ = progress.try_send(DownloadProgress {
                    downloaded: size,
                    total: Some(size),
                });
                return Ok(target);
            }
        }
        let partial = self.partial_path(repo, file);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        // Resume from an existing partial file, if any.
        let existing = if partial.exists() {
            tokio::fs::metadata(&partial).await?.len()
        } else {
            0
        };

        let mut request = self.http.get(&url);
        if let Some(tok) = &self.token {
            request = request.bearer_auth(tok);
        }
        if existing > 0 {
            request = request.header("range", format!("bytes={existing}-"));
        }
        let mut resp = request.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(HfError::BadStatus(status));
        }

        let resumed = status == reqwest::StatusCode::PARTIAL_CONTENT;
        let expected_sha256 = extract_sha256_etag(resp.headers());
        let total: Option<u64> = if resumed {
            resp.headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|cr| cr.rsplit('/').next())
                .and_then(|t| t.parse().ok())
        } else {
            resp.content_length()
        };

        // Append when resuming; otherwise start over (server may have ignored the range).
        let mut file = if resumed {
            let f = tokio::fs::OpenOptions::new()
                .append(true)
                .open(&partial)
                .await?;
            f.set_len(existing).await?; // drop any garbage beyond the resume point
            f
        } else {
            tokio::fs::File::create(&partial).await?
        };

        let mut downloaded = if resumed { existing } else { 0 };
        while let Some(chunk) = resp.chunk().await? {
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            // Progress is best-effort; a full channel must not kill the download.
            let _ = progress.try_send(DownloadProgress { downloaded, total });
        }
        file.flush().await?;
        drop(file);

        // A-7: verify the final size before promoting partial -> target.
        if let Some(expected) = total {
            let got = tokio::fs::metadata(&partial).await?.len();
            if got != expected {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(HfError::Incomplete { got, expected });
            }
        }
        // R5-F2: verify LFS SHA-256 ETag when provided by HuggingFace Hub.
        if let Some(expected) = expected_sha256 {
            let got = sha256_file(&partial).await?;
            if got != expected {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(HfError::ChecksumMismatch { expected, got });
            }
        }

        // Atomic-ish completion: partial → final name (only after integrity passes).
        tokio::fs::rename(&partial, &target).await?;
        let _ = progress.try_send(DownloadProgress { downloaded, total });
        Ok(target)
    }

    /// Like [`HfDownloader::download`], but skips the network call and returns
    /// `(target_path, true)` when the target file already exists in the cache.
    pub async fn download_if_missing(
        &self,
        repo: &str,
        file: &str,
        progress: tokio::sync::mpsc::Sender<DownloadProgress>,
    ) -> Result<(PathBuf, bool), HfError> {
        Self::validate_name(repo)?;
        Self::validate_name(file)?;
        let target = self.target_path(repo, file);
        if tokio::fs::try_exists(&target).await? {
            let size = tokio::fs::metadata(&target).await?.len();
            // S-11 (Round 4): a 0-byte leftover is NOT a completed download —
            // fall through and re-download over it.
            if size > 0 {
                let _ = progress.try_send(DownloadProgress {
                    downloaded: size,
                    total: Some(size),
                });
                return Ok((target, true));
            }
        }
        let path = self.download(repo, file, progress).await?;
        Ok((path, false))
    }

    /// Path of the in-flight partial file for a target.
    pub fn partial_path(&self, repo: &str, file: &str) -> PathBuf {
        let target = self.target_path(repo, file);
        let mut os = target.into_os_string();
        os.push(".part");
        PathBuf::from(os)
    }
}

/// Extract a 64-hex SHA-256 digest from HuggingFace `X-Linked-Etag` or `ETag` headers (R5-F2).
fn extract_sha256_etag(headers: &reqwest::header::HeaderMap) -> Option<String> {
    for name in ["x-linked-etag", "etag"] {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let trimmed = val.trim();
            if trimmed.starts_with("W/") {
                continue;
            }
            let cleaned = trimmed.trim_matches('"');
            if cleaned.len() == 64 && cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(cleaned.to_ascii_lowercase());
            }
        }
    }
    None
}

/// Compute lowercase hex SHA-256 digest of a file using constant-memory async streaming (R5-F2).
pub async fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use tokio::io::AsyncReadExt;
    let mut f = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Pure-Rust streaming FIPS 180-4 SHA-256 (zero extra dependencies, safe Rust).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (k, word) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(*word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}
