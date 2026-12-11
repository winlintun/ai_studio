//! GGUF backend launcher — spawns llama.cpp server (`lu-llama-server` /
//! `llama-server`) with a local GGUF file and serves an OpenAI-compatible API.

use std::path::PathBuf;
use std::time::Duration;

use tokio::process::Child;

/// Launcher errors.
#[derive(Debug, thiserror::Error)]
pub enum GgufError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("server not ready within {0:?}")]
    NotReady(Duration),
    #[error("no llama.cpp server binary found (looked for lu-llama-server, llama-server)")]
    BinaryNotFound,
    /// N-6 (Round 4): the spawned server process exited before becoming
    /// ready — whatever answers on the port is NOT our backend.
    #[error("server process exited before becoming ready")]
    ChildExited,
}

/// Auto-detect a llama.cpp server binary on `PATH` (`lu-llama-server` → `llama-server`).
/// If `explicit` is non-empty, returns it directly.
pub fn detect_binary(explicit: Option<&str>) -> Option<String> {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    detect_binary_in_dirs(explicit, &dirs)
}

/// Search `dirs` for `lu-llama-server`, then `llama-server`.
/// Returns `explicit` verbatim when non-empty.
pub fn detect_binary_in_dirs(explicit: Option<&str>, dirs: &[PathBuf]) -> Option<String> {
    if let Some(bin) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(bin.to_string());
    }
    for candidate in ["lu-llama-server", "llama-server"] {
        for dir in dirs {
            let full = dir.join(candidate);
            if is_executable(&full) {
                return Some(full.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn is_executable(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Spawns and manages a llama.cpp server process for one GGUF file.
pub struct GgufLauncher {
    /// Server binary name or path (e.g. `lu-llama-server`, `llama-server`).
    pub binary: String,
    /// GGUF model file to serve.
    pub model_path: PathBuf,
    /// Local port for the OpenAI-compatible API.
    pub port: u16,
    /// Extra CLI args (ctx size, gpu layers, ...).
    pub extra_args: Vec<String>,
    child: Option<Child>,
}

impl GgufLauncher {
    pub fn new(binary: impl Into<String>, model_path: impl Into<PathBuf>, port: u16) -> Self {
        Self {
            binary: binary.into(),
            model_path: model_path.into(),
            port,
            extra_args: Vec::new(),
            child: None,
        }
    }

    /// CLI arguments for the server process.
    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec![
            "-m".to_string(),
            self.model_path.to_string_lossy().into_owned(),
            "--port".to_string(),
            self.port.to_string(),
        ];
        args.extend(self.extra_args.clone());
        args
    }

    /// Base URL of the served API.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Spawn the server process (does not wait for readiness).
    pub async fn start(&mut self) -> Result<(), GgufError> {
        let mut cmd = tokio::process::Command::new(&self.binary);
        cmd.args(self.build_args())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        // B-7 parity: spawn in its own process group so stop() kills descendants.
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        let child = cmd.spawn()?;
        self.child = Some(child);
        Ok(())
    }

    /// Stop the server process (and its whole process group on Unix), if running.
    pub async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                unsafe {
                    libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    /// Whether a server process is running.
    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    /// Like the free [`wait_ready`], but also fails fast when the spawned
    /// server process has already exited (Round 4 audit N-6) — a foreign
    /// service on the port must not be reported as our backend.
    pub async fn wait_until_ready(&mut self, timeout: Duration) -> Result<(), GgufError> {
        let base = self.base_url();
        let http = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Fail fast: our child must still be alive.
            if let Some(child) = self.child.as_mut() {
                match child.try_wait() {
                    Ok(Some(_status)) => return Err(GgufError::ChildExited),
                    Ok(None) => {}
                    Err(_) => return Err(GgufError::ChildExited),
                }
            }
            let attempt = tokio::time::timeout(
                Duration::from_millis(500),
                http.get(format!("{}/health", base.trim_end_matches('/')))
                    .send(),
            );
            if let Ok(Ok(resp)) = attempt.await {
                if resp.status().is_success() {
                    return Ok(());
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(GgufError::NotReady(timeout));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Poll `GET {base_url}/health` until it answers 200, or give up after `timeout`.
pub async fn wait_ready(base_url: &str, timeout: Duration) -> Result<(), GgufError> {
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        // Each poll gets its own short deadline (Round 2 audit 3.5): a
        // stalled-but-accepting server must not outlive `timeout`.
        let attempt = tokio::time::timeout(
            Duration::from_millis(500),
            http.get(format!("{}/health", base_url.trim_end_matches('/')))
                .send(),
        );
        if let Ok(Ok(resp)) = attempt.await {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(GgufError::NotReady(timeout));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
