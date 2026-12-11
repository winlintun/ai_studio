#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ai_studio_core::config::AppConfig;
use ai_studio_core::session::SessionStore;
use ai_studio_server::build_router;
use ai_studio_server::state::AppState;
use std::sync::mpsc;

fn main() {
    let config_path = AppConfig::default_config_dir().join("config.toml");
    let mut cfg = AppConfig::load_or_default(&config_path).unwrap_or_default();
    cfg.apply_env_overrides();
    let bind_addr = format!("{}:{}", cfg.lan_server.host, cfg.lan_server.port);

    let sessions_dir = AppConfig::default_data_dir().join("sessions");
    let sessions = SessionStore::new(sessions_dir).expect("session store");
    let state = AppState::new(cfg, config_path, sessions, None);

    // Boot embedded Rust backend server and wait until the TCP socket is bound before opening WebView.
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let addr_for_thread = bind_addr.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async move {
            match tokio::net::TcpListener::bind(&addr_for_thread).await {
                Ok(listener) => {
                    let _ = ready_tx.send(Ok(()));
                    let router = build_router(state);
                    if let Err(e) = axum::serve(listener, router).await {
                        eprintln!("AI Studio backend server error: {e}");
                    }
                }
                Err(e) => {
                    let msg = format!("Failed to bind backend on {addr_for_thread}: {e}");
                    eprintln!("{msg}");
                    let _ = ready_tx.send(Err(msg));
                }
            }
        });
    });

    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(err)) => eprintln!("Warning: {err} (continuing in case an existing server is running)"),
        Err(_) => eprintln!("Warning: backend startup channel closed"),
    }

    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("error while running AI Studio v2 Desktop");
}
