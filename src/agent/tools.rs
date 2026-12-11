//! Tool definitions and sandboxed executor (沙盒工具執行器).
//!
//! All file operations are contained to the configured workspace `root`
//! (path containment — 路徑包含檢查), matching the workforce safety rules.

use std::path::PathBuf;

use crate::provider::ToolSpec;
use serde_json::{json, Value};

/// Errors produced by tool execution.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("path escapes workspace root (路徑越界): {0}")]
    PathOutsideRoot(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    #[error("bad arguments: {0}")]
    BadArgs(String),
    #[error("command timed out after {0:?}")]
    Timeout(std::time::Duration),
    #[error("command denied by safety policy: {0}")]
    CommandDenied(String),
}

/// Heuristic detector for destructive shell commands (v0.4 item 6).
pub fn is_command_destructive(command: &str) -> bool {
    let lower = command.to_lowercase();
    let patterns = [
        "rm -rf",
        "rm -fr",
        "rm -r ",
        "mkfs",
        "dd if=",
        "chmod -r",
        "chown -r",
        "shutdown",
        "reboot",
        "kill -9",
        "> /dev/",
        "git reset --hard",
        "git push --force",
        "git push -f",
        "sudo ",
    ];
    patterns.iter().any(|p| lower.contains(p))
}

/// Executes agent tools inside a sandboxed workspace root.
pub struct ToolExecutor {
    /// Workspace root — every path is resolved and contained here.
    pub root: PathBuf,
    /// Max runtime for `execute` commands.
    pub command_timeout: std::time::Duration,
    /// Cap for `read_file` / `execute` outputs (Round 2 audit 3.3).
    pub max_output_bytes: usize,
    /// Optional command allow-list (empty = allow any non-blocked command).
    pub command_allowlist: Vec<String>,
    /// When true, destructive commands are denied unless explicitly approved.
    pub block_destructive: bool,
}

