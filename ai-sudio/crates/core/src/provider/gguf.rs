use crate::protocol::{CoreError, CoreResult};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

/// Manages a local `llama-server` process for GGUF models with clean process-group teardown.
pub struct GgufServerHandle {
    child: Child,
    port: u16,
}

impl GgufServerHandle {
    pub fn spawn(server_bin: &str, model_path: &Path, port: u16) -> CoreResult<Self> {
        if !model_path.exists() {
            return Err(CoreError::Config(format!(
                "GGUF model file not found: {}",
                model_path.display()
            )));
        }

        let mut cmd = Command::new(server_bin);
        cmd.arg("-m")
            .arg(model_path)
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let child = cmd.spawn().map_err(|e| {
            CoreError::Config(format!("Failed to spawn GGUF server '{server_bin}': {e}"))
        })?;

        Ok(Self { child, port })
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    pub async fn wait_until_ready(&self, timeout: Duration) -> CoreResult<()> {
        let client = reqwest::Client::new();
        let health_url = format!("http://127.0.0.1:{}/health", self.port);
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if let Ok(resp) = client.get(&health_url).send().await {
                if resp.status().is_success() {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(CoreError::Config(format!(
            "Timed out waiting for GGUF server on port {}",
            self.port
        )))
    }

    pub fn stop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for GgufServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
