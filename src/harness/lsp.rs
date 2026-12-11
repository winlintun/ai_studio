//! Lightweight Stdio LSP Diagnostics Client (v2.0 M4).
//!
//! Speaks standard `Content-Length: N\r\n\r\n<json>` JSON-RPC 2.0 framing over
//! stdio (`initialize`, `initialized`, `textDocument/didOpen`, and collects
//! `textDocument/publishDiagnostics` notifications) so the agent loop can read
//! real compiler/type diagnostics without needing a full IDE.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// One normalized LSP diagnostic entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDiagnostic {
    pub line: u32,
    pub col: u32,
    pub severity: String,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LspError {
    #[error("lsp io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("lsp json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("lsp request timed out")]
    Timeout,
    #[error("lsp server closed stdout")]
    Closed,
    #[error("lsp protocol error: {0}")]
    Protocol(String),
}

/// Minimal stdio LSP client for fetching file diagnostics.
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    timeout: Duration,
}

impl LspClient {
    /// Spawn a stdio language server and complete the `initialize` / `initialized` handshake.
    pub async fn connect(
        command: &str,
        args: &[String],
        root_uri: &str,
        timeout: Duration,
    ) -> Result<Self, LspError> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Protocol("missing lsp stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspError::Protocol("missing lsp stdout".into()))?;

        let mut client = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            timeout: timeout.max(Duration::from_millis(200)),
        };

        let init_id = client.next_id;
        client.next_id += 1;
        client
            .write_frame(&json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "method": "initialize",
                "params": {
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "capabilities": {}
                }
            }))
            .await?;

        // Wait for matching initialize response.
        tokio::time::timeout(client.timeout, async {
            loop {
                let msg = client.read_frame().await?;
                if msg.get("id").and_then(Value::as_u64) == Some(init_id) {
                    return Ok::<_, LspError>(());
                }
            }
        })
        .await
        .map_err(|_| LspError::Timeout)??;

        client
            .write_frame(&json!({
                "jsonrpc": "2.0",
                "method": "initialized",
                "params": {}
            }))
            .await?;

        Ok(client)
    }

    /// Send `textDocument/didOpen` and wait up to `wait` for the first
    /// `textDocument/publishDiagnostics` notification for `uri`.
    pub async fn did_open_and_collect_diagnostics(
        &mut self,
        uri: &str,
        language_id: &str,
        text: &str,
        wait: Duration,
    ) -> Result<Vec<LspDiagnostic>, LspError> {
        self.write_frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": 1,
                    "text": text,
                }
            }
        }))
        .await?;

        let res = tokio::time::timeout(wait, async {
            loop {
                let msg = self.read_frame().await?;
                if msg.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    if params.get("uri").and_then(Value::as_str) == Some(uri) {
                        return Ok::<_, LspError>(parse_diagnostics(&params));
                    }
                }
            }
        })
        .await;

        match res {
            Ok(Ok(diags)) => Ok(diags),
            Ok(Err(e)) => Err(e),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// Shut down the language server cleanly.
    pub async fn shutdown(mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }

    async fn write_frame(&mut self, value: &Value) -> Result<(), LspError> {
        let body = serde_json::to_string(value)?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stdin.write_all(header.as_bytes()).await?;
        self.stdin.write_all(body.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn read_frame(&mut self) -> Result<Value, LspError> {
        let mut content_len: Option<usize> = None;
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line).await?;
            if n == 0 {
                return Err(LspError::Closed);
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(val) = trimmed
                .strip_prefix("Content-Length:")
                .or_else(|| trimmed.strip_prefix("content-length:"))
            {
                content_len = val.trim().parse::<usize>().ok();
            }
        }
        let len = content_len
            .ok_or_else(|| LspError::Protocol("missing Content-Length header".into()))?;
        if len > 4 * 1024 * 1024 {
            return Err(LspError::Protocol("lsp frame exceeds 4 MiB limit".into()));
        }
        let mut body = vec![0u8; len];
        self.stdout.read_exact(&mut body).await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

fn parse_diagnostics(params: &Value) -> Vec<LspDiagnostic> {
    let mut out = Vec::new();
    let Some(arr) = params.get("diagnostics").and_then(Value::as_array) else {
        return out;
    };
    for d in arr {
        let start = d
            .get("range")
            .and_then(|r| r.get("start"))
            .cloned()
            .unwrap_or(Value::Null);
        let line = start.get("line").and_then(Value::as_u64).unwrap_or(0) as u32 + 1;
        let col = start.get("character").and_then(Value::as_u64).unwrap_or(0) as u32 + 1;
        let severity = match d.get("severity").and_then(Value::as_u64).unwrap_or(1) {
            1 => "error",
            2 => "warning",
            3 => "info",
            _ => "hint",
        }
        .to_string();
        let message = d
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        out.push(LspDiagnostic {
            line,
            col,
            severity,
            message,
        });
    }
    out
}

/// Format diagnostics concisely for agent context injection.
pub fn format_diagnostics(file: &str, diags: &[LspDiagnostic]) -> String {
    if diags.is_empty() {
        return format!("{file}: no diagnostics");
    }
    diags
        .iter()
        .map(|d| format!("{file}:{}:{} [{}] {}", d.line, d.col, d.severity, d.message))
        .collect::<Vec<_>>()
        .join("\n")
}
