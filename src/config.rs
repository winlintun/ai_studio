//! App configuration (應用設定) — TOML file at an XDG-style path.
//!
//! Loaded from `<config_dir>/ai-studio-agent/config.toml`, with sane defaults
//! when missing. Missing fields fall back per-field (`#[serde(default)]`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agent::sandbox::{ApprovalMode, ExecutionEnv, ToolPolicyMatrix};

fn default_gguf_port() -> u16 {
    8081
}

/// LLM backend selection + connection settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Backend {
    /// Local Ollama daemon.
    Ollama { base_url: String },
    /// Any OpenAI-compatible endpoint (llama.cpp server, our server mode, LAN peer).
    OpenAiCompat {
        base_url: String,
        api_key: Option<String>,
    },
    /// Local GGUF model served via external `lu-llama-server` / `llama-server`.
    Gguf {
        model_path: PathBuf,
        /// Optional explicit server binary path; `None` auto-detects on `PATH`.
        #[serde(default)]
        binary: Option<String>,
        #[serde(default = "default_gguf_port")]
        port: u16,
        #[serde(default)]
        extra_args: Vec<String>,
    },
}

impl Default for Backend {
    fn default() -> Self {
        Backend::Ollama {
            base_url: "http://127.0.0.1:11434".into(),
        }
    }
}

