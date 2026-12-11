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

/// Generate and save `<workspace>/.ai-studio/repo-wiki.md`.
pub fn save_repo_wiki(root: &Path) -> std::io::Result<(PathBuf, String)> {
    let wiki = generate_repo_wiki(root)?;
    let dir = root.join(STUDIO_DIR);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(WIKI_FILE);
    std::fs::write(&path, &wiki)?;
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
    let dir = root.join(STUDIO_DIR).join(CARDS_DIR);
    std::fs::create_dir_all(&dir)?;
    let safe = sanitize_id(&card.id);
    let path = dir.join(format!("{safe}.md"));
    let body = redact_secrets(&card.body);
    let content = format!(
        "---\ntitle: {}\ntags: {}\n---\n\n{}\n",
        card.title.trim(),
        card.tags.join(", "),
        body.trim()
    );
    std::fs::write(&path, content)?;
    Ok(path)
}

/// Load all knowledge cards from `<workspace>/.ai-studio/cards/`.
pub fn list_cards(root: &Path) -> std::io::Result<Vec<KnowledgeCard>> {
    let dir = root.join(STUDIO_DIR).join(CARDS_DIR);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut cards = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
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

/// Append a secret-redacted note to `<workspace>/.ai-studio/memory.md` (zero-overwrite).
pub fn append_project_memory(root: &Path, note: &str) -> std::io::Result<()> {
    use std::io::Write;
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let dir = root.join(STUDIO_DIR);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(MEMORY_FILE);
    let safe = redact_secrets(trimmed);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "- {safe}")?;
    Ok(())
}

/// Load `<workspace>/.ai-studio/memory.md` (bounded to 4 KiB; empty if missing).
pub fn load_project_memory(root: &Path) -> String {
    let path = root.join(STUDIO_DIR).join(MEMORY_FILE);
    match std::fs::read_to_string(path) {
        Ok(s) => s.chars().take(4096).collect(),
        Err(_) => String::new(),
    }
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
