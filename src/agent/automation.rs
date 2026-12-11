//! Local Automations & Forge Parallel Multi-Worker Orchestration (v0.8).

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use super::runner::{Agent, AgentMode};
use super::tools::ToolExecutor;
use crate::harness::ToolPipeline;
use crate::provider::{LlmProvider, Message};

/// One saved local automation prompt rule (`automations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationRule {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub interval_minutes: u64,
    pub enabled: bool,
}

/// Persistent store for local automations (`automations.json`, atomic `0600`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationStore {
    pub rules: Vec<AutomationRule>,
}

impl AutomationStore {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Ok(serde_json::from_str(&raw).unwrap_or_default()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn add_rule(
        &mut self,
        name: impl Into<String>,
        prompt: impl Into<String>,
        interval_minutes: u64,
    ) -> AutomationRule {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let rule = AutomationRule {
            id: format!("auto-{now}-{}", self.rules.len()),
            name: name.into(),
            prompt: prompt.into(),
            interval_minutes: interval_minutes.max(1),
            enabled: true,
        };
        self.rules.push(rule.clone());
        rule
    }

    pub fn toggle_rule(&mut self, id: &str) {
        if let Some(r) = self.rules.iter_mut().find(|r| r.id == id) {
            r.enabled = !r.enabled;
        }
    }

    pub fn remove_rule(&mut self, id: &str) {
        self.rules.retain(|r| r.id != id);
    }
}

/// One independent worker task for Forge parallel orchestration (`forge`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeTask {
    pub title: String,
    pub prompt: String,
}

/// Result produced by one Forge worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeWorkerResult {
    pub title: String,
    pub ok: bool,
    pub output: String,
}

/// Execute multiple independent `Agent` workers concurrently with bounded concurrency,
/// returning results in the exact input order.
///
/// Every worker clones the caller-supplied `executor` and attaches `pipeline` so Forge
/// inherits the exact sandbox (`ExecutionEnv`), allowlist, `ToolPolicyMatrix`, and
/// `ToolPipeline` middlewares configured for chat (R5-S3).
#[allow(clippy::too_many_arguments)]
pub async fn run_forge_parallel(
    provider: Arc<dyn LlmProvider>,
    executor: ToolExecutor,
    pipeline: Option<Arc<ToolPipeline>>,
    model: String,
    mode: AgentMode,
    max_steps: usize,
    max_context_tokens: usize,
    tasks: Vec<ForgeTask>,
    max_concurrency: usize,
) -> Vec<ForgeWorkerResult> {
    let sem = Arc::new(Semaphore::new(max_concurrency.max(1)));
    let mut handles = Vec::with_capacity(tasks.len());

    for (idx, task) in tasks.into_iter().enumerate() {
        let sem = sem.clone();
        let provider = provider.clone();
        let worker_executor = executor.clone();
        let worker_pipeline = pipeline.clone();
        let model = model.clone();
        let handle = tokio::spawn(async move {
            let _permit = sem.acquire_owned().await;
            let mut agent = Agent::new(provider, worker_executor);
            if let Some(p) = worker_pipeline {
                agent = agent.with_pipeline(p);
            }
            agent.mode = mode;
            agent.max_steps = max_steps;
            agent.max_context_tokens = max_context_tokens;
            let msgs = vec![
                Message::system(format!(
                    "You are a focused Forge worker handling one sub-task cleanly.{}",
                    mode.system_hint()
                )),
                Message::user(task.prompt),
            ];
            let res = match agent.run(&model, &msgs).await {
                Ok(outcome) => ForgeWorkerResult {
                    title: task.title,
                    ok: true,
                    output: outcome.final_text,
                },
                Err(e) => ForgeWorkerResult {
                    title: task.title,
                    ok: false,
                    output: e.to_string(),
                },
            };
            (idx, res)
        });
        handles.push(handle);
    }

    let mut ordered: Vec<(usize, ForgeWorkerResult)> = Vec::with_capacity(handles.len());
    for (idx, h) in handles.into_iter().enumerate() {
        match h.await {
            Ok(pair) => ordered.push(pair),
            Err(e) => ordered.push((
                idx,
                ForgeWorkerResult {
                    title: format!("worker-{idx}"),
                    ok: false,
                    output: format!("worker panicked: {e}"),
                },
            )),
        }
    }
    ordered.sort_by_key(|(idx, _)| *idx);
    ordered.into_iter().map(|(_, r)| r).collect()
}