impl ToolExecutor {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            command_timeout: std::time::Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
            command_allowlist: Vec::new(),
            block_destructive: false,
        }
    }

    /// Enforce optional command allow-list and destructive-command gate (v0.4).
    pub fn check_command_policy(&self, command: &str) -> Result<(), ToolError> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err(ToolError::BadArgs("empty command".into()));
        }
        if !self.command_allowlist.is_empty() {
            // Reject shell chaining/subshells that could smuggle a disallowed binary.
            for meta in [";", "&&", "||", "|", "`", "$(", "\n"] {
                if trimmed.contains(meta) {
                    return Err(ToolError::CommandDenied(format!(
                        "shell operator `{meta}` is not allowed when command_allowlist is active"
                    )));
                }
            }
            let first = trimmed.split_whitespace().next().unwrap_or_default();
            let bin = std::path::Path::new(first)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(first);
            if !self
                .command_allowlist
                .iter()
                .any(|a| a == bin || a == first)
            {
                return Err(ToolError::CommandDenied(format!(
                    "`{bin}` is not in command_allowlist"
                )));
            }
        }
        if self.block_destructive && is_command_destructive(trimmed) {
            return Err(ToolError::CommandDenied(format!(
                "destructive command blocked: `{trimmed}`"
            )));
        }
        Ok(())
    }

    /// Tool specifications advertised to the model.
    pub fn specs() -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "read_file".into(),
                description: "Read a UTF-8 text file from the workspace.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {"path": {"type": "string", "description": "Relative path"}},
                    "required": ["path"]
                }),
            },
            ToolSpec {
                name: "write_file".into(),
                description: "Create or overwrite a text file in the workspace.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"},
                    },
                    "required": ["path", "content"]
                }),
            },
            ToolSpec {
                name: "edit_file".into(),
                description: "Replace an exact unique text snippet in a file.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "old_text": {"type": "string"},
                        "new_text": {"type": "string"},
                    },
                    "required": ["path", "old_text", "new_text"]
                }),
            },
            ToolSpec {
                name: "list_dir".into(),
                description: "List entries of a directory in the workspace.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {"path": {"type": "string", "description": "Relative path, defaults to workspace root"}},
                }),
            },
            ToolSpec {
                name: "execute".into(),
                description: "Run a shell command in the workspace root and return its output."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": {"command": {"type": "string"}},
                    "required": ["command"]
                }),
            },
        ]
    }

    /// Resolve a workspace-relative path, enforcing containment.
    ///
    /// Lexically normalizes the path against the canonical workspace root and
    /// rejects any `..` that would escape it (路徑包含檢查). Existing targets are
    /// also canonicalized so symlinks cannot escape the sandbox.
    fn resolve(&self, rel: &str) -> Result<PathBuf, ToolError> {
        use std::path::Component;
        let canonical_root = self.root.canonicalize()?;
        let rel_path = std::path::Path::new(rel);

        // Accept relative paths, or absolute paths that already live inside the root.
        let rel_components: Vec<Component<'_>> = if rel_path.is_absolute() {
            rel_path
                .strip_prefix(&self.root)
                .or_else(|_| rel_path.strip_prefix(&canonical_root))
                .map_err(|_| ToolError::PathOutsideRoot(rel.into()))?
                .components()
                .collect()
        } else {
            rel_path.components().collect()
        };

        let mut normalized = canonical_root.clone();
        for comp in rel_components {
            match comp {
                Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    if normalized == canonical_root {
                        return Err(ToolError::PathOutsideRoot(rel.into()));
                    }
                    normalized.pop();
                }
                Component::Normal(c) => normalized.push(c),
            }
        }

        // Symlink-aware resolution (Round 2 audit 2.2): walk the path one
        // component at a time from the canonical root. Each time a component
        // is a symlink — including a DANGLING one — resolve its target
        // through `canon_ancestor_checked`, which canonicalizes the deepest
        // existing ancestor and verifies containment. A link target outside
        // the root is rejected; plain non-existent components just append.
        let mut resolved = canonical_root.clone();
        for comp in normalized
            .strip_prefix(&canonical_root)
            .into_iter()
            .flat_map(|p| p.components())
        {
            resolved.push(comp);
            if let Ok(md) = std::fs::symlink_metadata(&resolved) {
                if md.file_type().is_symlink() {
                    let link = resolved.read_link()?;
                    let link_abs = if link.is_absolute() {
                        link
                    } else {
                        resolved
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_else(|| resolved.clone())
                            .join(&link)
                    };
                    resolved = canon_ancestor_checked(&link_abs, &canonical_root, rel)?;
                }
            }
        }
        Ok(resolved)
    }

    /// Execute one tool by name; returns a textual result for the model.
    pub async fn execute(&self, name: &str, args: &Value) -> Result<String, ToolError> {
        match name {
            "read_file" => {
                let path = self.resolve(arg_str(args, "path")?)?;
                // B-1: bounded read — load at most cap+1 bytes, never the
                // whole file. Bytes beyond the cap are dropped before the
                // UTF-8 conversion, so an invalid tail cannot fail the read.
                use tokio::io::AsyncReadExt;
                // v0.4 TOCTOU hardening: refuse symlinks swapped in after resolve().
                let mut opts = tokio::fs::OpenOptions::new();
                opts.read(true);
                #[cfg(unix)]
                {
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                let f = opts.open(&path).await?;
                let mut raw = Vec::new();
                f.take(self.max_output_bytes as u64 + 1)
                    .read_to_end(&mut raw)
                    .await?;
                let content = String::from_utf8_lossy(&raw).into_owned();
                Ok(truncate_output(content, self.max_output_bytes))
            }
            "write_file" => {
                let path = self.resolve(arg_str(args, "path")?)?;
                let content = arg_str(args, "content")?;
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                // B-5: atomic write — temp file, fsync, rename.
                write_atomic(&path, content.as_bytes()).await?;
                Ok(format!("OK: wrote {} bytes", content.len()))
            }
            "edit_file" => {
                let path = self.resolve(arg_str(args, "path")?)?;
                let old_text = arg_str(args, "old_text")?;
                let new_text = arg_str(args, "new_text")?;
                let content = tokio::fs::read_to_string(&path).await?;
                let count = content.matches(old_text).count();
                match count {
                    0 => Err(ToolError::BadArgs("old_text not found in file".into())),
                    1 => {
                        let updated = content.replacen(old_text, new_text, 1);
                        // B-5: atomic write.
                        write_atomic(&path, updated.as_bytes()).await?;
                        Ok("OK: replaced 1 occurrence".into())
                    }
                    n => Err(ToolError::BadArgs(format!(
                        "old_text matches {n} times; it must be unique"
                    ))),
                }
            }
            "list_dir" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or(".");
                let dir = self.resolve(rel)?;
                let mut entries: Vec<String> = Vec::new();
                let mut iter = tokio::fs::read_dir(&dir).await?;
                while let Some(entry) = iter.next_entry().await? {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let suffix = if entry.file_type().await?.is_dir() {
                        "/"
                    } else {
                        ""
                    };
                    entries.push(format!("{name}{suffix}"));
                }
                entries.sort();
                // B-9: same cap as other outputs.
                Ok(truncate_output(entries.join("\n"), self.max_output_bytes))
            }
            "execute" => {
                let command = arg_str(args, "command")?;
                self.check_command_policy(command)?;
                let cwd = self.root.canonicalize()?;
                let mut cmd = tokio::process::Command::new("sh");
                cmd.arg("-c")
                    .arg(command)
                    .current_dir(&cwd)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .kill_on_drop(true)
                    // S-2 hardening: no inherited environment; minimal PATH.
                    // `execute` is still NOT a sandbox — see README security.
                    .env_clear()
                    .env("PATH", "/usr/local/bin:/usr/bin:/bin")
                    .env("HOME", std::env::var("HOME").unwrap_or_default());
                // B-7: own process group so a timeout can kill descendants.
                #[cfg(unix)]
                {
                    cmd.process_group(0);
                }
                let mut child = cmd.spawn()?;

                // B-1: bounded concurrent pipe reads. After the cap, bytes
                // are drained and discarded so the child never blocks on a
                // full pipe; memory stays O(cap).
                let out_pipe = child.stdout.take().expect("stdout piped");
                let err_pipe = child.stderr.take().expect("stderr piped");
                let cap = self.max_output_bytes;
                let reads = async {
                    tokio::join!(read_bounded(out_pipe, cap), read_bounded(err_pipe, cap))
                };

                match tokio::time::timeout(self.command_timeout, reads).await {
                    Err(_) => {
                        kill_process_group(&mut child);
                        Err(ToolError::Timeout(self.command_timeout))
                    }
                    Ok((stdout_res, stderr_res)) => {
                        if stdout_res.1 || stderr_res.1 {
                            kill_process_group(&mut child);
                        }
                        let waited = tokio::time::timeout(self.command_timeout, child.wait()).await;
                        let mut result = String::new();
                        result.push_str(String::from_utf8_lossy(&stdout_res.0).trim_end());
                        let stderr_txt = String::from_utf8_lossy(&stderr_res.0)
                            .trim_end()
                            .to_string();
                        if !stderr_txt.is_empty() {
                            result.push_str("\n[stderr]\n");
                            result.push_str(&stderr_txt);
                        }
                        match waited {
                            Ok(Ok(status)) if status.success() => {}
                            Ok(Ok(status)) => result
                                .push_str(&format!("\n[exit {}]", status.code().unwrap_or(-1))),
                            _ => result.push_str("\n[exit killed]"),
                        }
                        if stdout_res.1 || stderr_res.1 {
                            // Keep the marker INSIDE the cap so it survives
                            // the final truncation.
                            let marker = format!(
                                "\n[output truncated: exceeded {} bytes]",
                                self.max_output_bytes
                            );
                            let room = self.max_output_bytes.saturating_sub(marker.len());
                            result = truncate_output(result, room);
                            result.push_str(&marker);
                            return Ok(result);
                        }
                        Ok(truncate_output(result, self.max_output_bytes))
                    }
                }
            }
            other => Err(ToolError::UnknownTool(other.into())),
        }
    }
}

