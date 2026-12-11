use crate::protocol::{CoreError, CoreResult};
use std::fs;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

/// Constant-time byte comparison to prevent timing side-channels on API keys.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Non-loopback binds (e.g. `0.0.0.0`, LAN IPs) MUST require a non-empty API key.
pub fn bind_allowed(host: &str, api_key: Option<&str>) -> bool {
    let trimmed = host.trim();
    let is_loopback = if trimmed.eq_ignore_ascii_case("localhost") {
        true
    } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
        ip.is_loopback()
    } else {
        false
    };

    if is_loopback {
        return true;
    }
    api_key.map(|k| !k.trim().is_empty()).unwrap_or(false)
}

/// Redact common API keys, bearer tokens, and private keys before logging or persisting.
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();

    // Redact PEM private key blocks.
    while let Some(start) = out.find("-----BEGIN ") {
        if let Some(end_rel) = out[start..].find("-----END ") {
            let after_end = start + end_rel;
            let block_end = out[after_end..]
                .find('\n')
                .map(|i| after_end + i + 1)
                .unwrap_or(out.len());
            out.replace_range(start..block_end, "[REDACTED_PRIVATE_KEY]\n");
        } else {
            break;
        }
    }

    // Token prefix patterns to mask.
    const PREFIXES: &[&str] = &[
        "sk-proj-",
        "sk-ant-",
        "sk-",
        "AIza",
        "hf_",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
    ];

    for prefix in PREFIXES {
        out = redact_prefixed_token(&out, prefix);
    }

    // Mask "Bearer <token>" patterns.
    out = redact_bearer_tokens(&out);
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn redact_prefixed_token(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        result.push_str(&rest[..idx]);
        let candidate = &rest[idx..];
        let mut end = prefix.len();
        for ch in candidate[prefix.len()..].chars() {
            if is_token_char(ch) {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        // Only redact if it looks like a real secret token (at least 12 chars total).
        if end >= prefix.len() + 8 {
            result.push_str("[REDACTED]");
            rest = &candidate[end..];
        } else {
            result.push_str(prefix);
            rest = &candidate[prefix.len()..];
        }
    }
    result.push_str(rest);
    result
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("Bearer ") {
        result.push_str(&rest[..idx]);
        result.push_str("Bearer ");
        let after = &rest[idx + "Bearer ".len()..];
        let mut end = 0;
        for ch in after.chars() {
            if is_token_char(ch) {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        if end >= 8 {
            result.push_str("[REDACTED]");
            rest = &after[end..];
        } else {
            result.push_str(&after[..end]);
            rest = &after[end..];
        }
    }
    result.push_str(rest);
    result
}

/// Resolve a user-supplied path strictly within `workspace_root`.
/// Rejects `..` escapes, absolute paths outside root, and symlinks pointing outside root.
pub fn resolve_workspace_path(workspace_root: &Path, requested: &str) -> CoreResult<PathBuf> {
    if requested.trim().is_empty() {
        return Err(CoreError::Security("Empty path is not allowed".into()));
    }
    if requested.contains('\0') {
        return Err(CoreError::Security("NUL byte in path".into()));
    }

    let canon_root = fs::canonicalize(workspace_root).map_err(|e| {
        CoreError::Security(format!(
            "Workspace root '{}' is not accessible: {e}",
            workspace_root.display()
        ))
    })?;

    let req_path = Path::new(requested);
    let candidate = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        canon_root.join(req_path)
    };

    // Lexical normalization first.
    let mut normalized = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(CoreError::Security(format!(
                        "Path traversal rejected: '{requested}'"
                    )));
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }

    if !normalized.starts_with(&canon_root) {
        return Err(CoreError::Security(format!(
            "Path escapes workspace root: '{requested}'"
        )));
    }

    // Per-component symlink containment check for existing prefixes.
    let rel = normalized
        .strip_prefix(&canon_root)
        .map_err(|_| CoreError::Security("Failed to strip workspace prefix".into()))?;
    let mut cur = canon_root.clone();
    for comp in rel.components() {
        cur.push(comp);
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                let target = fs::canonicalize(&cur).map_err(|e| {
                    CoreError::Security(format!(
                        "Dangling or unreadable symlink '{}': {e}",
                        cur.display()
                    ))
                })?;
                if !target.starts_with(&canon_root) {
                    return Err(CoreError::Security(format!(
                        "Symlink escapes workspace root: '{requested}'"
                    )));
                }
                cur = target;
            }
        }
    }

    // Final canonical check if the path already exists.
    if cur.exists() {
        let final_canon = fs::canonicalize(&cur)?;
        if !final_canon.starts_with(&canon_root) {
            return Err(CoreError::Security(format!(
                "Resolved path escapes workspace root: '{requested}'"
            )));
        }
        return Ok(final_canon);
    }

    Ok(cur)
}

/// Truncate UTF-8 output safely at `max_bytes` with a `[truncated]` marker.
pub fn cap_output(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut cut = max_bytes;
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    format!(
        "{}\n... [truncated; {} bytes omitted]",
        &input[..cut],
        input.len().saturating_sub(cut)
    )
}

/// Write bytes atomically with `0600` permissions on Unix.
pub fn write_atomic_0600(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);

    {
        let mut file = fs::File::create(&tmp_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn constant_time_compare_works() {
        assert!(constant_time_eq(b"secret-123", b"secret-123"));
        assert!(!constant_time_eq(b"secret-123", b"secret-124"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }

    #[test]
    fn non_loopback_bind_requires_api_key() {
        assert!(bind_allowed("127.0.0.1", None));
        assert!(bind_allowed("localhost", None));
        assert!(bind_allowed("::1", None));
        assert!(!bind_allowed("0.0.0.0", None));
        assert!(!bind_allowed("0.0.0.0", Some("   ")));
        assert!(bind_allowed("0.0.0.0", Some("my-lan-key")));
        assert!(!bind_allowed("192.168.1.50", None));
        assert!(bind_allowed("192.168.1.50", Some("my-lan-key")));
    }

    #[test]
    fn secret_redaction_masks_tokens_and_pem() {
        let raw = "Authorization: Bearer abcdef1234567890 key=sk-1234567890abcdef hf_1234567890abcd AIzaSyD1234567890";
        let clean = redact_secrets(raw);
        assert!(!clean.contains("abcdef1234567890"));
        assert!(!clean.contains("sk-1234567890abcdef"));
        assert!(!clean.contains("hf_1234567890abcd"));
        assert!(!clean.contains("AIzaSyD1234567890"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn workspace_path_blocks_traversal_and_symlink_escape() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "top-secret").unwrap();

        // Normal relative file works.
        let ok = resolve_workspace_path(dir.path(), "src/main.rs").unwrap();
        assert!(ok.ends_with("src/main.rs"));

        // Traversal rejected.
        assert!(resolve_workspace_path(dir.path(), "../secret.txt").is_err());

        // Symlink escape rejected on Unix.
        #[cfg(unix)]
        {
            let link = dir.path().join("escape_link");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(resolve_workspace_path(dir.path(), "escape_link").is_err());
        }
    }

    #[test]
    fn cap_output_handles_utf8_boundaries() {
        let s = "မင်္ဂလာပါ world";
        let capped = cap_output(s, 10);
        assert!(capped.contains("[truncated"));
    }
}
