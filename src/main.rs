//! Entry point (程式入口) — config, tokio runtime, optional server mode, egui window.

use std::path::PathBuf;

use ai_studio_agent::app::AgentApp;
use ai_studio_agent::config::AppConfig;
use ai_studio_agent::server::{serve, ServerConfig};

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

fn main() -> eframe::Result<()> {
    // --- Terminal CLI (terminal-first mode) -------------------------------
    // Any argument switches to the CLI; no arguments keeps the desktop GUI.
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if ai_studio_agent::cli::args::is_cli_invocation(&cli_args) {
        std::process::exit(ai_studio_agent::cli::run(cli_args));
    }

    // --- Config -----------------------------------------------------------
    let cfg_path = AppConfig::file_path(xdg_dir("config"));
    // L-4 (Round 4): surface malformed config errors instead of silently
    // falling back to defaults (which could drop server_api_key).
    let mut cfg = match AppConfig::load(&cfg_path) {
        Ok(c) => {
            let ws = std::env::var("AI_STUDIO_WORKSPACE")
                .ok()
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .unwrap_or_else(|| c.workspace_root.clone());
            match AppConfig::load_with_workspace_profile(&cfg_path, &ws) {
                Ok(mut merged) => {
                    merged.workspace_root = ws;
                    merged
                }
                Err(e) => {
                    eprintln!(
                        "[ai-studio-agent] warning: failed to load workspace profile in {}: {e} — using global config",
                        ws.display()
                    );
                    let mut fallback = c;
                    fallback.workspace_root = ws;
                    fallback
                }
            }
        }
        Err(e) => {
            eprintln!(
                "[ai-studio-agent] warning: failed to load {}: {e} — using defaults",
                cfg_path.display()
            );
            AppConfig::default()
        }
    };
    cfg.ui_zoom = cfg.ui_zoom.clamp(0.75, 1.75);
    let history_path = xdg_dir("data")
        .join("ai-studio-agent")
        .join("history.jsonl");
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // --- Async runtime on a dedicated thread ------------------------------
    let (handle_tx, handle_rx) = std::sync::mpsc::channel::<tokio::runtime::Handle>();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("failed to build tokio runtime");
        let _ = handle_tx.send(rt.handle().clone());
        rt.block_on(std::future::pending::<()>());
    });
    let rt_handle = handle_rx.recv().expect("runtime handle");

    // --- Optional server mode (伺服器模式) ----------------------------------
    if cfg.server_enabled {
        // S-3: refuse non-loopback binds without an API key.
        if !ai_studio_agent::server::bind_allowed(&cfg.server_bind, cfg.server_api_key.as_deref()) {
            eprintln!(
                "[ai-studio-agent] refusing to start server mode: bind {} is non-loopback and no API key is set. Set server_api_key or bind 127.0.0.1.",
                cfg.server_bind
            );
        } else {
            let provider = ai_studio_agent::app::build_provider(&cfg);
            let scfg = ServerConfig {
                models: vec![cfg.model.clone()],
                api_key: cfg.server_api_key.clone(),
                rate_limit_per_min: cfg.server_rate_limit_per_min,
                max_concurrent: cfg.server_max_concurrent,
            };
            let bind = cfg.server_bind.clone();
            println!(
                "[ai-studio-agent] server mode: http://{bind} (models: {})",
                cfg.model
            );
            rt_handle.spawn(async move {
                if let Err(e) = serve(provider, scfg, &bind).await {
                    eprintln!("[server] {e}");
                }
            });
        }
    }

    // --- Window ------------------------------------------------------------
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([720.0, 480.0])
            .with_title("ai-studio-agent"),
        ..Default::default()
    };

    let cfg2 = cfg.clone();
    let cfg_path2 = cfg_path.clone();
    let history2 = history_path.clone();
    eframe::run_native(
        "ai-studio-agent",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(AgentApp::new(
                rt_handle, cfg2, cfg_path2, history2,
            )))
        }),
    )
}
