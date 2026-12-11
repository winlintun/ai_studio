use crate::config::SandboxMode;
use crate::protocol::{CoreError, CoreResult};
use crate::security::{cap_output, redact_secrets};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct ExecResult {
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
}

/// Execute a shell command inside `workspace` with clean environment, process-group timeout kill,
/// optional Linux `bwrap` sandboxing, output capping, and secret redaction.
pub async fn execute_command(
    workspace: &Path,
    command: &str,
    sandbox: SandboxMode,
    timeout_secs: u64,
    max_output_bytes: usize,
) -> CoreResult<ExecResult> {
    if command.trim().is_empty() {
        return Err(CoreError::Tool("Command cannot be empty".into()));
    }

    let canon_ws = std::fs::canonicalize(workspace)?;
    let mut cmd = match sandbox {
        SandboxMode::Host => {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(command).current_dir(&canon_ws);
            c
        }
        SandboxMode::Bubblewrap => {
            let mut c = Command::new("bwrap");
            c.args([
                "--ro-bind",
                "/usr",
                "/usr",
                "--ro-bind",
                "/bin",
                "/bin",
                "--ro-bind",
                "/lib",
                "/lib",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--unshare-net",
                "--die-with-parent",
                "--bind",
            ])
            .arg(&canon_ws)
            .arg("/workspace")
            .args(["--chdir", "/workspace", "/bin/sh", "-c"])
            .arg(command);
            c
        }
    };

    cmd.env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::Tool(format!("Failed to spawn command: {e}")))?;
    let pid = child.id();

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stdout {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stderr {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    });

    let wait_res =
        tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), child.wait()).await;
    let (exit_code, timed_out) = match wait_res {
        Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
        Ok(Err(e)) => return Err(CoreError::Tool(format!("Wait error: {e}"))),
        Err(_) => {
            #[cfg(unix)]
            if let Some(p) = pid {
                unsafe {
                    libc::killpg(p as libc::pid_t, libc::SIGKILL);
                }
            }
            let _ = child.kill().await;
            (-1, true)
        }
    };

    let out_bytes = out_task.await.unwrap_or_default();
    let err_bytes = err_task.await.unwrap_or_default();
    let mut combined = String::from_utf8_lossy(&out_bytes).to_string();
    if !err_bytes.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&err_bytes));
    }
    if timed_out {
        combined.push_str(&format!("\n[command timed out after {timeout_secs}s]"));
    }

    Ok(ExecResult {
        exit_code,
        output: redact_secrets(&cap_output(&combined, max_output_bytes)),
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn execute_runs_and_caps_output() {
        let dir = tempdir().unwrap();
        let res = execute_command(dir.path(), "echo hello_world", SandboxMode::Host, 5, 1024)
            .await
            .unwrap();
        assert_eq!(res.exit_code, 0);
        assert!(!res.timed_out);
        assert!(res.output.contains("hello_world"));
    }

    #[tokio::test]
    async fn execute_kills_process_group_on_timeout() {
        let dir = tempdir().unwrap();
        let res = execute_command(dir.path(), "sleep 30", SandboxMode::Host, 1, 1024)
            .await
            .unwrap();
        assert!(res.timed_out);
    }
}
