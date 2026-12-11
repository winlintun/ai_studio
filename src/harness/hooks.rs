//! Lifecycle Hooks (`PreToolUse`, `PostToolUse`, `SessionStart`, `SessionEnd`)
//! wired into `ToolPipeline` (v2.0 M3).
//!
//! Runs user-configured shell hooks with `env_clear()`, minimal `PATH`, bounded
//! timeout, and process-group cleanup. A non-zero exit code from `PreToolUse`
//! blocks the tool call cleanly.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::harness::{ToolCallContext, ToolMiddleware};

/// Supported agent lifecycle hook events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    SessionStart,
    SessionEnd,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "pre_tool_use",
            HookEvent::PostToolUse => "post_tool_use",
            HookEvent::SessionStart => "session_start",
            HookEvent::SessionEnd => "session_end",
        }
    }
}

/// One configured lifecycle hook rule (serializable to `hooks.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRule {
    pub event: HookEvent,
    /// Optional tool name filter (`None` matches all tools).
    #[serde(default)]
    pub tool_matcher: Option<String>,
    /// Shell command executed via `sh -c`.
    pub command: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

fn default_hook_timeout() -> u64 {
    10
}

/// Result of executing matching lifecycle hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunOutcome {
    pub allowed: bool,
    pub message: String,
}

/// Executes configured lifecycle hooks safely with `env_clear()` and timeout.
#[derive(Debug, Clone, Default)]
pub struct HookRunner {
    pub workspace_root: PathBuf,
    pub rules: Vec<HookRule>,
}

impl HookRunner {
    pub fn new(workspace_root: impl Into<PathBuf>, rules: Vec<HookRule>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            rules,
        }
    }

    /// Run all hooks matching `event` (and optional `tool_name`) synchronously with timeout.
    /// Stops on the first non-zero exit code and returns `allowed: false`.
    pub fn run_sync(&self, event: HookEvent, tool_name: Option<&str>) -> HookRunOutcome {
        for rule in &self.rules {
            if rule.event != event {
                continue;
            }
            if let (Some(matcher), Some(actual)) = (&rule.tool_matcher, tool_name) {
                if matcher != "*" && matcher != actual {
                    continue;
                }
            }
            let mut cmd = Command::new("sh");
            cmd.arg("-c")
                .arg(&rule.command)
                .current_dir(&self.workspace_root)
                .env_clear()
                .env("PATH", "/usr/local/bin:/usr/bin:/bin")
                .env("AI_STUDIO_HOOK_EVENT", event.as_str())
                .env("AI_STUDIO_WORKSPACE", &self.workspace_root)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(t) = tool_name {
                cmd.env("AI_STUDIO_TOOL_NAME", t);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    return HookRunOutcome {
                        allowed: false,
                        message: format!("hook spawn failed: {e}"),
                    };
                }
            };

            let deadline = Instant::now() + Duration::from_secs(rule.timeout_secs.max(1));
            let exited = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Some(status),
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            #[cfg(unix)]
                            unsafe {
                                libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
                            }
                            let _ = child.kill();
                            let _ = child.wait();
                            break None;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break None,
                }
            };

            let Some(status) = exited else {
                return HookRunOutcome {
                    allowed: false,
                    message: format!("hook `{}` timed out", rule.command),
                };
            };

            if !status.success() {
                let mut stderr = String::new();
                let mut stdout = String::new();
                if let Some(s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.take(4096).read_to_string(&mut stderr);
                }
                if let Some(s) = child.stdout.take() {
                    use std::io::Read;
                    let _ = s.take(4096).read_to_string(&mut stdout);
                }
                let msg = if !stderr.trim().is_empty() {
                    stderr.trim().to_string()
                } else if !stdout.trim().is_empty() {
                    stdout.trim().to_string()
                } else {
                    format!(
                        "hook `{}` exited with {}",
                        rule.command,
                        status.code().unwrap_or(-1)
                    )
                };
                return HookRunOutcome {
                    allowed: false,
                    message: msg,
                };
            }
        }
        HookRunOutcome {
            allowed: true,
            message: String::new(),
        }
    }

    /// Async wrapper over [`Self::run_sync`] via `spawn_blocking`.
    pub async fn run(&self, event: HookEvent, tool_name: Option<String>) -> HookRunOutcome {
        let clone = self.clone();
        tokio::task::spawn_blocking(move || clone.run_sync(event, tool_name.as_deref()))
            .await
            .unwrap_or(HookRunOutcome {
                allowed: false,
                message: "hook task panicked".into(),
            })
    }
}

/// `ToolPipeline` middleware that runs `PreToolUse` and `PostToolUse` lifecycle hooks.
pub struct HookMiddleware {
    runner: Arc<HookRunner>,
}

impl HookMiddleware {
    pub fn new(runner: Arc<HookRunner>) -> Self {
        Self { runner }
    }
}

impl ToolMiddleware for HookMiddleware {
    fn name(&self) -> &'static str {
        "lifecycle_hooks"
    }

    fn before(&self, ctx: &mut ToolCallContext) -> Result<(), String> {
        let out = self
            .runner
            .run_sync(HookEvent::PreToolUse, Some(&ctx.tool_name));
        if !out.allowed {
            return Err(format!("blocked by pre_tool_use hook: {}", out.message));
        }
        Ok(())
    }

    fn after(&self, ctx: &ToolCallContext, _output: &mut String) {
        let _ = self
            .runner
            .run_sync(HookEvent::PostToolUse, Some(&ctx.tool_name));
    }
}
