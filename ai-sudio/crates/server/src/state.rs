use ai_studio_core::agent::ApprovalHook;
use ai_studio_core::config::AppConfig;
use ai_studio_core::knowledge::MemoryStore;
use ai_studio_core::protocol::{ApprovalDecision, PendingApproval};
use ai_studio_core::provider::gguf::GgufServerHandle;
use ai_studio_core::provider::{build_provider, LlmProvider};
use ai_studio_core::session::SessionStore;
use ai_studio_core::tasks::TaskStore;
use ai_studio_core::tools::recovery::RecoveryStore;
use ai_studio_core::workflows::GoalRunStore;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Mutex, RwLock, Semaphore};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<RwLock<AppConfig>>,
    pub config_path: PathBuf,
    pub sessions: Arc<SessionStore>,
    pub tasks: Arc<TaskStore>,
    pub memory: Arc<MemoryStore>,
    pub recovery: RecoveryStore,
    pub goal_runs: Arc<GoalRunStore>,
    pub goal_pause_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    pub gguf_handle: Arc<Mutex<Option<GgufServerHandle>>>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub provider_override: Option<Arc<dyn LlmProvider>>,
    pub lan_semaphore: Arc<Semaphore>,
    pub rate_limiter: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    pub frontend_dist: Option<PathBuf>,
}

impl AppState {
    pub fn new(
        config: AppConfig,
        config_path: PathBuf,
        sessions: SessionStore,
        frontend_dist: Option<PathBuf>,
    ) -> Self {
        let max_concurrent = config.lan_server.max_concurrent.max(1);
        let data_parent = sessions
            .root()
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(AppConfig::default_data_dir);
        Self {
            config: Arc::new(RwLock::new(config)),
            config_path,
            tasks: Arc::new(TaskStore::new(data_parent.join("tasks.json"))),
            memory: Arc::new(MemoryStore::new(data_parent.join("global_memory.md"))),
            recovery: RecoveryStore::new(),
            goal_runs: Arc::new(GoalRunStore::new(data_parent.join("goal_runs.json"))),
            goal_pause_flags: Arc::new(Mutex::new(HashMap::new())),
            gguf_handle: Arc::new(Mutex::new(None)),
            sessions: Arc::new(sessions),
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            provider_override: None,
            lan_semaphore: Arc::new(Semaphore::new(max_concurrent)),
            rate_limiter: Arc::new(Mutex::new(HashMap::new())),
            frontend_dist,
        }
    }

    pub async fn active_provider(&self) -> Arc<dyn LlmProvider> {
        if let Some(ref p) = self.provider_override {
            return p.clone();
        }
        let cfg = self.config.read().await;
        build_provider(&cfg)
    }

    pub async fn check_rate_limit(&self, key: &str, max_per_min: u32) -> bool {
        let mut guard = self.rate_limiter.lock().await;
        let now = Instant::now();
        let window = Duration::from_secs(60);
        let timestamps = guard.entry(key.to_string()).or_default();
        timestamps.retain(|t| now.duration_since(*t) < window);
        if timestamps.len() >= max_per_min as usize {
            return false;
        }
        timestamps.push(now);
        true
    }
}

/// Interactive HTTP approval hook: registers a oneshot channel and waits for `/api/approvals/:id`.
pub struct HttpApprovalHook {
    pub pending: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub owned_ids: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ApprovalHook for HttpApprovalHook {
    async fn request_approval(&self, pending: PendingApproval) -> ApprovalDecision {
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().await;
            map.insert(pending.approval_id.clone(), tx);
        }
        {
            let mut owned = self.owned_ids.lock().await;
            owned.push(pending.approval_id.clone());
        }
        let decision = match tokio::time::timeout(Duration::from_secs(300), rx).await {
            Ok(Ok(decision)) => decision,
            _ => {
                let mut map = self.pending.lock().await;
                map.remove(&pending.approval_id);
                ApprovalDecision::Deny {
                    feedback: Some("Approval timed out or cancelled.".into()),
                }
            }
        };
        {
            let mut owned = self.owned_ids.lock().await;
            owned.retain(|id| id != &pending.approval_id);
        }
        decision
    }
}
