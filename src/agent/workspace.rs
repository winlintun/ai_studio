//! Workspace inspection, Git review/commit, and App Snapshot helpers (v0.6).
//!
//! All git operations are strictly local (never push) and snapshots use
//! `git stash apply` (preserving checkpoints per zero-overwrite safety).

use std::path::Path;
use std::process::Command;

/// Directories skipped by the workspace file tree viewer.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    "dist",
    "build",
];

/// Recursively list relative file paths under `root` (sorted, capped at `max_entries`).
pub fn list_workspace_files(root: &Path, max_entries: usize) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    walk_files(root, root, max_entries, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_files(
    root: &Path,
    dir: &Path,
    max_entries: usize,
    out: &mut Vec<String>,
) -> std::io::Result<()> {
    if out.len() >= max_entries {
        return Ok(());
    }
    let mut entries: Vec<std::fs::DirEntry> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if out.len() >= max_entries {
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            // Skip symlinks during tree walk so the viewer never follows links outside root.
            continue;
        }
        if ft.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            walk_files(root, &entry.path(), max_entries, out)?;
        } else if ft.is_file() {
            if let Ok(rel) = entry.path().strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(())
}

/// Snapshot of local git status + diff for the Review & Commit panel.
#[derive(Debug, Clone, Default)]
pub struct GitReview {
    pub branch: String,
    pub status_lines: Vec<String>,
    pub diff_text: String,
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, String> {
    // R5-P3: disable interactive credential prompts so git never hangs headless.
    let out = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(if !stderr.is_empty() { stderr } else { stdout })
    }
}

/// Inspect branch, short status, and unstaged+staged diff (bounded to `max_diff_bytes`).
pub fn inspect_git(root: &Path, max_diff_bytes: usize) -> Result<GitReview, String> {
    let branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?
        .trim()
        .to_string();
    let status_raw = run_git(root, &["status", "--short"])?;
    let status_lines: Vec<String> = status_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect();
    let mut diff_text = run_git(root, &["diff", "HEAD"]).unwrap_or_else(|_| {
        // Repo with no commits yet — fall back to plain `git diff`.
        run_git(root, &["diff"]).unwrap_or_default()
    });
    if diff_text.len() > max_diff_bytes {
        let mut end = max_diff_bytes;
        while end > 0 && !diff_text.is_char_boundary(end) {
            end -= 1;
        }
        diff_text.truncate(end);
        diff_text.push_str("\n[diff truncated]");
    }
    Ok(GitReview {
        branch,
        status_lines,
        diff_text,
    })
}

/// Stage workspace changes (excluding `.ai-studio/` artifacts by default, R5-S4)
/// and commit locally (NEVER pushes).
pub fn git_commit_all(root: &Path, message: &str) -> Result<String, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err("commit message cannot be empty".into());
    }
    run_git(root, &["add", "-A", "--", ".", ":!.ai-studio"])?;
    run_git(root, &["commit", "-m", msg])
}

/// Create a labeled local checkpoint via `git stash push -u -m`.
pub fn create_snapshot(root: &Path, label: &str) -> Result<String, String> {
    let clean = label.trim();
    let msg = if clean.is_empty() {
        "ai-studio-snapshot".to_string()
    } else {
        format!("ai-studio-snapshot: {clean}")
    };
    run_git(root, &["stash", "push", "-u", "-m", &msg])
}

/// List local checkpoints (`git stash list`).
pub fn list_snapshots(root: &Path) -> Result<Vec<String>, String> {
    let raw = run_git(root, &["stash", "list"])?;
    Ok(raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect())
}

/// Restore the most recent checkpoint using `git stash apply` (preserves stash entry).
pub fn restore_latest_snapshot(root: &Path) -> Result<String, String> {
    run_git(root, &["stash", "apply"])
}
