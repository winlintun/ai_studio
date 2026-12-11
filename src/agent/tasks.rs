//! Multi-task workspace session store (v0.5 — new-task / task-management).
//!
//! Persists task metadata atomically with owner-only (`0600`) permissions in
//! `<data_dir>/ai-studio-agent/tasks.json`. Each task gets its own append-only
//! JSONL history file (`task-<id>.jsonl`), never touching existing history.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::runner::AgentMode;

/// One task entry shown in the left task sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub mode: AgentMode,
    pub created_unix: u64,
}

/// Collection of workspace tasks persisted as JSON.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskStore {
    #[serde(default)]
    pub tasks: Vec<TaskEntry>,
}

impl TaskStore {
    /// Load from `path`; missing file returns an empty store.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, TaskStoreError> {
        match std::fs::read_to_string(path.as_ref()) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Atomic + `0600` save.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), TaskStoreError> {
        use std::io::Write;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        {
            #[cfg(unix)]
            use std::os::unix::fs::OpenOptionsExt;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Create and append a new task with a unique id.
    pub fn create_task(&mut self, title: impl Into<String>, mode: AgentMode) -> TaskEntry {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{seq}", now.as_millis());
        let title_s = title.into();
        let clean_title = if title_s.trim().is_empty() {
            "Untitled task".to_string()
        } else {
            title_s.trim().to_string()
        };
        let entry = TaskEntry {
            id,
            title: clean_title,
            mode,
            created_unix: now.as_secs(),
        };
        self.tasks.push(entry.clone());
        entry
    }

    /// Rename an existing task by id; returns `true` if found.
    pub fn rename_task(&mut self, id: &str, new_title: impl Into<String>) -> bool {
        let trimmed = new_title.into().trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.title = trimmed;
            return true;
        }
        false
    }

    /// Isolated append-only history path for a given task id.
    pub fn history_path_for(&self, data_dir: impl AsRef<Path>, task_id: &str) -> PathBuf {
        let safe_id: String = task_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        data_dir.as_ref().join(format!("task-{safe_id}.jsonl"))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TaskStoreError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}