/// Full application config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Model name passed to the backend.
    pub model: String,
    /// Active backend.
    pub backend: Backend,
    /// Workspace root for the sandboxed tool executor.
    pub workspace_root: PathBuf,
    /// Serve the model over LAN (伺服器模式).
    pub server_enabled: bool,
    /// Bind address for server mode, e.g. `0.0.0.0:8080`.
    pub server_bind: String,
    /// Optional bearer token required by server mode clients.
    pub server_api_key: Option<String>,
    /// Max agent loop steps.
    pub max_steps: usize,
    /// Optional command allow-list for `execute` (empty = unrestricted).
    pub command_allowlist: Vec<String>,
    /// Block destructive shell commands unless explicitly disabled/confirmed.
    pub block_destructive: bool,
    /// Approximate context token budget (0 = unlimited).
    pub max_context_tokens: usize,
    /// HTTP connect timeout for LLM providers (seconds).
    pub http_connect_timeout_secs: u64,
    /// HTTP total request timeout for LLM providers (seconds).
    pub http_timeout_secs: u64,
    /// HTTP connect timeout for HuggingFace downloads (seconds).
    pub hf_connect_timeout_secs: u64,
    /// Per-poll timeout when waiting for GGUF server `/health` (milliseconds).
    pub health_poll_timeout_ms: u64,
    /// Max bytes returned by `read_file` / `list_dir` / `execute`.
    pub max_output_bytes: usize,
    /// Timeout for shell commands in `execute` (seconds).
    pub command_timeout_secs: u64,
    /// Number of history lines restored at GUI startup.
    pub history_tail_lines: usize,
    /// Max concurrent upstream requests in server mode.
    pub server_max_concurrent: usize,
    /// Optional per-IP rate limit (requests per 60s) in server mode.
    pub server_rate_limit_per_min: Option<u32>,
    /// Execution environment for `execute` (`host`, `bubblewrap`, `docker`) (v0.8).
    pub execution_env: ExecutionEnv,
    /// Docker image used when `execution_env` is `Docker` (v0.8).
    pub docker_image: String,
    /// Per-tool authorization policy matrix (v0.8).
    pub tool_policy: ToolPolicyMatrix,
    /// Interactive tool approval posture (`plan` / `ask_per_tool` / `auto_edit` / `yolo`).
    pub approval_mode: ApprovalMode,
    /// Persistent desktop UI zoom factor (`Ctrl+` / `Ctrl-` / `Ctrl+0`, clamped 0.75..=1.75).
    pub ui_zoom: f32,
    /// Workspaces explicitly trusted by the user to apply privileged
    /// `.ai-studio/profile.toml` overrides (execution_env, allowlist, policy) (R5-S2).
    pub trusted_workspaces: Vec<PathBuf>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            model: "qwen2.5-coder:7b".into(),
            backend: Backend::default(),
            workspace_root: PathBuf::from("."),
            server_enabled: false,
            server_bind: "0.0.0.0:8080".into(),
            server_api_key: None,
            max_steps: 20,
            command_allowlist: Vec::new(),
            block_destructive: false,
            max_context_tokens: 8192,
            http_connect_timeout_secs: 5,
            http_timeout_secs: 600,
            hf_connect_timeout_secs: 10,
            health_poll_timeout_ms: 500,
            max_output_bytes: 64 * 1024,
            command_timeout_secs: 30,
            history_tail_lines: 200,
            server_max_concurrent: 4,
            server_rate_limit_per_min: Some(60),
            execution_env: ExecutionEnv::Host,
            docker_image: "debian:bookworm-slim".into(),
            tool_policy: ToolPolicyMatrix::default(),
            approval_mode: ApprovalMode::AutoEdit,
            ui_zoom: 1.0,
            trusted_workspaces: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Default config file path under the given config directory.
    pub fn file_path(config_dir: impl AsRef<Path>) -> PathBuf {
        config_dir
            .as_ref()
            .join("ai-studio-agent")
            .join("config.toml")
    }

    /// Load config from `path`; falls back to defaults per missing field,
    /// and entirely when the file does not exist yet.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path.as_ref()) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Returns true if `workspace_root` (canonicalized) is in `self.trusted_workspaces`.
    pub fn is_workspace_trusted(&self, workspace_root: impl AsRef<Path>) -> bool {
        let Ok(canon_ws) = workspace_root.as_ref().canonicalize() else {
            return false;
        };
        self.trusted_workspaces.iter().any(|p| {
            p.canonicalize()
                .map(|c| c == canon_ws)
                .unwrap_or_else(|_| p == &canon_ws)
        })
    }

    /// Load global config from `global_path`, then layer any optional
    /// workspace-local overrides from `<workspace_root>/.ai-studio/profile.toml`
    /// without mutating the global config file (v1.0 Profile & Patch Config).
    ///
    /// Security (R5-S1, R5-S2):
    /// - Refuses symlinked `.ai-studio` or `profile.toml`.
    /// - Safe keys (`model`, `max_steps`, `max_context_tokens`) always apply.
    /// - Privileged keys (`execution_env`, `docker_image`, `command_allowlist`,
    ///   `block_destructive`, `tool_policy`) apply ONLY if the workspace is listed
    ///   in `trusted_workspaces` (stored in the user config file).
    pub fn load_with_workspace_profile(
        global_path: impl AsRef<Path>,
        workspace_root: impl AsRef<Path>,
    ) -> Result<Self, ConfigError> {
        use std::io::Read;
        let mut cfg = Self::load(global_path)?;
        let ws = workspace_root.as_ref();
        let profile_path =
            match crate::agent::knowledge::validate_studio_path_no_symlink(ws, &["profile.toml"]) {
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(cfg),
                Err(e) => {
                    eprintln!("[ai-studio-agent] warning: ignoring .ai-studio/profile.toml: {e}");
                    return Ok(cfg);
                }
            };
        let mut raw = String::new();
        crate::agent::knowledge::open_studio_read(&profile_path)?
            .take(64 * 1024)
            .read_to_string(&mut raw)?;
        let patch: WorkspaceProfile = toml::from_str(&raw)?;
        let trusted = cfg.is_workspace_trusted(ws);
        if patch.has_privileged_overrides() && !trusted {
            eprintln!(
                "[ai-studio-agent] warning: workspace {} is not in trusted_workspaces; ignoring privileged keys in .ai-studio/profile.toml",
                ws.display()
            );
        }
        patch.apply_to_with_trust(&mut cfg, trusted);
        Ok(cfg)
    }

    /// Save config to `path` as TOML. Atomic (temp + fsync + rename, B-5) and
    /// owner-only (`0o600`, S-4).
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        use std::io::Write;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        {
            #[cfg(unix)]
            use std::os::unix::fs::OpenOptionsExt;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Config errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("toml parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("toml serialize error: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Optional per-workspace config patch loaded from `<workspace>/.ai-studio/profile.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceProfile {
    pub model: Option<String>,
    pub execution_env: Option<ExecutionEnv>,
    pub docker_image: Option<String>,
    pub command_allowlist: Option<Vec<String>>,
    pub block_destructive: Option<bool>,
    pub max_steps: Option<usize>,
    pub max_context_tokens: Option<usize>,
    pub tool_policy: Option<ToolPolicyMatrix>,
}

impl WorkspaceProfile {
    /// Returns true if this profile specifies any security-sensitive override.
    pub fn has_privileged_overrides(&self) -> bool {
        self.execution_env.is_some()
            || self.docker_image.is_some()
            || self.command_allowlist.is_some()
            || self.block_destructive.is_some()
            || self.tool_policy.is_some()
    }

    /// Apply only non-security-sensitive overrides (`model`, `max_steps`, `max_context_tokens`).
    pub fn apply_safe(&self, cfg: &mut AppConfig) {
        if let Some(m) = &self.model {
            cfg.model = m.clone();
        }
        if let Some(s) = self.max_steps {
            cfg.max_steps = s;
        }
        if let Some(c) = self.max_context_tokens {
            cfg.max_context_tokens = c;
        }
    }

    /// Apply security-sensitive overrides (only call for explicitly trusted workspaces).
    pub fn apply_privileged(&self, cfg: &mut AppConfig) {
        if let Some(env) = self.execution_env {
            cfg.execution_env = env;
        }
        if let Some(img) = &self.docker_image {
            cfg.docker_image = img.clone();
        }
        if let Some(allow) = &self.command_allowlist {
            cfg.command_allowlist = allow.clone();
        }
        if let Some(b) = self.block_destructive {
            cfg.block_destructive = b;
        }
        if let Some(p) = &self.tool_policy {
            cfg.tool_policy = p.clone();
        }
    }

    /// Apply safe overrides, and privileged overrides only when `allow_privileged` is true.
    pub fn apply_to_with_trust(&self, cfg: &mut AppConfig, allow_privileged: bool) {
        self.apply_safe(cfg);
        if allow_privileged {
            self.apply_privileged(cfg);
        }
    }

    /// Backwards-compatible helper: applies safe keys only (never silently downgrades security).
    pub fn apply_to(&self, cfg: &mut AppConfig) {
        self.apply_safe(cfg);
    }
}
