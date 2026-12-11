use crate::protocol::{CoreError, CoreResult, Message};
use crate::security::resolve_workspace_path;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Snapshot of a workspace file captured immediately before a tool mutation,
/// enabling safe one-click undo/recovery from the Workbench UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSnapshot {
    pub id: String,
    pub path: String,
    pub existed: bool,
    #[serde(skip_serializing)]
    pub previous_content: Option<String>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Default, Clone)]
pub struct RecoveryStore {
    snapshots: Arc<Mutex<Vec<FileSnapshot>>>,
}

impl RecoveryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn capture(&self, workspace: &Path, rel_path: &str) -> CoreResult<FileSnapshot> {
        let resolved = resolve_workspace_path(workspace, rel_path)?;
        let existed = resolved.exists();
        let previous_content = if existed {
            Some(fs::read_to_string(&resolved)?)
        } else {
            None
        };
        let now = Message::now_ms();
        let mut guard = self
            .snapshots
            .lock()
            .map_err(|_| CoreError::Tool("RecoveryStore lock poisoned".into()))?;
        let snap = FileSnapshot {
            id: format!("snap-{now}-{}", guard.len() + 1),
            path: rel_path.to_string(),
            existed,
            previous_content,
            timestamp_ms: now,
        };
        guard.push(snap.clone());
        // Keep last 50 snapshots in memory.
        if guard.len() > 50 {
            let excess = guard.len() - 50;
            guard.drain(0..excess);
        }
        Ok(snap)
    }

    pub fn list(&self) -> Vec<FileSnapshot> {
        self.snapshots
            .lock()
            .map(|g| g.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    /// Restore a previously captured snapshot (either restoring prior file contents
    /// or deleting a newly created file) strictly inside `workspace`.
    pub fn restore(&self, workspace: &Path, snapshot_id: &str) -> CoreResult<String> {
        let snap = {
            let mut guard = self
                .snapshots
                .lock()
                .map_err(|_| CoreError::Tool("RecoveryStore lock poisoned".into()))?;
            let pos = guard
                .iter()
                .position(|s| s.id == snapshot_id)
                .ok_or_else(|| CoreError::Tool(format!("Snapshot '{snapshot_id}' not found")))?;
            guard.remove(pos)
        };

        let resolved: PathBuf = resolve_workspace_path(workspace, &snap.path)?;
        if snap.existed {
            let content = snap.previous_content.unwrap_or_default();
            if let Some(parent) = resolved.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&resolved, content)?;
            Ok(format!("Restored '{}' to prior content.", snap.path))
        } else {
            if resolved.exists() {
                fs::remove_file(&resolved)?;
            }
            Ok(format!("Removed newly created file '{}'.", snap.path))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn recovery_store_restores_modified_and_deletes_created_files() {
        let dir = tempdir().unwrap();
        let store = RecoveryStore::new();

        // 1. Existing file modified -> restored to original.
        let file_path = dir.path().join("lib.rs");
        fs::write(&file_path, "fn old() {}\n").unwrap();
        let snap1 = store.capture(dir.path(), "lib.rs").unwrap();
        fs::write(&file_path, "fn broken() {}\n").unwrap();

        let msg1 = store.restore(dir.path(), &snap1.id).unwrap();
        assert!(msg1.contains("Restored"));
        assert_eq!(fs::read_to_string(&file_path).unwrap(), "fn old() {}\n");

        // 2. Newly created file -> removed on undo.
        let snap2 = store.capture(dir.path(), "new_file.txt").unwrap();
        fs::write(dir.path().join("new_file.txt"), "hello").unwrap();
        let msg2 = store.restore(dir.path(), &snap2.id).unwrap();
        assert!(msg2.contains("Removed"));
        assert!(!dir.path().join("new_file.txt").exists());
    }
}
