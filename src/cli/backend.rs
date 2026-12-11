//! Backend resolution and GGUF lifecycle for the terminal agent.

use std::time::Duration;

use crate::agent::runner::AgentMode;
use crate::config::{AppConfig, Backend};
use crate::provider::gguf::{detect_binary, wait_ready, GgufLauncher};

/// Apply CLI flags (highest priority) then environment variables to `cfg`.
///
/// Only the fields needed by the CLI are touched; the rest of the TOML config
/// (server mode, trusted workspaces, tool policy, ...) is preserved.
pub fn apply_overrides(cfg: &mut AppConfig, cli: &crate::cli::args::CliArgs) -> Result<(), String> {
    if let Some(ws) = &cli.workspace {
        if !ws.is_dir() {
            return Err(format!("workspace `{}` is not a directory", ws.display()));
        }
        cfg.workspace_root = ws.clone();
    }
    if let Some(model) = &cli.model {
        cfg.model = model.clone();
    } else if let Ok(model) = std::env::var("AI_STUDIO_MODEL") {
        if !model.trim().is_empty() {
            cfg.model = model.trim().to_string();
        }
    } else if let Ok(model) = std::env::var("OPENAI_MODEL") {
        if !model.trim().is_empty() {
            cfg.model = model.trim().to_string();
        }
    }

    if let Some(backend) = &cli.backend {
        cfg.backend = backend.clone();
    } else {
        cfg.backend = backend_from_env(&cfg.backend)?;
    }

    if let Some(mode) = cli.approval {
        cfg.approval_mode = mode;
    } else if let Ok(value) = std::env::var("AI_STUDIO_APPROVAL") {
        if !value.trim().is_empty() {
            cfg.approval_mode = crate::cli::args::parse_approval(&value)?;
        }
    }

    if let Some(steps) = cli.max_steps {
        cfg.max_steps = steps;
    } else if let Ok(value) = std::env::var("AI_STUDIO_MAX_STEPS") {
        if let Ok(n) = value.trim().parse::<usize>() {
            if n > 0 {
                cfg.max_steps = n;
            }
        }
    }
    Ok(())
}

/// Effective agent mode (CLI flag > Ask/Plan default when no tools allowed).
pub fn agent_mode(cli: &crate::cli::args::CliArgs) -> AgentMode {
    cli.mode.unwrap_or(AgentMode::Agent)
}

fn backend_from_env(current: &Backend) -> Result<Backend, String> {
    let kind = std::env::var("AI_STUDIO_BACKEND")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    match kind.as_deref() {
        Some("ollama") | Some("local") => Ok(Backend::Ollama {
            base_url: ollama_url().unwrap_or_else(|| crate::cli::args::DEFAULT_OLLAMA_URL.into()),
        }),
        Some("openai") | Some("openai-compat") | Some("openai_compat") | Some("api") => {
            let base = std::env::var("OPENAI_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
                .ok_or_else(|| "AI_STUDIO_BACKEND=openai requires OPENAI_BASE_URL".to_string())?;
            Ok(Backend::OpenAiCompat {
                base_url: base,
                api_key: api_key_from_env(),
            })
        }
        Some("gguf") | Some("llama") | Some("llama.cpp") => {
            gguf_from_env(current).ok_or_else(|| {
                "AI_STUDIO_BACKEND=gguf requires AI_STUDIO_GGUF=<model.gguf> (or a config backend)"
                    .to_string()
            })
        }
        Some(other) => Err(format!("unknown AI_STUDIO_BACKEND `{other}`")),
        None => {
            if let Some(base) = std::env::var("OPENAI_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
            {
                return Ok(Backend::OpenAiCompat {
                    base_url: base.trim().to_string(),
                    api_key: api_key_from_env(),
                });
            }
            if let Some(url) = ollama_url() {
                return Ok(Backend::Ollama { base_url: url });
            }
            if let Some(gguf) = gguf_from_env(current) {
                return Ok(gguf);
            }
            Ok(current.clone())
        }
    }
}

fn api_key_from_env() -> Option<String> {
    std::env::var("OPENAI_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn ollama_url() -> Option<String> {
    for key in ["OLLAMA_BASE_URL", "OLLAMA_HOST"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(normalize_base_url(value));
            }
        }
    }
    None
}

fn normalize_base_url(value: &str) -> String {
    if value.starts_with("http://") || value.starts_with("https://") {
        value.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", value.trim_end_matches('/'))
    }
}

fn gguf_from_env(current: &Backend) -> Option<Backend> {
    let path = std::env::var("AI_STUDIO_GGUF")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let (binary, port, extra_args) = match current {
        Backend::Gguf {
            binary,
            port,
            extra_args,
            ..
        } => (binary.clone(), *port, extra_args.clone()),
        _ => (
            std::env::var("AI_STUDIO_LLAMA_BIN").ok(),
            crate::cli::args::DEFAULT_GGUF_PORT,
            Vec::new(),
        ),
    };
    Some(Backend::Gguf {
        model_path: path.into(),
        binary,
        port,
        extra_args,
    })
}

/// Short backend label for the banner/status.
pub fn provider_label(cfg: &AppConfig) -> String {
    match &cfg.backend {
        Backend::Ollama { base_url } => format!("ollama @ {base_url}"),
        Backend::OpenAiCompat { base_url, .. } => format!("openai-compat @ {base_url}"),
        Backend::Gguf {
            model_path, port, ..
        } => format!(
            "gguf {} @ 127.0.0.1:{port}",
            model_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| model_path.to_string_lossy().into_owned())
        ),
    }
}

