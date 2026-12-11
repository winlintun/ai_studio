use crate::protocol::{CoreError, CoreResult, Message};
use crate::security::redact_secrets;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub message_count: usize,
    pub updated_at_ms: u64,
}

/// Append-only JSONL session store (zero-overwrite by design).
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    pub fn new(root: impl Into<PathBuf>) -> CoreResult<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn validate_session_id(id: &str) -> CoreResult<()> {
        if id.is_empty()
            || id.len() > 80
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(CoreError::Security(format!("Invalid session_id: '{id}'")));
        }
        Ok(())
    }

    pub fn session_path(&self, session_id: &str) -> CoreResult<PathBuf> {
        Self::validate_session_id(session_id)?;
        Ok(self.root.join(format!("{session_id}.jsonl")))
    }

    pub fn new_session_id() -> String {
        let ts = Message::now_ms();
        let pid = std::process::id();
        format!("sess-{ts}-{pid}")
    }

    /// Append a message with secret redaction and 0600 file permissions.
    pub fn append(&self, session_id: &str, msg: &Message) -> CoreResult<()> {
        let path = self.session_path(session_id)?;
        let mut sanitized = msg.clone();
        sanitized.content = redact_secrets(&sanitized.content);
        if let Some(ref t) = sanitized.thought {
            sanitized.thought = Some(redact_secrets(t));
        }

        let line = serde_json::to_string(&sanitized)?;
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        writeln!(file, "{line}")?;
        file.flush()?;
        Ok(())
    }

    /// Lenient JSONL load: skips corrupted trailing lines without losing prior history.
    pub fn load(&self, session_id: &str) -> CoreResult<Vec<Message>> {
        let path = self.session_path(session_id)?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(path)?;
        let reader = BufReader::new(file);
        let mut messages = Vec::new();
        for line in reader.lines() {
            let Ok(text) = line else { continue };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<Message>(trimmed) {
                messages.push(msg);
            }
        }
        Ok(messages)
    }

    /// Branch an existing session into a new session file (never modifies the original).
    pub fn branch(&self, source_id: &str, new_id: &str) -> CoreResult<usize> {
        let msgs = self.load(source_id)?;
        let target_path = self.session_path(new_id)?;
        if target_path.exists() {
            return Err(CoreError::Config(format!(
                "Target branch session '{new_id}' already exists"
            )));
        }
        for m in &msgs {
            self.append(new_id, m)?;
        }
        Ok(msgs.len())
    }

    pub fn list(&self) -> CoreResult<Vec<SessionSummary>> {
        let mut summaries = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(msgs) = self.load(stem) else { continue };
            let title = msgs
                .iter()
                .find(|m| m.role == crate::protocol::Role::User)
                .map(|m| {
                    let first = m.content.lines().next().unwrap_or("New Session").trim();
                    first.chars().take(60).collect::<String>()
                })
                .unwrap_or_else(|| "Empty Session".to_string());
            let updated_at_ms = msgs.last().map(|m| m.timestamp_ms).unwrap_or(0);
            summaries.push(SessionSummary {
                session_id: stem.to_string(),
                title,
                message_count: msgs.len(),
                updated_at_ms,
            });
        }
        summaries.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));
        Ok(summaries)
    }

    /// Full-text case-insensitive search across all sessions.
    pub fn search(&self, query: &str) -> CoreResult<Vec<SessionSummary>> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.list();
        }
        let all = self.list()?;
        let mut matched = Vec::new();
        for summary in all {
            if summary.title.to_ascii_lowercase().contains(&q) {
                matched.push(summary);
                continue;
            }
            if let Ok(msgs) = self.load(&summary.session_id) {
                if msgs
                    .iter()
                    .any(|m| m.content.to_ascii_lowercase().contains(&q))
                {
                    matched.push(summary);
                }
            }
        }
        Ok(matched)
    }

    /// Delete a session JSONL file when explicitly requested by the user.
    pub fn delete(&self, session_id: &str) -> CoreResult<bool> {
        let path = self.session_path(session_id)?;
        if path.exists() {
            fs::remove_file(path)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn append_load_redact_branch_and_search() {
        let dir = tempdir().unwrap();
        let store = SessionStore::new(dir.path()).unwrap();
        store
            .append("s1", &Message::user("Fix auth with sk-1234567890abcdef"))
            .unwrap();
        store
            .append("s1", &Message::assistant("Done! Refactored login handler."))
            .unwrap();

        let loaded = store.load("s1").unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(!loaded[0].content.contains("sk-1234567890abcdef"));
        assert!(loaded[0].content.contains("[REDACTED]"));

        // Branching preserves s1 and writes s2.
        let count = store.branch("s1", "s2").unwrap();
        assert_eq!(count, 2);
        assert_eq!(store.load("s1").unwrap().len(), 2);
        assert_eq!(store.load("s2").unwrap().len(), 2);

        // Full-text search finds sessions.
        let hits = store.search("login handler").unwrap();
        assert_eq!(hits.len(), 2);

        // Explicit delete removes only the targeted session.
        assert!(store.delete("s2").unwrap());
        assert!(!store.delete("s2").unwrap());
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn rejects_invalid_session_ids() {
        assert!(SessionStore::validate_session_id("../escape").is_err());
        assert!(SessionStore::validate_session_id("").is_err());
        assert!(SessionStore::validate_session_id("valid_id-01").is_ok());
    }
}
