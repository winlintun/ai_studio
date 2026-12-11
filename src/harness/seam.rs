//! Capability Seam for Model Backends (`capability-seams` — v1.0).
//!
//! Separates the abstract `LlmProvider` contract (Definition), swappable concrete
//! backend factories (Provider: Ollama / OpenAI-compat / GGUF / Safetensors-vLLM),
//! and callers (Consumer: Agent / LAN Server / GUI).

use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::config::{AppConfig, Backend};
use crate::provider::ollama::OllamaClient;
use crate::provider::openai::OpenAiCompatClient;
use crate::provider::LlmProvider;

/// Metadata describing the currently mounted model backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendDescriptor {
    pub kind: String,
    pub endpoint: String,
    pub model: String,
    pub supports_streaming: bool,
    pub supports_tools: bool,
}

struct SeamState {
    provider: Arc<dyn LlmProvider>,
    descriptor: BackendDescriptor,
}

/// Thread-safe swappable model backend capability seam.
#[derive(Clone)]
pub struct ModelBackendSeam {
    inner: Arc<RwLock<SeamState>>,
}

impl ModelBackendSeam {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let (provider, descriptor) = build_from_config(cfg);
        Self {
            inner: Arc::new(RwLock::new(SeamState {
                provider,
                descriptor,
            })),
        }
    }

    /// Hot-swap the active backend provider from a new [`AppConfig`].
    pub fn swap_from_config(&self, cfg: &AppConfig) {
        let (provider, descriptor) = build_from_config(cfg);
        if let Ok(mut guard) = self.inner.write() {
            guard.provider = provider;
            guard.descriptor = descriptor;
        }
    }

    /// Current concrete [`LlmProvider`] handle for consumers (`Agent`, `Server`).
    pub fn provider(&self) -> Arc<dyn LlmProvider> {
        self.inner
            .read()
            .expect("seam lock poisoned")
            .provider
            .clone()
    }

    /// Current [`BackendDescriptor`] for UI/Monitor introspection.
    pub fn descriptor(&self) -> BackendDescriptor {
        self.inner
            .read()
            .expect("seam lock poisoned")
            .descriptor
            .clone()
    }
}

fn build_from_config(cfg: &AppConfig) -> (Arc<dyn LlmProvider>, BackendDescriptor) {
    let connect = Duration::from_secs(cfg.http_connect_timeout_secs.max(1));
    let timeout = Duration::from_secs(cfg.http_timeout_secs.max(1));
    match &cfg.backend {
        Backend::Ollama { base_url } => (
            Arc::new(OllamaClient::with_timeouts(
                base_url.clone(),
                connect,
                timeout,
            )),
            BackendDescriptor {
                kind: "ollama".into(),
                endpoint: base_url.clone(),
                model: cfg.model.clone(),
                supports_streaming: true,
                supports_tools: true,
            },
        ),
        Backend::OpenAiCompat { base_url, api_key } => (
            Arc::new(OpenAiCompatClient::with_timeouts(
                base_url.clone(),
                api_key.clone(),
                connect,
                timeout,
            )),
            BackendDescriptor {
                kind: "openai-compat".into(),
                endpoint: base_url.clone(),
                model: cfg.model.clone(),
                supports_streaming: true,
                supports_tools: true,
            },
        ),
        Backend::Gguf { port, .. } => {
            let endpoint = format!("http://127.0.0.1:{port}");
            (
                Arc::new(OpenAiCompatClient::with_timeouts(
                    endpoint.clone(),
                    None,
                    connect,
                    timeout,
                )),
                BackendDescriptor {
                    kind: "gguf-local".into(),
                    endpoint,
                    model: cfg.model.clone(),
                    supports_streaming: true,
                    supports_tools: true,
                },
            )
        }
    }
}
