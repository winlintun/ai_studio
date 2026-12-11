//! Local Repo Wiki, Knowledge Cards, Persistent Project Memory & Code Security Scan (v0.7).
//!
//! All data lives locally under `<workspace>/.ai-studio/` (plain Markdown,
//! secret-redacted, zero-overwrite for memory, symlink-safe).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::history::redact_secrets;
use super::workspace::list_workspace_files;

const STUDIO_DIR: &str = ".ai-studio";
const CARDS_DIR: &str = "cards";
const MEMORY_FILE: &str = "memory.md";
const WIKI_FILE: &str = "repo-wiki.md";

/// Ensure `<root>/.ai-studio[/subdirs...]` exists without following any symlink (R5-S1).
pub(crate) fn ensure_studio_dir(root: &Path, subdirs: &[&str]) -> std::io::Result<PathBuf> {
    let canon_root = root.canonicalize()?;
    let mut cur = canon_root.clone();
    for part in std::iter::once(STUDIO_DIR).chain(subdirs.iter().copied()) {
        cur = cur.join(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("refusing to follow symlink at {}", cur.display()),
                    ));
                }
                if !meta.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("expected directory at {}", cur.display()),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur)?;
            }
            Err(e) => return Err(e),
        }
    }
    let canon_dir = cur.canonicalize()?;
    if !canon_dir.starts_with(&canon_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "studio directory escapes workspace root",
        ));
    }
    Ok(canon_dir)
}

/// Validate that `<root>/.ai-studio/<rel_parts...>` contains no symlinks and stays inside `root` (R5-S1).
pub(crate) fn validate_studio_path_no_symlink(
    root: &Path,
    rel_parts: &[&str],
) -> std::io::Result<PathBuf> {
    let canon_root = root.canonicalize()?;
    let mut cur = canon_root.clone();
    for part in std::iter::once(STUDIO_DIR).chain(rel_parts.iter().copied()) {
        cur = cur.join(part);
        let meta = std::fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to follow symlink at {}", cur.display()),
            ));
        }
    }
    let canon = cur.canonicalize()?;
    if !canon.starts_with(&canon_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "studio path escapes workspace root",
        ));
    }
    Ok(canon)
}

/// Open a studio file for reading with `O_NOFOLLOW` on Unix (R5-S1).
pub(crate) fn open_studio_read(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Open a studio file for writing/appending without following symlinks (R5-S1).
pub(crate) fn open_studio_write(path: &Path, append: bool) -> std::io::Result<std::fs::File> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to write through symlink at {}", path.display()),
            ));
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// One reusable knowledge card stored as Markdown under `.ai-studio/cards/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeCard {
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub body: String,
}

/// One static security finding from [`scan_workspace_security`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityFinding {
    pub file: String,
    pub line: usize,
    pub rule: String,
}

fn sanitize_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "card".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Generate a Markdown Repo Wiki summarizing workspace files and top doc lines.
pub fn generate_repo_wiki(root: &Path) -> std::io::Result<String> {
    let files = list_workspace_files(root, 400)?;
    let mut by_group: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in files {
        if rel.starts_with(STUDIO_DIR) {
            continue;
        }
        let group = rel
            .split('/')
            .next()
            .filter(|_| rel.contains('/'))
            .unwrap_or("(root)")
            .to_string();
        by_group.entry(group).or_default().push(rel);
    }

    let mut out = String::from("# Repo Wiki\n\n");
    out.push_str(&format!(
        "- Workspace: `{}`\n- Indexed groups: {}\n\n",
        root.display(),
        by_group.len()
    ));

    for (group, entries) in by_group {
        out.push_str(&format!("## {group}\n\n"));
        for rel in entries {
            let summary = first_doc_line(&root.join(&rel));
            if let Some(doc) = summary {
                out.push_str(&format!("- `{rel}` — {doc}\n"));
            } else {
                out.push_str(&format!("- `{rel}`\n"));
            }
        }
        out.push('\n');
    }
    Ok(out)
}

