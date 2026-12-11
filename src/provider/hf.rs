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

        // Atomic-ish completion: partial → final name.
        tokio::fs::rename(&partial, &target).await?;

        // A-7: verify the final size when the total is known — a truncated
        // stream must never be reported as a finished download.
        if let Some(expected) = total {
            let got = tokio::fs::metadata(&target).await?.len();
            if got != expected {
                let _ = tokio::fs::remove_file(&target).await;
                return Err(HfError::Incomplete { got, expected });
            }
        }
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
