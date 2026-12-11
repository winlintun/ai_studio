use crate::protocol::CoreResult;
use crate::security::write_atomic_0600;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Ollama,
    OpenAiCompat,
    Gemini,
    Gguf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Read-only planning: mutating tools & shell execution are denied.
    Plan,
    /// Prompt user for approval before mutating files or running shell commands.
    Ask,
    /// Auto-approve file edits, still ask before shell execution.
    AutoEdit,
    /// Auto-approve all workspace-contained tools.
    Yolo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    Host,
    Bubblewrap,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanServerConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub api_key: Option<String>,
    pub max_concurrent: usize,
    pub rate_limit_per_min: u32,
}

impl Default for LanServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".to_string(),
            port: 1858,
            api_key: None,
            max_concurrent: 4,
            rate_limit_per_min: 60,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub provider: ProviderKind,
    pub model: String,
    pub ollama_url: String,
    pub openai_base_url: String,
    #[serde(default)]
    pub openai_api_key: Option<String>,
    pub gemini_base_url: String,
    #[serde(default)]
    pub gemini_api_key: Option<String>,
    #[serde(default)]
    pub gguf_model_path: Option<String>,
    pub gguf_server_bin: String,
    pub gguf_port: u16,
    pub workspace_dir: PathBuf,
    pub approval_mode: ApprovalMode,
    pub sandbox_mode: SandboxMode,
    pub max_turns: usize,
    pub max_output_bytes: usize,
    pub command_timeout_secs: u64,
    pub lan_server: LanServerConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        let workspace_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            provider: ProviderKind::Ollama,
            model: "qwen2.5-coder:7b".to_string(),
            ollama_url: "http://127.0.0.1:11434".to_string(),
            openai_base_url: "http://127.0.0.1:8000/v1".to_string(),
            openai_api_key: None,
            gemini_base_url: "https://generativelanguage.googleapis.com".to_string(),
            gemini_api_key: None,
            gguf_model_path: None,
            gguf_server_bin: "llama-server".to_string(),
            gguf_port: 8081,
            workspace_dir,
            approval_mode: ApprovalMode::Ask,
            sandbox_mode: SandboxMode::Host,
            max_turns: 16,
            max_output_bytes: 64 * 1024,
            command_timeout_secs: 60,
            lan_server: LanServerConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn default_config_dir() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("ai-studio-v2");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("ai-studio-v2");
        }
        PathBuf::from(".ai-studio-v2")
    }

    pub fn default_data_dir() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("ai-studio-v2");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("ai-studio-v2");
        }
        PathBuf::from(".ai-studio-v2-data")
    }

    pub fn load_or_default(path: &Path) -> CoreResult<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&raw)?;
        Ok(cfg)
    }

    pub fn save_atomic(&self, path: &Path) -> CoreResult<()> {
        let encoded = toml::to_string_pretty(self)?;
        write_atomic_0600(path, encoded.as_bytes())
    }

    /// Apply standard environment variable overrides (`AI_STUDIO_*`, `GEMINI_API_KEY`, `OPENAI_API_KEY`).
    pub fn apply_env_overrides(&mut self) {
        if let Ok(ws) = std::env::var("AI_STUDIO_WORKSPACE") {
            if !ws.trim().is_empty() {
                self.workspace_dir = PathBuf::from(ws);
            }
        }
        if let Ok(m) = std::env::var("AI_STUDIO_MODEL") {
            if !m.trim().is_empty() {
                self.model = m;
            }
        }
        if let Ok(p) = std::env::var("AI_STUDIO_PROVIDER") {
            match p.trim().to_ascii_lowercase().as_str() {
                "ollama" => self.provider = ProviderKind::Ollama,
                "openai" | "openai_compat" => self.provider = ProviderKind::OpenAiCompat,
                "gemini" => self.provider = ProviderKind::Gemini,
                "gguf" => self.provider = ProviderKind::Gguf,
                _ => {}
            }
        }
        if let Ok(url) = std::env::var("OLLAMA_HOST") {
            if !url.trim().is_empty() {
                self.ollama_url = url;
            }
        }
        if let Ok(url) = std::env::var("OPENAI_BASE_URL") {
            if !url.trim().is_empty() {
                self.openai_base_url = url;
            }
        }
        if let Ok(key) = std::env::var("OPENAI_API_KEY") {
            if !key.trim().is_empty() {
                self.openai_api_key = Some(key);
            }
        }
        if let Ok(key) = std::env::var("GEMINI_API_KEY") {
            if !key.trim().is_empty() {
                self.gemini_api_key = Some(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_roundtrip_atomic_0600() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = AppConfig {
            model: "gemini-2.5-pro".to_string(),
            provider: ProviderKind::Gemini,
            ..Default::default()
        };
        cfg.save_atomic(&path).unwrap();

        let loaded = AppConfig::load_or_default(&path).unwrap();
        assert_eq!(loaded.model, "gemini-2.5-pro");
        assert_eq!(loaded.provider, ProviderKind::Gemini);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