/// Generate a diff-aware Markdown Repo Wiki (v1.2): highlights git-modified /
/// untracked workspace files at the top so small local models focus their context
/// budget on active modules first, followed by the full module index.
pub fn generate_diff_aware_repo_wiki(root: &Path) -> std::io::Result<String> {
    let base_wiki = generate_repo_wiki(root)?;
    let changed = list_git_changed_files(root);
    if changed.is_empty() {
        return Ok(base_wiki);
    }
    let mut section = String::from("## Recently Modified (Git Diff Focus)\n\n");
    for rel in changed.iter().take(40) {
        if let Some(doc) = first_doc_line(&root.join(rel)) {
            section.push_str(&format!("- `{rel}` — {doc}\n"));
        } else {
            section.push_str(&format!("- `{rel}`\n"));
        }
    }
    section.push('\n');
    if let Some(pos) = base_wiki.find("\n## ") {
        let mut combined = String::with_capacity(base_wiki.len() + section.len() + 2);
        combined.push_str(&base_wiki[..pos + 1]);
        combined.push_str(&section);
        combined.push_str(&base_wiki[pos + 1..]);
        Ok(combined)
    } else {
        Ok(format!("{base_wiki}\n{section}"))
    }
}

fn list_git_changed_files(root: &Path) -> Vec<String> {
    let Ok(out) = std::process::Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-uall"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut files = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let path_part = line[3..].trim();
        let rel = path_part
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst.trim())
            .unwrap_or(path_part)
            .trim_matches('"');
        if !rel.is_empty() && !rel.starts_with(STUDIO_DIR) {
            files.push(rel.to_string());
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Generate and save `<workspace>/.ai-studio/repo-wiki.md` (diff-aware).
pub fn save_repo_wiki(root: &Path) -> std::io::Result<(PathBuf, String)> {
    use std::io::Write;
    let wiki = generate_diff_aware_repo_wiki(root)?;
    let dir = ensure_studio_dir(root, &[])?;
    let path = dir.join(WIKI_FILE);
    let mut f = open_studio_write(&path, false)?;
    f.write_all(wiki.as_bytes())?;
    Ok((path, wiki))
}

fn first_doc_line(path: &Path) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut raw = String::new();
    f.take(1024).read_to_string(&mut raw).ok()?;
    for line in raw.lines().take(8) {
        let t = line.trim();
        if let Some(doc) = t
            .strip_prefix("//!")
            .or_else(|| t.strip_prefix("///"))
            .or_else(|| t.strip_prefix("# "))
        {
            let clean = doc.trim();
            if !clean.is_empty() {
                return Some(clean.chars().take(120).collect());
            }
        }
    }
    None
}

/// Save a knowledge card to `<workspace>/.ai-studio/cards/<id>.md`.
pub fn save_card(root: &Path, card: &KnowledgeCard) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let dir = ensure_studio_dir(root, &[CARDS_DIR])?;
    let safe = sanitize_id(&card.id);
    let path = dir.join(format!("{safe}.md"));
    let body = redact_secrets(&card.body);
    let content = format!(
        "---\ntitle: {}\ntags: {}\n---\n\n{}\n",
        card.title.trim(),
        card.tags.join(", "),
        body.trim()
    );
    let mut f = open_studio_write(&path, false)?;
    f.write_all(content.as_bytes())?;
    Ok(path)
}

