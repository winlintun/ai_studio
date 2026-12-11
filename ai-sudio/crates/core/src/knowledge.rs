use crate::protocol::CoreResult;
use crate::security::{redact_secrets, write_atomic_0600};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityFinding {
    pub file: String,
    pub line: usize,
    pub severity: String,
    pub rule: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoWikiReport {
    pub workspace: String,
    pub total_files: usize,
    pub languages: Vec<(String, usize)>,
    pub markdown: String,
}

/// Persistent secret-redacted Project + Global Memory store.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    global_path: PathBuf,
}

impl MemoryStore {
    pub fn new(global_path: impl Into<PathBuf>) -> Self {
        Self {
            global_path: global_path.into(),
        }
    }

    pub fn project_memory_path(workspace: &Path) -> PathBuf {
        workspace.join(".ai-studio").join("memory.md")
    }

    pub fn read_global(&self) -> String {
        fs::read_to_string(&self.global_path).unwrap_or_default()
    }

    pub fn read_project(&self, workspace: &Path) -> String {
        fs::read_to_string(Self::project_memory_path(workspace)).unwrap_or_default()
    }

    pub fn append_global(&self, note: &str) -> CoreResult<()> {
        append_redacted(&self.global_path, note)
    }

    pub fn append_project(&self, workspace: &Path, note: &str) -> CoreResult<()> {
        append_redacted(&Self::project_memory_path(workspace), note)
    }

    pub fn save_global(&self, content: &str) -> CoreResult<()> {
        let clean = redact_secrets(content);
        write_atomic_0600(&self.global_path, clean.as_bytes())
    }
}

fn append_redacted(path: &Path, note: &str) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let clean = redact_secrets(note.trim());
    if clean.is_empty() {
        return Ok(());
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    writeln!(file, "- {clean}")?;
    file.flush()?;
    Ok(())
}

/// Generate a concise Repo Wiki overview for the active workspace.
pub fn generate_repo_wiki(workspace: &Path) -> CoreResult<RepoWikiReport> {
    let canon = fs::canonicalize(workspace)?;
    let mut total_files = 0usize;
    let mut ext_counts = std::collections::BTreeMap::<String, usize>::new();
    let mut top_entries = Vec::new();

    if let Ok(entries) = fs::read_dir(&canon) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | "target" | "node_modules" | "dist") {
                continue;
            }
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            top_entries.push(if is_dir { format!("{name}/") } else { name });
        }
    }
    top_entries.sort();

    walk_wiki(&canon, &mut total_files, &mut ext_counts, 0);

    let mut languages: Vec<(String, usize)> = ext_counts.into_iter().collect();
    languages.sort_by_key(|a| std::cmp::Reverse(a.1));
    languages.truncate(12);

    let mut md = format!("# Repo Wiki — `{}`\n\n", canon.display());
    md.push_str(&format!("- **Scanned files:** {total_files}\n"));
    md.push_str("## Top-Level Structure\n");
    for item in &top_entries {
        md.push_str(&format!("- `{item}`\n"));
    }
    md.push_str("\n## Language Breakdown\n");
    for (ext, count) in &languages {
        md.push_str(&format!("- `.{ext}`: {count} files\n"));
    }

    Ok(RepoWikiReport {
        workspace: canon.display().to_string(),
        total_files,
        languages,
        markdown: md,
    })
}

fn walk_wiki(
    dir: &Path,
    total_files: &mut usize,
    ext_counts: &mut std::collections::BTreeMap<String, usize>,
    depth: usize,
) {
    if depth > 6 || *total_files > 4000 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "dist" | ".next"
        ) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_wiki(&path, total_files, ext_counts, depth + 1);
        } else if meta.is_file() {
            *total_files += 1;
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("other")
                .to_ascii_lowercase();
            *ext_counts.entry(ext).or_insert(0) += 1;
        }
    }
}

/// Static code security scanner: detects hardcoded API keys, `eval(`, `dangerouslySetInnerHTML`, etc.
pub fn scan_workspace_security(
    workspace: &Path,
    max_findings: usize,
) -> CoreResult<Vec<SecurityFinding>> {
    let canon = fs::canonicalize(workspace)?;
    let mut findings = Vec::new();
    walk_scan(&canon, &canon, max_findings, &mut findings, 0);
    Ok(findings)
}

fn walk_scan(
    root: &Path,
    dir: &Path,
    max_findings: usize,
    out: &mut Vec<SecurityFinding>,
    depth: usize,
) {
    if depth > 6 || out.len() >= max_findings {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= max_findings {
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "dist" | ".next"
        ) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_scan(root, &path, max_findings, out, depth + 1);
        } else if meta.is_file() && meta.len() <= 256 * 1024 {
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let rel = path
                .strip_prefix(root)
                .map(|p| p.display().to_string())
                .unwrap_or(name);
            for (idx, line) in content.lines().enumerate() {
                if out.len() >= max_findings {
                    break;
                }
                let rules: &[(&str, &str, &str)] = &[
                    ("sk-proj-", "high", "hardcoded_openai_key"),
                    ("AIzaSy", "high", "hardcoded_google_key"),
                    (
                        "-----BEGIN PRIVATE KEY-----",
                        "critical",
                        "private_key_material",
                    ),
                    ("dangerouslySetInnerHTML", "medium", "react_raw_html_sink"),
                    ("eval(", "medium", "dynamic_eval"),
                ];
                for (needle, severity, rule) in rules {
                    if line.contains(needle) {
                        out.push(SecurityFinding {
                            file: rel.clone(),
                            line: idx + 1,
                            severity: (*severity).to_string(),
                            rule: (*rule).to_string(),
                            snippet: redact_secrets(line.trim()),
                        });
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
    fn memory_redacts_secrets_and_wiki_scan_work() {
        let ws = tempdir().unwrap();
        let mem = MemoryStore::new(ws.path().join("global_memory.md"));
        mem.append_project(ws.path(), "Remember token sk-1234567890abcdef")
            .unwrap();
        let proj = mem.read_project(ws.path());
        assert!(proj.contains("[REDACTED]"));
        assert!(!proj.contains("sk-1234567890abcdef"));

        fs::write(ws.path().join("app.ts"), "const x = eval(userInput);\n").unwrap();
        let wiki = generate_repo_wiki(ws.path()).unwrap();
        assert!(wiki.total_files >= 1);

        let findings = scan_workspace_security(ws.path(), 20).unwrap();
        assert!(findings.iter().any(|f| f.rule == "dynamic_eval"));
    }
}
