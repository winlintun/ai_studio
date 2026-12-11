//! Stdio Model Context Protocol (MCP) Client plugin for `HarnessKernel` (v1.3).
//!
//! Speaks JSON-RPC 2.0 over newline-delimited stdin/stdout with local MCP servers
//! (`initialize`, `notifications/initialized`, `tools/list`, `tools/call`).
//! Discovered tools register into a reversible [`Fiber`] scope as
//! `mcp.<server>.<tool>`, and outputs are secret-redacted and byte-capped.

use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::agent::history::redact_secrets;
use crate::harness::Fiber;
use crate::provider::ToolSpec;

/// Configuration for a local stdio MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
}

fn default_timeout_secs() -> u64 {
    15
}

fn default_max_output_bytes() -> usize {
    64 * 1024
}

impl McpServerConfig {
    pub fn new(name: impl Into<String>, command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args,
            env: Vec::new(),
            timeout_secs: default_timeout_secs(),
            max_output_bytes: default_max_output_bytes(),
        }
    }
}

/// Tool descriptor returned by an MCP server's `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_schema", rename = "inputSchema")]
    pub input_schema: Value,
}

fn default_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

/// MCP client errors.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("mcp io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("mcp json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("mcp request timed out")]
    Timeout,
    #[error("mcp server closed stdout")]
    Closed,
    #[error("mcp protocol error: {0}")]
    Protocol(String),
    #[error("mcp rpc error {code}: {message}")]
    Rpc { code: i64, message: String },
}

/// Live stdio JSON-RPC 2.0 MCP client.
pub struct McpClient {
    server_name: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    timeout: Duration,
    max_output_bytes: usize,
}

impl McpClient {
    /// Spawn the configured MCP server and complete the `initialize` handshake.
    pub async fn connect(cfg: &McpServerConfig) -> Result<Self, McpError> {
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin");
        if let Ok(home) = std::env::var("HOME") {
            cmd.env("HOME", home);
        }
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Protocol("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Protocol("missing child stdout".into()))?;

        let mut client = Self {
            server_name: sanitize_server_name(&cfg.name),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            timeout: Duration::from_secs(cfg.timeout_secs.max(1)),
            max_output_bytes: cfg.max_output_bytes.max(1024),
        };

        let _init_res = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "ai-studio-agent",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;

        client
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(client)
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Query available tools via `tools/list`.
    pub async fn list_tools(&mut self) -> Result<Vec<McpToolInfo>, McpError> {
        let result = self.request("tools/list", json!({})).await?;
        let arr = result
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                McpError::Protocol("tools/list response missing `tools` array".into())
            })?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let info: McpToolInfo = serde_json::from_value(item.clone())?;
            out.push(info);
        }
        Ok(out)
    }

    /// Invoke an MCP tool via `tools/call`, returning secret-redacted and byte-capped text output.
    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String, McpError> {
        let result = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await?;

        let mut parts = Vec::new();
        if let Some(content) = result.get("content").and_then(Value::as_array) {
            for item in content {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            }
        }
        let raw = if parts.is_empty() {
            result.to_string()
        } else {
            parts.join("\n")
        };
        let redacted = redact_secrets(&raw);
        Ok(cap_output(&redacted, self.max_output_bytes))
    }

    /// Register discovered MCP tools into a reversible [`Fiber`] scope as `mcp.<server>.<tool>`.
    pub fn register_tools_into_fiber(&self, fiber: &mut Fiber, tools: &[McpToolInfo]) {
        for t in tools {
            fiber.register_tool(ToolSpec {
                name: format!("mcp.{}.{}", self.server_name, t.name),
                description: t.description.clone(),
                parameters: t.input_schema.clone(),
            });
        }
    }

    /// Terminate the MCP server process cleanly.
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

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))?;
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;

        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;

        let read_fut = async {
            let mut buf = String::new();
            loop {
                buf.clear();
                let n = self.stdout.read_line(&mut buf).await?;
                if n == 0 {
                    return Err(McpError::Closed);
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg: Value = serde_json::from_str(trimmed)?;
                // Skip server notifications (messages without an `id`).
                let Some(resp_id) = msg.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                if resp_id != id {
                    continue;
                }
                if let Some(err) = msg.get("error") {
                    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    let message = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown rpc error")
                        .to_string();
                    return Err(McpError::Rpc { code, message });
                }
                return msg
                    .get("result")
                    .cloned()
                    .ok_or_else(|| McpError::Protocol("missing `result` in rpc response".into()));
            }
        };

        tokio::time::timeout(self.timeout, read_fut)
            .await
            .map_err(|_| McpError::Timeout)?
    }
}

fn sanitize_server_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "server".into()
    } else {
        cleaned
    }
}

fn cap_output(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}...\n[truncated: showed {end} of {} bytes]",
        &s[..end],
        s.len()
    )
}
