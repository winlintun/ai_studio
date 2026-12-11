//! Chat history persistence (對話歷史) — JSONL files, one message per line.
//!
//! Follows the zero-overwrite rule: only appends to history files.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::provider::Message;

/// One stored line.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredMessage {
    pub run_id: u64,
    pub role: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub tool_call_id: Option<String>,
    /// Original agent step number for tool calls/results (Round 3 B-10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
}

/// Append one message to the JSONL history file (create if missing).
/// Secrets are redacted before anything reaches disk (Round 3 audit S-5),
/// and the file is created owner-only (S-4).
pub fn append(path: impl AsRef<Path>, msg: &StoredMessage) -> Result<(), HistoryError> {
    use std::io::Write;
    let line = serde_json::to_string(&redact_message(msg))?;
    let mut file = open_history_append(path)?;
    writeln!(file, "{line}")?;
    file.sync_all()?;
    Ok(())
}

/// Open (or create) the history file for appending with 0600 perms (S-4).
fn open_history_append(path: impl AsRef<Path>) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Redact common secret patterns in a message before persistence (S-5).
fn redact_message(msg: &StoredMessage) -> StoredMessage {
    let mut m = msg.clone();
    m.content = redact_secrets(&m.content);
    m
}

/// Load all messages from a JSONL history file (missing file → empty).
/// Malformed lines are skipped, never fatal (Round 3 audit B-2) — one torn
/// line must not wipe the whole conversation.
pub fn load_all(path: impl AsRef<Path>) -> Result<Vec<StoredMessage>, HistoryError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(parse_lines_lenient(&text, usize::MAX))
}

/// Load only the last `max_lines` messages without parsing the whole file
/// (Round 3 audit P-4). Malformed lines are skipped.
pub fn load_tail(
    path: impl AsRef<Path>,
    max_lines: usize,
) -> Result<Vec<StoredMessage>, HistoryError> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let size = file.metadata()?.len();
    // Read at most the last 256 KiB — enough for well over 200 lines.
    let cap = 256 * 1024u64;
    let start = size.saturating_sub(cap);
    file.seek(SeekFrom::Start(start))?;
    // N-2 (Round 4): read RAW BYTES — the seek offset can land inside a
    // multi-byte UTF-8 char (likely with Burmese/Chinese content), and
    // `read_to_string` would fail on it. Skip to the first newline and
    // decode lossily instead.
    let mut raw: Vec<u8> = Vec::new();
    file.take(cap).read_to_end(&mut raw)?;
    let text = if start > 0 {
        match raw.iter().position(|&b| b == b'\n') {
            Some(nl) => String::from_utf8_lossy(&raw[nl + 1..]).into_owned(),
            None => String::new(),
        }
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    Ok(parse_lines_lenient(&text, max_lines))
}

/// Parse JSONL lines leniently: skip blanks and malformed lines (B-2).
fn parse_lines_lenient(text: &str, max_lines: usize) -> Vec<StoredMessage> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(line) {
            Ok(m) => out.push(m),
            Err(_) => continue, // torn/corrupt line — skip, keep the rest
        }
        if max_lines != usize::MAX && out.len() > max_lines {
            out.remove(0);
        }
    }
    out
}

/// Persist helper for one agent run (error.md 2.2).
///
/// `messages` is the full expanded transcript returned by the agent loop;
/// `input_len` is how many messages were sent *into* the run (system prompt +
/// prior transcript). Only the NEW messages after `input_len` become history
/// lines — this keeps each turn O(new) instead of re-writing the whole
/// conversation every turn.
pub fn from_outcome_tail(
    run_id: u64,
    input_len: usize,
    messages: &[Message],
) -> Vec<StoredMessage> {
    use crate::provider::Role;
    if input_len >= messages.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // B-4 + B-10: map tool-call id → (name, step) from assistant messages so
    // tool result lines keep both linkage and step index after a restart.
    let mut tool_meta: std::collections::HashMap<String, (String, usize)> =
        std::collections::HashMap::new();
    let mut step_counter = 0usize;
    for msg in &messages[input_len..] {
        if !msg.tool_calls.is_empty() {
            step_counter += 1;
            for tc in &msg.tool_calls {
                tool_meta.insert(tc.id.clone(), (tc.name.clone(), step_counter));
            }
        }
    }
    let mut current_step = 0usize;
    for msg in &messages[input_len..] {
        // The system prompt is conversation plumbing, not history.
        if msg.role == Role::System {
            continue;
        }
        if msg.role == Role::Tool {
            let meta = msg
                .tool_call_id
                .as_ref()
                .and_then(|id| tool_meta.get(id).cloned());
            // B-4 + B-10: persist tool_call_id, tool_name, and original step.
            out.push(StoredMessage {
                run_id,
                role: "tool".into(),
                content: msg.content.clone(),
                tool_name: meta.as_ref().map(|(n, _)| n.clone()),
                tool_call_id: msg.tool_call_id.clone(),
                step: meta.map(|(_, s)| s),
            });
            continue;
        }
        let step_for_msg = if !msg.tool_calls.is_empty() {
            current_step += 1;
            Some(current_step)
        } else {
            None
        };
        for mut line in from_message(run_id, msg) {
            if line.role == "assistant-tool-call" {
                line.step = step_for_msg;
            }
            out.push(line);
        }
    }
    out
}

