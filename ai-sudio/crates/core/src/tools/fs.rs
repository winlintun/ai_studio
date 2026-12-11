use crate::protocol::{CoreError, CoreResult, DiffPreview};
use crate::security::{cap_output, redact_secrets, resolve_workspace_path};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

/// Open an existing file with `O_NOFOLLOW` on Unix to avoid TOCTOU symlink swaps.
fn open_read_nofollow(path: &Path) -> CoreResult<fs::File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    Ok(opts.open(path)?)
}

pub fn read_workspace_file(
    workspace: &Path,
    rel_path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_bytes: usize,
) -> CoreResult<String> {
    let resolved = resolve_workspace_path(workspace, rel_path)?;
    let mut file = open_read_nofollow(&resolved)?;
    let mut buf = String::new();
    file.read_to_string(&mut buf)?;

    let lines: Vec<&str> = buf.lines().collect();
    let start = start_line.unwrap_or(1).max(1);
    let end = end_line.unwrap_or(lines.len()).min(lines.len());

    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        if line_no >= start && line_no <= end {
            out.push_str(&format!("{line_no:>4} | {line}\n"));
        }
    }
    Ok(redact_secrets(&cap_output(&out, max_bytes)))
}

/// Compute a lightweight line-by-line unified diff preview for UI/CLI approval cards.
pub fn compute_diff_preview(rel_path: &str, before: &str, after: &str) -> DiffPreview {
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let mut unified = format!("--- a/{rel_path}\n+++ b/{rel_path}\n");
    let mut additions = 0usize;
    let mut deletions = 0usize;

    let max_len = old_lines.len().max(new_lines.len());
    let mut i = 0usize;
    let mut j = 0usize;
    while i < old_lines.len() || j < new_lines.len() {
        match (old_lines.get(i), new_lines.get(j)) {
            (Some(a), Some(b)) if a == b => {
                unified.push_str(&format!(" {a}\n"));
                i += 1;
                j += 1;
            }
            (Some(a), Some(b)) => {
                // Simple lookahead of 1 line for clean insertion/deletion detection.
                if new_lines.get(j + 1) == Some(a) {
                    unified.push_str(&format!("+{b}\n"));
                    additions += 1;
                    j += 1;
                } else if old_lines.get(i + 1) == Some(b) {
                    unified.push_str(&format!("-{a}\n"));
                    deletions += 1;
                    i += 1;
                } else {
                    unified.push_str(&format!("-{a}\n+{b}\n"));
                    deletions += 1;
                    additions += 1;
                    i += 1;
                    j += 1;
                }
            }
            (Some(a), None) => {
                unified.push_str(&format!("-{a}\n"));
                deletions += 1;
                i += 1;
            }
            (None, Some(b)) => {
                unified.push_str(&format!("+{b}\n"));
                additions += 1;
                j += 1;
            }
            (None, None) => break,
        }
        if max_len > 2000 && unified.len() > 32 * 1024 {
            unified.push_str("... [diff truncated]\n");
            break;
        }
    }

    DiffPreview {
        path: rel_path.to_string(),
        unified_diff: redact_secrets(&unified),
        additions,
        deletions,
    }
}

pub fn preview_write_file(
    workspace: &Path,
    rel_path: &str,
    content: &str,
) -> CoreResult<DiffPreview> {
    let resolved = resolve_workspace_path(workspace, rel_path)?;
    let before = if resolved.exists() {
        fs::read_to_string(&resolved).unwrap_or_default()
    } else {
        String::new()
    };
    Ok(compute_diff_preview(rel_path, &before, content))
}

pub fn write_workspace_file(
    workspace: &Path,
    rel_path: &str,
    content: &str,
) -> CoreResult<DiffPreview> {
    let resolved = resolve_workspace_path(workspace, rel_path)?;
    let before = if resolved.exists() {
        fs::read_to_string(&resolved).unwrap_or_default()
    } else {
        String::new()
    };
    if let Some(parent) = resolved.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = opts.open(&resolved)?;
    f.write_all(content.as_bytes())?;
    f.flush()?;
    Ok(compute_diff_preview(rel_path, &before, content))
}