/// Owns an auto-launched llama-server for the lifetime of the CLI session.
pub struct GgufRuntime {
    launcher: Option<GgufLauncher>,
}

impl GgufRuntime {
    /// Empty runtime (no child process owned).
    pub fn none() -> Self {
        Self { launcher: None }
    }

    /// Start llama-server when the configured backend is GGUF; reuse a server
    /// that is already answering `/health` on the configured port.
    pub fn start_if_needed(rt: &tokio::runtime::Handle, cfg: &AppConfig) -> Result<Self, String> {
        let Backend::Gguf {
            model_path,
            binary,
            port,
            extra_args,
        } = &cfg.backend
        else {
            return Ok(Self { launcher: None });
        };

        let base = format!("http://127.0.0.1:{port}");
        if rt
            .block_on(wait_ready(&base, Duration::from_millis(400)))
            .is_ok()
        {
            eprintln!("[ai-studio] using llama-server already listening on {base}");
            return Ok(Self { launcher: None });
        }

        if !model_path.is_file() {
            return Err(format!(
                "GGUF model not found: {} (set --gguf or backend.model_path)",
                model_path.display()
            ));
        }
        let bin = detect_binary(binary.as_deref()).ok_or_else(|| {
            "no llama.cpp server binary found — install llama-server or pass --llama-bin"
                .to_string()
        })?;
        let mut launcher = GgufLauncher::new(bin.clone(), model_path, *port);
        launcher.extra_args = extra_args.clone();
        rt.block_on(async {
            launcher
                .start()
                .await
                .map_err(|e| format!("launch {bin}: {e}"))?;
            launcher
                .wait_until_ready(Duration::from_secs(60))
                .await
                .map_err(|e| format!("llama-server did not become ready: {e}"))
        })?;
        eprintln!(
            "[ai-studio] llama-server ready on {base} ({})",
            model_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| model_path.to_string_lossy().into_owned())
        );
        Ok(Self {
            launcher: Some(launcher),
        })
    }

    pub fn stop(&mut self, rt: &tokio::runtime::Handle) {
        if let Some(mut launcher) = self.launcher.take() {
            rt.block_on(launcher.stop());
        }
    }

    /// True when this process owns the llama-server child.
    pub fn owns_child(&self) -> bool {
        self.launcher.is_some()
    }
}

impl Drop for GgufRuntime {
    fn drop(&mut self) {
        // Best-effort: `kill_on_drop` on the child handles cleanup when the
        // caller forgot `stop()` (which additionally kills the process group).
        let _ = self.launcher.take();
    }
}
