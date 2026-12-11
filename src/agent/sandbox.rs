//! Linux Execution Environments & Tool Authorization Policy Matrix (v0.8).
//!
//! Provides Linux-native `bwrap` (bubblewrap) and `docker` isolated command
//! builders for `execute`, plus a per-tool authorization policy matrix.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Execution environment used by `ToolExecutor` for shell commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionEnv {
    /// Direct host execution (`sh -c`, env-cleared, process-group isolated).
    #[default]
    Host,
    /// Linux `bubblewrap` (`bwrap`) filesystem + network + PID namespace isolation.
    Bubblewrap,
    /// Linux `docker run --rm --network=none --read-only --cap-drop=ALL` container.
    Docker,
}

impl ExecutionEnv {
    pub fn label(self) -> &'static str {
        match self {
            ExecutionEnv::Host => "Host (sh)",
            ExecutionEnv::Bubblewrap => "Bubblewrap (bwrap)",
            ExecutionEnv::Docker => "Docker (isolated)",
        }
    }
}

/// Build the `(program, args)` tuple for running `command` in `env` at `cwd`.
pub fn build_exec_command(
    env: ExecutionEnv,
    cwd: &Path,
    docker_image: &str,
    command: &str,
) -> (String, Vec<String>) {
    let cwd_str = cwd.to_string_lossy().into_owned();
    match env {
        ExecutionEnv::Host => ("sh".into(), vec!["-c".into(), command.into()]),
        ExecutionEnv::Bubblewrap => {
            let mut args: Vec<String> = vec![
                "--unshare-net".into(),
                "--unshare-pid".into(),
                "--unshare-uts".into(),
                "--die-with-parent".into(),
                "--new-session".into(),
                "--ro-bind".into(),
                "/usr".into(),
                "/usr".into(),
                "--ro-bind".into(),
                "/bin".into(),
                "/bin".into(),
                "--ro-bind".into(),
                "/etc".into(),
                "/etc".into(),
                "--proc".into(),
                "/proc".into(),
                "--dev".into(),
                "/dev".into(),
                "--tmpfs".into(),
                "/tmp".into(),
                "--bind".into(),
                cwd_str,
                "/workspace".into(),
                "--chdir".into(),
                "/workspace".into(),
            ];
            for lib in ["/lib", "/lib64"] {
                if Path::new(lib).exists() {
                    args.push("--ro-bind".into());
                    args.push(lib.into());
                    args.push(lib.into());
                }
            }
            args.push("sh".into());
            args.push("-c".into());
            args.push(command.into());
            ("bwrap".into(), args)
        }
        ExecutionEnv::Docker => {
            let image = if docker_image.trim().is_empty() {
                "debian:bookworm-slim"
            } else {
                docker_image.trim()
            };
            // R5-S6: harden container with non-root user, no-new-privileges,
            // memory cap, and `--mount` (safe when workspace path contains `:`).
            let mount = format!("type=bind,source={cwd_str},target=/workspace");
            let mut args = vec![
                "run".into(),
                "--rm".into(),
                "--network=none".into(),
                "--read-only".into(),
                "--cap-drop=ALL".into(),
                "--security-opt=no-new-privileges".into(),
                "--memory=2g".into(),
                "--pids-limit=64".into(),
                "--tmpfs".into(),
                "/tmp:rw,noexec,nosuid,size=64m".into(),
            ];
            #[cfg(unix)]
            {
                let uid = unsafe { libc::geteuid() };
                let gid = unsafe { libc::getegid() };
                args.push("--user".into());
                args.push(format!("{uid}:{gid}"));
                args.push("-e".into());
                args.push("HOME=/tmp".into());
            }
            args.extend([
                "--mount".into(),
                mount,
                "-w".into(),
                "/workspace".into(),
                image.into(),
                "sh".into(),
                "-c".into(),
                command.into(),
            ]);
            ("docker".into(), args)
        }
    }
}

/// Detect which Linux sandbox binaries are installed on `PATH`.
pub fn detect_available_envs() -> Vec<ExecutionEnv> {
    let mut envs = vec![ExecutionEnv::Host];
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = std::env::split_paths(&path_var).collect();
    if dirs.iter().any(|d| d.join("bwrap").is_file()) {
        envs.push(ExecutionEnv::Bubblewrap);
    }
    if dirs.iter().any(|d| d.join("docker").is_file()) {
        envs.push(ExecutionEnv::Docker);
    }
    envs
}