/// Read at most `cap` bytes into a buffer, then drain-and-discard until EOF so
/// the writer can never block on a full pipe (B-1). Returns `(bytes, hit_cap)`.
async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(mut r: R, cap: usize) -> (Vec<u8>, bool) {
    use tokio::io::AsyncReadExt;
    let mut buf: Vec<u8> = Vec::new();
    let mut hit_cap = false;
    let mut chunk = [0u8; 8192];
    loop {
        let want = if buf.len() < cap {
            (cap - buf.len()).min(chunk.len())
        } else {
            if !hit_cap {
                hit_cap = true;
            }
            chunk.len()
        };
        match r.read(&mut chunk[..want]).await {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < cap {
                    let room = cap - buf.len();
                    let take = n.min(room);
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
            Err(_) => break,
        }
    }
    (buf, hit_cap)
}

/// Kill the child's whole process group (B-7): SIGKILL to `-pgid`, then
/// signal the direct child as a fallback.
#[cfg(unix)]
fn kill_process_group(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
}

#[cfg(not(unix))]
fn kill_process_group(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
}

/// Atomic file write (B-5): temp sibling → fsync → rename over the target.
pub(crate) async fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = tokio::fs::File::create(&tmp).await?;
    f.write_all(bytes).await?;
    f.sync_all().await?;
    drop(f);
    tokio::fs::rename(&tmp, path).await
}

/// Canonicalize the deepest existing ancestor of `path` (the path itself may
/// be dangling), verify containment against `canonical_root`, then re-append
/// the remaining components. Used for symlink target resolution (Round 2 2.2)
/// and non-existent targets (Round 1 2.4).
fn canon_ancestor_checked(
    path: &std::path::Path,
    canonical_root: &std::path::Path,
    rel: &str,
) -> Result<PathBuf, ToolError> {
    let mut existing = path.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        if existing == canonical_root {
            break;
        }
        let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
            return Err(ToolError::BadArgs(format!("invalid path: {rel}")));
        };
        suffix.push(name);
        match existing.parent() {
            Some(parent) => existing = parent.to_path_buf(),
            None => break,
        }
    }
    let canon = existing.canonicalize()?;
    if !canon.starts_with(canonical_root) {
        return Err(ToolError::PathOutsideRoot(rel.into()));
    }
    let mut target = canon;
    for name in suffix.iter().rev() {
        target.push(name);
    }
    Ok(target)
}

/// Cap a tool result to `max` bytes on a UTF-8 char boundary, with a
/// `[truncated]` notice (Round 2 audit 3.3).
fn truncate_output(mut s: String, max: usize) -> String {
    let original_len = s.len();
    if original_len <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str(&format!(
        "\n[truncated: showed {end} of {original_len} bytes]"
    ));
    s
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::BadArgs(format!("missing string argument: {key}")))
}
