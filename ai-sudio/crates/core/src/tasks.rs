use crate::protocol::{CoreResult, Message};
use crate::security::write_atomic_0600;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Backlog,
    InProgress,
    Review,
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub session_id: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Atomic 0600 JSON task board (Quest Kanban).
#[derive(Debug, Clone)]
pub struct TaskStore {
    path: PathBuf,
}

impl TaskStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_all(&self) -> CoreResult<Vec<TaskItem>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        let tasks: Vec<TaskItem> = serde_json::from_str(&raw)?;
        Ok(tasks)
    }

    fn save_all(&self, tasks: &[TaskItem]) -> CoreResult<()> {
        let encoded = serde_json::to_string_pretty(tasks)?;
        write_atomic_0600(&self.path, encoded.as_bytes())
    }

    pub fn create(
        &self,
        title: impl Into<String>,
        description: impl Into<String>,
    ) -> CoreResult<TaskItem> {
        let mut tasks = self.load_all()?;
        let now = Message::now_ms();
        let item = TaskItem {
            id: format!("task-{now}-{}", tasks.len() + 1),
            title: title.into(),
            description: description.into(),
            status: TaskStatus::Backlog,
            session_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        tasks.push(item.clone());
        self.save_all(&tasks)?;
        Ok(item)
    }

    pub fn update_status(&self, id: &str, status: TaskStatus) -> CoreResult<Option<TaskItem>> {
        let mut tasks = self.load_all()?;
        let mut updated = None;
        for t in &mut tasks {
            if t.id == id {
                t.status = status;
                t.updated_at_ms = Message::now_ms();
                updated = Some(t.clone());
                break;
            }
        }
        if updated.is_some() {
            self.save_all(&tasks)?;
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn task_store_creates_and_transitions_kanban_status() {
        let dir = tempdir().unwrap();
        let store = TaskStore::new(dir.path().join("tasks.json"));
        let created = store
            .create("Add Tauri installer", "Ship Linux .desktop launcher")
            .unwrap();
        assert_eq!(created.status, TaskStatus::Backlog);

        let moved = store
            .update_status(&created.id, TaskStatus::InProgress)
            .unwrap()
            .unwrap();
        assert_eq!(moved.status, TaskStatus::InProgress);
        assert_eq!(store.load_all().unwrap().len(), 1);
    }
}
