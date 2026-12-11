//! TDD tests for the app config (應用設定).

use ai_studio_agent::config::{AppConfig, Backend};

#[test]
fn defaults_are_sane() {
    let cfg = AppConfig::default();
    assert!(matches!(cfg.backend, Backend::Ollama { .. }));
    assert_eq!(cfg.max_steps, 8);
    assert!(!cfg.server_enabled);
}

#[test]
fn save_and_load_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");

    let cfg = AppConfig {
        model: "llama3:8b".into(),
        backend: Backend::OpenAiCompat {
            base_url: "http://192.168.1.20:8080".into(),
            api_key: Some("lan-secret".into()),
        },
        workspace_root: "/home/wangyi/projects".into(),
        server_enabled: true,
        server_bind: "0.0.0.0:9000".into(),
        server_api_key: Some("server-key".into()),
        max_steps: 12,
    };
    cfg.save(&path)
        .expect("save should create parent dirs and write");

    let loaded = AppConfig::load(&path).expect("load should parse");
    assert_eq!(loaded, cfg);
}

#[test]
fn partial_config_falls_back_to_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "model = \"phi4:14b\"\n").unwrap();

    let cfg = AppConfig::load(&path).expect("partial config should load");
    assert_eq!(cfg.model, "phi4:14b");
    assert_eq!(cfg.max_steps, 8, "missing fields use defaults");
    assert!(matches!(cfg.backend, Backend::Ollama { .. }));
}

#[test]
fn load_missing_file_returns_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("does-not-exist.toml");
    let cfg = AppConfig::load(&path).expect("missing file falls back to defaults");
    assert_eq!(cfg, AppConfig::default());
}