/// Load all knowledge cards from `<workspace>/.ai-studio/cards/`.
pub fn list_cards(root: &Path) -> std::io::Result<Vec<KnowledgeCard>> {
    use std::io::Read;
    let dir = match validate_studio_path_no_symlink(root, &[CARDS_DIR]) {
        Ok(d) if d.is_dir() => d,
        Ok(_) => return Ok(Vec::new()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut cards = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            continue;
        }
        let Ok(f) = open_studio_read(&path) else {
            continue;
        };
        let mut raw = String::new();
        if f.take(64 * 1024).read_to_string(&mut raw).is_err() {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("card")
            .to_string();
        cards.push(parse_card(id, &raw));
    }
    cards.sort_by(|a, b| a.title.cmp(&b.title));
    Ok(cards)
}

fn parse_card(id: String, raw: &str) -> KnowledgeCard {
    let mut title = id.clone();
    let mut tags = Vec::new();
    let mut body = raw.to_string();

    if let Some(rest) = raw.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let header = &rest[..end];
            for line in header.lines() {
                if let Some(t) = line.strip_prefix("title:") {
                    let v = t.trim();
                    if !v.is_empty() {
                        title = v.to_string();
                    }
                } else if let Some(tg) = line.strip_prefix("tags:") {
                    tags = tg
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
            body = rest[end + 4..].trim().to_string();
        }
    }
    KnowledgeCard {
        id,
        title,
        tags,
        body,
    }
}

/// Case-insensitive search across card titles, tags, and bodies.
pub fn search_cards(root: &Path, query: &str) -> std::io::Result<Vec<KnowledgeCard>> {
    let q = query.trim().to_lowercase();
    let all = list_cards(root)?;
    if q.is_empty() {
        return Ok(all);
    }
    Ok(all
        .into_iter()
        .filter(|c| {
            c.title.to_lowercase().contains(&q)
                || c.body.to_lowercase().contains(&q)
                || c.tags.iter().any(|t| t.to_lowercase().contains(&q))
        })
        .collect())
}

/// Import a workspace-contained Markdown/text file as a Knowledge Card (`data-import`).
pub fn import_markdown_file(root: &Path, src_rel_path: &str) -> Result<KnowledgeCard, String> {
    let rel = src_rel_path.trim();
    if rel.is_empty() || rel.contains("..") || Path::new(rel).is_absolute() {
        return Err(format!("invalid workspace-relative path: {rel}"));
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("workspace root error: {e}"))?;
    let full = canon_root.join(rel);
    let canon_full = full
        .canonicalize()
        .map_err(|e| format!("cannot read `{rel}`: {e}"))?;
    if !canon_full.starts_with(&canon_root) {
        return Err(format!("path escapes workspace root: {rel}"));
    }
    let raw =
        std::fs::read_to_string(&canon_full).map_err(|e| format!("failed to read `{rel}`: {e}"))?;
    let capped: String = raw.chars().take(16 * 1024).collect();
    let title = capped
        .lines()
        .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| rel.to_string());
    let card = KnowledgeCard {
        id: sanitize_id(rel),
        title,
        tags: vec!["imported".into()],
        body: capped,
    };
    save_card(root, &card).map_err(|e| format!("failed to save card: {e}"))?;
    Ok(card)
}

/// Append a secret-redacted note to `<workspace>/.ai-studio/memory.md` (zero-overwrite, symlink-safe).
pub fn append_project_memory(root: &Path, note: &str) -> std::io::Result<()> {
    use std::io::Write;
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let dir = ensure_studio_dir(root, &[])?;
    let path = dir.join(MEMORY_FILE);
    let safe = redact_secrets(trimmed);
    let mut f = open_studio_write(&path, true)?;
    writeln!(f, "- {safe}")?;
    Ok(())
}

/// Load `<workspace>/.ai-studio/memory.md` (symlink-safe, secret-redacted on read, bounded to 4 KiB).
pub fn load_project_memory(root: &Path) -> String {
    use std::io::Read;
    let Ok(path) = validate_studio_path_no_symlink(root, &[MEMORY_FILE]) else {
        return String::new();
    };
    let Ok(f) = open_studio_read(&path) else {
        return String::new();
    };
    let mut raw = String::new();
    if f.take(16 * 1024).read_to_string(&mut raw).is_err() {
        return String::new();
    }
    let redacted = redact_secrets(&raw);
    redacted.chars().take(4096).collect()
}

/// Default path for user-wide cross-project Global Memory (`<config_dir>/ai-studio-agent/global-memory.md`, v1.2).
pub fn global_memory_path(config_dir: &Path) -> PathBuf {
    config_dir.join("ai-studio-agent").join("global-memory.md")
}