/// Rebuild a conversation `transcript` from stored lines (Round 2 audit 2.4):
/// user and assistant text turns come back as context for the LLM; tool /
/// system plumbing lines are skipped.
pub fn transcript_from_stored(stored: &[StoredMessage]) -> Vec<Message> {
    stored
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .map(|m| {
            if m.role == "user" {
                Message::user(&m.content)
            } else {
                Message::assistant(&m.content)
            }
        })
        .collect()
}

/// Highest run id in the stored history (0 when empty) — used to keep
/// `run_id`s collision-free across restarts (Round 2 audit 2.4).
pub fn max_run_id(stored: &[StoredMessage]) -> u64 {
    stored.iter().map(|m| m.run_id).max().unwrap_or(0)
}

/// Daily rotated history path: `<dir>/history-<YYYYMMDD>.jsonl` (v0.4 item 7).
pub fn rotated_path(dir: impl AsRef<Path>, date_yyyymmdd: &str) -> std::path::PathBuf {
    dir.as_ref().join(format!("history-{date_yyyymmdd}.jsonl"))
}

/// Zero-overwrite compaction (v0.4 item 7): reads `src`, keeps only lines from
/// the last `keep_last_runs` distinct `run_id`s, and writes them to a NEW file
/// `dst` (0600 perms, secret-redacted). `src` is never modified or truncated.
pub fn compact_to_new_file(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    keep_last_runs: usize,
) -> Result<usize, HistoryError> {
    let all = load_all(src)?;
    if all.is_empty() || keep_last_runs == 0 {
        return Ok(0);
    }
    let mut run_ids: Vec<u64> = all.iter().map(|m| m.run_id).collect();
    run_ids.sort_unstable();
    run_ids.dedup();
    let keep_from = run_ids.len().saturating_sub(keep_last_runs);
    let min_keep = run_ids[keep_from];
    let kept: Vec<StoredMessage> = all.into_iter().filter(|m| m.run_id >= min_keep).collect();
    let count = kept.len();
    write_batch_new_file(dst, &kept)?;
    Ok(count)
}

/// Write a batch into a strictly NEW file (`create_new(true)`, 0600 perms, fsync)
/// so compaction/branching never duplicates lines into an existing destination (R5-B5).
fn write_batch_new_file(
    path: impl AsRef<Path>,
    msgs: &[StoredMessage],
) -> Result<(), HistoryError> {
    use std::io::Write;
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    for m in msgs {
        writeln!(file, "{}", serde_json::to_string(&redact_message(m))?)?;
    }
    file.sync_all()?;
    Ok(())
}

/// Append many lines with ONE file open (Round 2 audit 3.4), redacting
/// secrets (Round 3 S-5), owner-only perms (S-4) and one final fsync (B-5).
pub fn append_batch(path: impl AsRef<Path>, msgs: &[StoredMessage]) -> Result<(), HistoryError> {
    use std::io::Write;
    if msgs.is_empty() {
        return Ok(());
    }
    let mut file = open_history_append(path)?;
    for m in msgs {
        writeln!(file, "{}", serde_json::to_string(&redact_message(m))?)?;
    }
    file.sync_all()?;
    Ok(())
}

/// List `(run_id, user_prompt_preview)` checkpoints from an event-sourced JSONL
/// history file so the user can branch/replay from any earlier turn (v1.0).
pub fn list_checkpoints(path: &Path) -> Result<Vec<(u64, String)>, HistoryError> {
    let all = load_all(path)?;
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for msg in all {
        if msg.role == "user" && seen.insert(msg.run_id) {
            let preview: String = msg.content.chars().take(80).collect();
            out.push((msg.run_id, preview));
        }
    }
    Ok(out)
}

/// Zero-overwrite session branching: copy all history records with
/// `run_id <= up_to_run_id` into a new JSONL file `dst_path`, leaving `src_path`
/// completely untouched (v1.0 Event-Sourced Replay/Branch).
pub fn branch_history_until(
    src_path: &Path,
    dst_path: &Path,
    up_to_run_id: u64,
) -> Result<usize, HistoryError> {
    let filtered: Vec<StoredMessage> = load_all(src_path)?
        .into_iter()
        .filter(|m| m.run_id <= up_to_run_id)
        .collect();
    let count = filtered.len();
    write_batch_new_file(dst_path, &filtered)?;
    Ok(count)
}