/// Per-tool authorization decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolDecision {
    #[default]
    Allow,
    Deny,
}

/// Interactive tool approval posture (v2.0 M4: Plan / Ask-Per-Tool / Auto-Edit / YOLO).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Read-only planning: reads allowed, all mutations & shell denied.
    Plan,
    /// Prompt before every mutating file tool or shell command.
    AskPerTool,
    /// Auto-allow workspace file edits, prompt before shell `execute` (or destructive ops).
    #[default]
    AutoEdit,
    /// Allow all tools without confirmation (still obeys `ToolPolicyMatrix` & sandbox).
    Yolo,
}

/// Outcome of evaluating [`ApprovalMode::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow,
    RequireConfirmation,
    Deny,
}

impl ApprovalMode {
    pub fn label(self) -> &'static str {
        match self {
            ApprovalMode::Plan => "Plan",
            ApprovalMode::AskPerTool => "Ask",
            ApprovalMode::AutoEdit => "Auto-Edit",
            ApprovalMode::Yolo => "YOLO",
        }
    }

    pub fn decide(self, tool_name: &str, destructive: bool) -> ApprovalDecision {
        let is_read_only = matches!(tool_name, "read_file" | "list_dir");
        let is_file_edit = matches!(tool_name, "write_file" | "edit_file");
        match self {
            ApprovalMode::Plan => {
                if is_read_only {
                    ApprovalDecision::Allow
                } else {
                    ApprovalDecision::Deny
                }
            }
            ApprovalMode::AskPerTool => {
                if is_read_only {
                    ApprovalDecision::Allow
                } else {
                    ApprovalDecision::RequireConfirmation
                }
            }
            ApprovalMode::AutoEdit => {
                if is_read_only || (is_file_edit && !destructive) {
                    ApprovalDecision::Allow
                } else {
                    ApprovalDecision::RequireConfirmation
                }
            }
            ApprovalMode::Yolo => ApprovalDecision::Allow,
        }
    }
}

/// Per-tool authorization policy matrix (`security-and-authorization`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolPolicyMatrix {
    pub read_file: ToolDecision,
    pub list_dir: ToolDecision,
    pub write_file: ToolDecision,
    pub edit_file: ToolDecision,
    pub execute: ToolDecision,
    /// Best-effort heuristic nudge: blocks common network utilities (`curl`, `wget`,
    /// `nc`, `ssh`, `scp`, `rsync`) inside `execute`. For real network isolation, use
    /// `ExecutionEnv::Bubblewrap` or `ExecutionEnv::Docker` (`--network=none`) (R5-S5).
    pub deny_network_commands: bool,
}

impl Default for ToolPolicyMatrix {
    fn default() -> Self {
        Self {
            read_file: ToolDecision::Allow,
            list_dir: ToolDecision::Allow,
            write_file: ToolDecision::Allow,
            edit_file: ToolDecision::Allow,
            execute: ToolDecision::Allow,
            deny_network_commands: false,
        }
    }
}

impl ToolPolicyMatrix {
    /// Validate whether `tool_name` with `args` is permitted under this policy.
    pub fn check_tool(&self, tool_name: &str, args: &Value) -> Result<(), String> {
        let decision = match tool_name {
            "read_file" => self.read_file,
            "list_dir" => self.list_dir,
            "write_file" => self.write_file,
            "edit_file" => self.edit_file,
            "execute" => self.execute,
            _ => ToolDecision::Allow,
        };
        if decision == ToolDecision::Deny {
            return Err(format!("tool `{tool_name}` denied by authorization policy"));
        }
        if tool_name == "execute" && self.deny_network_commands {
            if let Some(cmd) = args.get("command").and_then(Value::as_str) {
                let lower = cmd.to_lowercase();
                let tokens: Vec<String> = lower
                    .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
                    .map(|s| s.trim_matches(|c| c == '"' || c == '\''))
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        Path::new(s)
                            .file_name()
                            .and_then(|f| f.to_str())
                            .unwrap_or(s)
                            .to_string()
                    })
                    .collect();
                for net_bin in [
                    "curl", "wget", "nc", "ncat", "ssh", "scp", "rsync", "telnet",
                ] {
                    if tokens.iter().any(|t| t == net_bin) {
                        return Err(format!(
                            "network command `{net_bin}` blocked by authorization policy"
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}
