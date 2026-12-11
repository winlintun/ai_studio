use ai_studio_core::config::AppConfig;
use ai_studio_core::session::SessionStore;
use ai_studio_server::run_server;
use ai_studio_server::state::AppState;
use std::path::PathBuf;

#[tokio::main]
async fn main() {
    let config_path = AppConfig::default_config_dir().join("config.toml");
    let mut cfg = AppConfig::load_or_default(&config_path).unwrap_or_default();
    cfg.apply_env_overrides();

    let sessions_dir = AppConfig::default_data_dir().join("sessions");
    let sessions = SessionStore::new(sessions_dir).expect("failed to initialize session store");

    let dist = std::env::var("AI_STUDIO_FRONTEND_DIST")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            let local = PathBuf::from("frontend/dist");
            local.exists().then_some(local)
        });

    let host = cfg.lan_server.host.clone();
    let port = cfg.lan_server.port;
    println!("AI Studio v2 Server listening on http://{host}:{port}");

    let state = AppState::new(cfg, config_path, sessions, dist);
    if let Err(e) = run_server(state).await {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}