/// Append a secret-redacted note to Global Memory (`0600` perms, symlink-safe, zero-overwrite, v1.2).
pub fn append_global_memory(path: &Path, note: &str) -> std::io::Result<()> {
    use std::io::Write;
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to write through symlink at global memory {}",
                    path.display()
                ),
            ));
        }
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let safe = redact_secrets(trimmed);
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = opts.open(path)?;
    writeln!(f, "- {safe}")?;
    Ok(())
}

/// Load Global Memory (symlink-safe, secret-redacted on read, bounded to 4 KiB, v1.2).
pub fn load_global_memory(path: &Path) -> String {
    use std::io::Read;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return String::new();
    };
    if meta.file_type().is_symlink() {
        return String::new();
    }
    let Ok(f) = open_studio_read(path) else {
        return String::new();
    };
    let mut raw = String::new();
    if f.take(16 * 1024).read_to_string(&mut raw).is_err() {
        return String::new();
    }
    let redacted = redact_secrets(&raw);
    redacted.chars().take(4096).collect()
}

/// Auto-Memory (v2.0 M3): extract distilled notes prefixed with `RULE:`, `DECISION:`,
/// `LESSON:`, `REMEMBER:`, or `NOTE:` from completed assistant text, redact secrets,
/// deduplicate against existing Project Memory, and append new entries (zero-overwrite).
pub fn extract_and_save_auto_memory(root: &Path, text: &str) -> std::io::Result<usize> {
    let existing = load_project_memory(root);
    let mut added = 0usize;
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches(['-', '*', '•']).trim();
        let upper = trimmed.to_ascii_uppercase();
        let is_note = ["RULE:", "DECISION:", "LESSON:", "REMEMBER:", "NOTE:"]
            .iter()
            .any(|p| upper.starts_with(p));
        if !is_note || trimmed.len() < 8 {
            continue;
        }
        let safe = redact_secrets(trimmed);
        if existing.contains(&safe) {
            continue;
        }
        append_project_memory(root, &safe)?;
        added += 1;
    }
    Ok(added)
}

/// Lightweight local static security scan (`code-security` / `better-harness`).
/// Checks workspace source files for hardcoded secrets (`sk-`, `ghp_`, `AKIA`, `hf_`,
/// PEM private keys) and `unsafe {` blocks.
pub fn scan_workspace_security(root: &Path) -> std::io::Result<Vec<SecurityFinding>> {
    use std::io::Read;
    let files = list_workspace_files(root, 400)?;
    let mut findings = Vec::new();
    for rel in files {
        if rel.starts_with(STUDIO_DIR) || rel.starts_with("tests/") {
            continue;
        }
        let full = root.join(&rel);
        let Ok(f) = std::fs::File::open(&full) else {
            continue;
        };
        let mut raw = String::new();
        if f.take(128 * 1024).read_to_string(&mut raw).is_err() {
            continue;
        }
        for (idx, line) in raw.lines().enumerate() {
            let line_no = idx + 1;
            if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
                findings.push(SecurityFinding {
                    file: rel.clone(),
                    line: line_no,
                    rule: "hardcoded private key secret".into(),
                });
            } else if has_secret_token(line) {
                findings.push(SecurityFinding {
                    file: rel.clone(),
                    line: line_no,
                    rule: "possible hardcoded secret token".into(),
                });
            }
            if rel.ends_with(".rs") && line.contains("unsafe {") {
                findings.push(SecurityFinding {
                    file: rel.clone(),
                    line: line_no,
                    rule: "rust unsafe block (audit manually)".into(),
                });
            }
        }
    }
    Ok(findings)
}

fn has_secret_token(line: &str) -> bool {
    for (prefix, min_len) in [
        ("sk-", 20usize),
        ("ghp_", 16),
        ("hf_", 16),
        ("AKIA", 16),
        ("xoxb-", 16),
    ] {
        if let Some(pos) = line.find(prefix) {
            let rest = &line[pos + prefix.len()..];
            let token_len = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .count();
            if token_len >= min_len {
                return true;
            }
        }
    }
    false
}