/// Convert an agent transcript message into storable line(s).
/// An assistant message with tool calls expands to one line per tool call
/// (role `assistant-tool-call`) so tools remain visible in history.
pub fn from_message(run_id: u64, msg: &Message) -> Vec<StoredMessage> {
    use crate::provider::Role;
    let role = match msg.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };
    let mut out = Vec::new();
    if !msg.content.is_empty() {
        out.push(StoredMessage {
            run_id,
            role: role.into(),
            content: msg.content.clone(),
            tool_name: None,
            tool_call_id: None,
            step: None,
        });
    }
    for tc in &msg.tool_calls {
        out.push(StoredMessage {
            run_id,
            role: "assistant-tool-call".into(),
            content: tc.arguments.to_string(),
            tool_name: Some(tc.name.clone()),
            tool_call_id: Some(tc.id.clone()),
            step: None,
        });
    }
    out
}

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Redact common secret patterns before anything is persisted (Round 3 S-5).
/// Line-based, dependency-free scanner:
/// * `NAME=VALUE` / `NAME: VALUE` where NAME hints at a secret
/// * `Bearer <token>`
/// * `sk-…` API keys
/// * PEM `PRIVATE KEY` blocks (whole block replaced)
pub fn redact_secrets(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut in_pem = false;
    for line in content.lines() {
        // PEM private key blocks.
        if in_pem {
            if line.contains("-----END") {
                in_pem = false;
                out.push_str("[REDACTED PRIVATE KEY]\n");
            }
            continue;
        }
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
            in_pem = true;
            continue;
        }
        out.push_str(&redact_line(line));
        out.push('\n');
    }
    out.trim_end_matches('\n').to_string()
}

fn redact_line(line: &str) -> String {
    let mut result = line.to_string();
    // 1) env-style secret assignments: NAME=VALUE or NAME: VALUE
    let sep = if let Some(p) = line.find('=') {
        Some((p, '='))
    } else {
        line.find(':').map(|p| (p, ':'))
    };
    if let Some((pos, _sep_char)) = sep {
        let name = line[..pos].trim();
        let upper = name.to_uppercase();
        if upper.contains("TOKEN")
            || upper.contains("SECRET")
            || upper.contains("PASSWORD")
            || upper.contains("PASSWD")
            || (upper.contains("KEY") && !upper.contains("KEYBOARD"))
        {
            let value = line[pos + 1..].trim();
            if !value.is_empty() {
                // Preserve the original `NAME=` prefix exactly; drop the value.
                result = format!("{}[REDACTED]", &line[..pos + 1]);
            }
        }
    }
    // 2) Bearer / Basic tokens (S-10 adds Basic).
    for scheme in ["Bearer ", "Basic "] {
        if let Some(b) = result.find(scheme) {
            let rest = &result[b + scheme.len()..];
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            if end >= 6 {
                result = format!("{}{}[REDACTED]", &result[..b], scheme);
            }
        }
    }
    // 3) OpenAI-style sk- keys.
    if let Some(s) = result.find("sk-") {
        let rest = &result[s + 3..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .unwrap_or(rest.len());
        if end >= 20 {
            result = format!("{}[REDACTED API KEY]", &result[..s]);
        }
    }
    // 4) well-known token families (S-10): HuggingFace, GitHub, Slack, AWS.
    result = redact_token_families(result);
    result
}

/// Redact well-known token prefixes anywhere in a line (S-10).
fn redact_token_families(line: String) -> String {
    // (prefix, minimum body length, redaction label)
    const FAMILY: &[(&str, usize, &str)] = &[
        ("hf_", 8, "[REDACTED HF TOKEN]"),
        ("ghp_", 10, "[REDACTED GITHUB TOKEN]"),
        ("gho_", 10, "[REDACTED GITHUB TOKEN]"),
        ("ghs_", 10, "[REDACTED GITHUB TOKEN]"),
        ("github_pat_", 20, "[REDACTED GITHUB TOKEN]"),
        ("xoxb-", 6, "[REDACTED SLACK TOKEN]"),
        ("xoxp-", 6, "[REDACTED SLACK TOKEN]"),
        ("xoxa-", 6, "[REDACTED SLACK TOKEN]"),
        ("AKIA", 16, "[REDACTED AWS KEY]"),
    ];
    let mut best: Option<(usize, usize, &'static str)> = None;
    for (prefix, min_len, label) in FAMILY {
        if let Some(pos) = line.find(prefix) {
            let body = &line[pos + prefix.len()..];
            let end = body
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_' && c != '.')
                .unwrap_or(body.len());
            if end >= *min_len {
                // earliest match wins; keep scanning for a smaller pos otherwise
                if best.map(|(p, _, _)| pos < p).unwrap_or(true) {
                    let label: &'static str = label;
                    best = Some((pos, prefix.len() + end, label));
                }
            }
        }
    }
    match best {
        Some((pos, len, label)) => format!("{}{}{}", &line[..pos], label, &line[pos + len..]),
        None => line,
    }
}
