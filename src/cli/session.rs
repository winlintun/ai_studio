//! CLI session storage — append-only JSONL under the user data directory.
//!
//! Sessions reuse [`crate::agent::history`] so secret redaction, 0600 perms,
//! and lenient parsing stay identical to the GUI. Nothing is ever truncated.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agent::history::{self, StoredMessage};
use crate::provider::{Message, Role};

/// One saved session on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub path: PathBuf,
    pub modified: SystemTime,
}

/// An open (possibly still empty) session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub path: PathBuf,
}

/// Directory-backed session store.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Create a new session id; the file is written lazily on the first turn.
    pub fn create(&self) -> Session {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut id = format!("session-{secs}-{}", std::process::id());
        let mut n = 1usize;
        while self.path_for(&id).is_some_and(|p| p.exists()) {
            id = format!("session-{secs}-{}-{n}", std::process::id());
            n += 1;
        }
        let path = self
            .path_for(&id)
            .unwrap_or_else(|| self.dir.join(format!("{id}.jsonl")));
        Session { id, path }
    }

    /// Reopen an existing session by id.
    pub fn open(&self, id: &str) -> Result<Session, String> {
        let path = self
            .path_for(id)
            .ok_or_else(|| format!("invalid session id `{id}`"))?;
        if !path.exists() {
            return Err(format!(
                "session `{id}` not found in {}",
                self.dir.display()
            ));
        }
        Ok(Session {
            id: id.to_string(),
            path,
        })
    }

    fn path_for(&self, id: &str) -> Option<PathBuf> {
        let clean = id.trim();
        if clean.is_empty() || clean == "." || clean == ".." {
            return None;
        }
        if !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return None;
        }
        Some(self.dir.join(format!("{clean}.jsonl")))
    }

    /// Append the new messages of one turn. Returns how many lines were written.
    pub fn append_turn(
        &self,
        session: &Session,
        run_id: u64,
        input_len: usize,
        messages: &[Message],
    ) -> Result<usize, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("create sessions dir: {e}"))?;
        let lines = history::from_outcome_tail(run_id, input_len, messages);
        if lines.is_empty() {
            return Ok(0);
        }
        history::append_batch(&session.path, &lines).map_err(|e| format!("save session: {e}"))?;
        Ok(lines.len())
    }

    /// Highest run id already stored (0 when the file is missing/empty).
    pub fn run_counter(&self, session: &Session) -> u64 {
        history::load_all(&session.path)
            .map(|stored| history::max_run_id(&stored))
            .unwrap_or(0)
    }

    /// Rebuild the conversation context for a session.
    pub fn load_messages(&self, session: &Session) -> Result<Vec<Message>, String> {
        let stored = history::load_all(&session.path).map_err(|e| format!("load session: {e}"))?;
        Ok(history::transcript_from_stored(&stored))
    }

    /// Last `n` stored lines (for `/history` rendering).
    pub fn tail(&self, session: &Session, n: usize) -> Vec<StoredMessage> {
        history::load_tail(&session.path, n).unwrap_or_default()
    }

    /// All sessions, newest first.
    pub fn list(&self) -> Vec<SessionInfo> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            out.push(SessionInfo {
                id: id.to_string(),
                path,
                modified,
            });
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.modified));
        out
    }

    /// Newest session, if any.
    pub fn latest(&self) -> Option<SessionInfo> {
        self.list().into_iter().next()
    }

    /// Open the newest session (used by `--resume` / `/resume`).
    pub fn open_latest(&self) -> Result<Session, String> {
        let info = self
            .latest()
            .ok_or_else(|| format!("no sessions in {}", self.dir.display()))?;
        self.open(&info.id)
    }

    /// Export a session as Markdown. Refuses to overwrite an existing file.
    pub fn export_markdown(&self, session: &Session, dst: &Path) -> Result<PathBuf, String> {
        if dst.exists() {
            return Err(format!(
                "refusing to overwrite {} — choose another path",
                dst.display()
            ));
        }
        let stored = history::load_all(&session.path).map_err(|e| format!("load session: {e}"))?;
        let mut out = format!("# ai-studio-agent session {}\n\n", session.id);
        for line in &stored {
            match line.role.as_str() {
                "user" => out.push_str(&format!("## User\n\n{}\n\n", line.content)),
                "assistant" => out.push_str(&format!("## Assistant\n\n{}\n\n", line.content)),
                "tool" => out.push_str(&format!(
                    "### Tool {}\n\n```\n{}\n```\n\n",
                    line.tool_name.as_deref().unwrap_or("tool"),
                    line.content
                )),
                other => out.push_str(&format!("### {other}\n\n{}\n\n", line.content)),
            }
        }
        if let Some(parent) = dst.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| format!("create export dir: {e}"))?;
            }
        }
        write_private(dst, out.as_bytes()).map_err(|e| format!("write export: {e}"))?;
        Ok(dst.to_path_buf())
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Render one stored message for `/history` (role + first line, capped).
pub fn preview(stored: &StoredMessage, max_chars: usize) -> String {
    let first = stored.content.lines().next().unwrap_or("").trim();
    let mut text: String = first.chars().take(max_chars).collect();
    if first.chars().count() > max_chars {
        text.push('…');
    }
    format!("{}: {text}", stored.role)
}

/// Message role name for stored previews.
pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}