pub fn preview_edit_file(
    workspace: &Path,
    rel_path: &str,
    target: &str,
    replacement: &str,
) -> CoreResult<DiffPreview> {
    let resolved = resolve_workspace_path(workspace, rel_path)?;
    let before = fs::read_to_string(&resolved)?;
    if !before.contains(target) {
        return Err(CoreError::Tool(format!(
            "Target snippet not found in '{rel_path}'"
        )));
    }
    let after = before.replacen(target, replacement, 1);
    Ok(compute_diff_preview(rel_path, &before, &after))
}

pub fn edit_workspace_file(
    workspace: &Path,
    rel_path: &str,
    target: &str,
    replacement: &str,
) -> CoreResult<DiffPreview> {
    let resolved = resolve_workspace_path(workspace, rel_path)?;
    let mut file = open_read_nofollow(&resolved)?;
    let mut before = String::new();
    file.read_to_string(&mut before)?;
    if !before.contains(target) {
        return Err(CoreError::Tool(format!(
            "Target snippet not found in '{rel_path}'"
        )));
    }
    let after = before.replacen(target, replacement, 1);
    write_workspace_file(workspace, rel_path, &after)
}

pub fn list_workspace_dir(
    workspace: &Path,
    rel_path: &str,
    max_entries: usize,
) -> CoreResult<Vec<String>> {
    let target = if rel_path.trim().is_empty() || rel_path.trim() == "." {
        fs::canonicalize(workspace)?
    } else {
        resolve_workspace_path(workspace, rel_path)?
    };
    let mut entries = Vec::new();
    for entry in fs::read_dir(&target)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        entries.push(if is_dir { format!("{name}/") } else { name });
        if entries.len() >= max_entries {
            break;
        }
    }
    entries.sort();
    Ok(entries)
}

pub fn search_workspace_files(
    workspace: &Path,
    query: &str,
    max_matches: usize,
    max_bytes: usize,
) -> CoreResult<String> {
    if query.trim().is_empty() {
        return Err(CoreError::Tool("Search query cannot be empty".into()));
    }
    let canon_root = fs::canonicalize(workspace)?;
    let mut results = Vec::new();
    walk_search(&canon_root, &canon_root, query, max_matches, &mut results);
    let joined = if results.is_empty() {
        format!("No matches found for '{query}'.")
    } else {
        results.join("\n")
    };
    Ok(redact_secrets(&cap_output(&joined, max_bytes)))
}

fn walk_search(root: &Path, dir: &Path, query: &str, max_matches: usize, out: &mut Vec<String>) {
    if out.len() >= max_matches {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= max_matches {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "dist" | ".next"
        ) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_search(root, &path, query, max_matches, out);
        } else if meta.is_file() && meta.len() <= 512 * 1024 {
            if let Ok(content) = fs::read_to_string(&path) {
                let rel = path
                    .strip_prefix(root)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| name.clone());
                for (idx, line) in content.lines().enumerate() {
                    if line.contains(query) {
                        out.push(format!("{rel}:{}: {}", idx + 1, line.trim()));
                        if out.len() >= max_matches {
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn write_edit_read_and_diff_work_within_workspace() {
        let dir = tempdir().unwrap();
        let diff1 = write_workspace_file(
            dir.path(),
            "src/app.rs",
            "fn main() {\n    println!(\"hi\");\n}\n",
        )
        .unwrap();
        assert_eq!(diff1.additions, 3);

        let diff2 = edit_workspace_file(
            dir.path(),
            "src/app.rs",
            "println!(\"hi\")",
            "println!(\"hello\")",
        )
        .unwrap();
        assert_eq!(diff2.additions, 1);
        assert_eq!(diff2.deletions, 1);

        let read = read_workspace_file(dir.path(), "src/app.rs", None, None, 4096).unwrap();
        assert!(read.contains("println!(\"hello\")"));

        let found = search_workspace_files(dir.path(), "hello", 10, 4096).unwrap();
        assert!(found.contains("src/app.rs:2"));
    }
}
