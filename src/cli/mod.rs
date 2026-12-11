//! Terminal-first agent surface (qwen-code style).
//!
//! `ai-studio-agent chat` starts an interactive REPL; `ai-studio-agent -p "..."`
//! runs headless. Both reuse the same sandboxed tool executor, providers, and
//! agent loop as the desktop app.

pub mod approval;
pub mod args;
pub mod backend;
pub mod commands;
pub mod editor;
pub mod headless;
pub mod menu;
pub mod render;
pub mod repl;
pub mod session;
pub mod term;
pub mod ui;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::agent::runner::AgentMode;
use crate::config::AppConfig;
use crate::harness::{
    EventBus, OutputCapMiddleware, PolicyMiddleware, SecretRedactionMiddleware, ToolPipeline,
};

/// Terminal system prompt: same capabilities as the GUI agent, phrased for a
/// line-oriented session.
pub const CLI_SYSTEM_PROMPT: &str = "You are ai-studio-agent, an autonomous Linux terminal coding agent. \
You help with software tasks inside the user's workspace using tools (list_dir, read_file, write_file, edit_file, execute). \
IMPORTANT: Complete the entire requested task end-to-end — do NOT stop halfway or only describe what you plan to do. \
Read the relevant files, apply all required edits, run verification commands/tests when appropriate, and only reply with your final summary after the work is complete. \
Prefer small targeted changes; never discard unrelated user work. \
If native tool calling is unavailable on your model, emit a fenced ```json block with {\"name\": \"<tool>\", \"arguments\": {...}} to invoke a tool.";

fn xdg_dir(kind: &str) -> PathBuf {
    let (env, fallback) = match kind {
        "config" => ("XDG_CONFIG_HOME", ".config"),
        _ => ("XDG_DATA_HOME", ".local/share"),
    };
    match std::env::var(env) {
        Ok(p) => PathBuf::from(p),
        Err(_) => {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(fallback)
        }
    }
}

pub fn config_path() -> PathBuf {
    AppConfig::file_path(xdg_dir("config"))
}

pub fn data_dir() -> PathBuf {
    xdg_dir("data").join("ai-studio-agent")
}

/// Load global config plus a workspace profile, mirroring the GUI entry point.
pub fn load_config(path: &Path, workspace: Option<&Path>) -> AppConfig {
    let base = match AppConfig::load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "[ai-studio] warning: failed to load {}: {e} — using defaults",
                path.display()
            );
            AppConfig::default()
        }
    };
    let ws = workspace
        .map(Path::to_path_buf)
        .unwrap_or_else(|| base.workspace_root.clone());
    match AppConfig::load_with_workspace_profile(path, &ws) {
        Ok(mut merged) => {
            merged.workspace_root = ws;
            merged
        }
        Err(e) => {
            eprintln!(
                "[ai-studio] warning: failed to load workspace profile in {}: {e}",
                ws.display()
            );
            let mut fallback = base;
            fallback.workspace_root = ws;
            fallback
        }
    }
}

/// Same middleware chain as the GUI (policy → redaction → output cap).
pub fn build_pipeline(cfg: &AppConfig) -> Arc<ToolPipeline> {
    let mut pipeline = ToolPipeline::new(EventBus::new());
    pipeline.add_middleware(Arc::new(PolicyMiddleware::new(cfg.tool_policy.clone())));
    pipeline.add_middleware(Arc::new(SecretRedactionMiddleware));
    pipeline.add_middleware(Arc::new(OutputCapMiddleware::new(
        cfg.max_output_bytes.max(1024),
    )));
    Arc::new(pipeline)
}

/// System prompt + mode discipline + global/project memory.
pub fn system_prompt(config_path: &Path, cfg: &AppConfig, mode: AgentMode) -> String {
    let mut prompt = format!("{CLI_SYSTEM_PROMPT}{}", mode.system_hint());
    let global = config_path
        .parent()
        .map(|dir| crate::agent::knowledge::load_global_memory(&dir.join("global-memory.md")))
        .unwrap_or_default();
    if !global.trim().is_empty() {
        prompt.push_str("\n\nGlobal Memory:\n");
        prompt.push_str(global.trim());
    }
    let project = crate::agent::knowledge::load_project_memory(&cfg.workspace_root);
    if !project.trim().is_empty() {
        prompt.push_str("\n\nProject Memory:\n");
        prompt.push_str(project.trim());
    }
    prompt
}

/// Entry point called by `main` for every non-empty argument list.
pub fn run(argv: Vec<String>) -> i32 {
    let parsed = match args::parse(&argv) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("ai-studio-agent: {e}\n\n{}", args::usage());
            return 2;
        }
    };
    if parsed.help {
        println!("{}", args::usage());
        return 0;
    }
    if parsed.version {
        println!("{}", args::version_line());
        return 0;
    }

    let cfg_path = config_path();
    let env_ws = std::env::var_os("AI_STUDIO_WORKSPACE")
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    let workspace = parsed.workspace.clone().or(env_ws);
    let mut cfg = load_config(&cfg_path, workspace.as_deref());
    if let Err(e) = backend::apply_overrides(&mut cfg, &parsed) {
        eprintln!("ai-studio-agent: {e}");
        return 2;
    }

    let data = data_dir();
    let sessions_dir = parsed
        .sessions_dir
        .clone()
        .unwrap_or_else(|| data.join("sessions"));
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ai-studio-agent: failed to start async runtime: {e}");
            return 1;
        }
    };

    if parsed.interactive {
        repl::run(
            rt.handle().clone(),
            cfg,
            cfg_path,
            data,
            sessions_dir,
            parsed,
        )
    } else {
        headless::run(
            rt.handle().clone(),
            cfg,
            cfg_path,
            data,
            sessions_dir,
            parsed,
        )
    }
}
