use crate::protocol::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HfModelFile {
    pub filename: String,
    pub size_bytes: Option<u64>,
}

/// Validate HuggingFace `org/repo` identifier to prevent URL injection or path traversal.
pub fn validate_repo_id(repo_id: &str) -> CoreResult<()> {
    let parts: Vec<&str> = repo_id.split('/').collect();
    if parts.len() != 2
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err(CoreError::Security(format!(
            "Invalid HuggingFace repo id: '{repo_id}'"
        )));
    }
    if !repo_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
    {
        return Err(CoreError::Security(format!(
            "Unsupported characters in HuggingFace repo id: '{repo_id}'"
        )));
    }
    Ok(())
}

/// Validate a remote filename so it cannot escape the destination directory.
pub fn validate_hf_filename(filename: &str) -> CoreResult<()> {
    if filename.is_empty()
        || filename.starts_with('/')
        || filename.contains("..")
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return Err(CoreError::Security(format!(
            "Invalid HuggingFace filename: '{filename}'"
        )));
    }
    Ok(())
}

/// List downloadable GGUF and Safetensors files from a HuggingFace repo.
pub async fn list_repo_model_files(
    api_base: &str,
    repo_id: &str,
    token: Option<&str>,
) -> CoreResult<Vec<HfModelFile>> {
    validate_repo_id(repo_id)?;
    let url = format!("{}/api/models/{repo_id}", api_base.trim_end_matches('/'));
    let client = reqwest::Client::new();
    let mut req = client.get(&url);
    if let Some(t) = token.filter(|s| !s.trim().is_empty()) {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        let msg = resp.text().await.unwrap_or_default();
        return Err(CoreError::Provider {
            status: status.as_u16(),
            message: msg,
        });
    }
    let payload: Value = resp.json().await?;
    let mut files = Vec::new();
    if let Some(siblings) = payload.get("siblings").and_then(|v| v.as_array()) {
        for item in siblings {
            if let Some(name) = item.get("rfilename").and_then(|v| v.as_str()) {
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".gguf") || lower.ends_with(".safetensors") {
                    files.push(HfModelFile {
                        filename: name.to_string(),
                        size_bytes: item.get("size").and_then(|v| v.as_u64()),
                    });
                }
            }
        }
    }
    Ok(files)
}

/// Download a file from HuggingFace with HTTP Range resume support.
pub async fn download_hf_file(
    hub_base: &str,
    repo_id: &str,
    filename: &str,
    dest_dir: &Path,
    token: Option<&str>,
) -> CoreResult<PathBuf> {
    validate_repo_id(repo_id)?;
    validate_hf_filename(filename)?;

    let out_path = dest_dir.join(filename);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).await?;
    }

    let existing_len = fs::metadata(&out_path).await.map(|m| m.len()).unwrap_or(0);
    let url = format!(
        "{}/{repo_id}/resolve/main/{filename}",
        hub_base.trim_end_matches('/')
    );

    let client = reqwest::Client::new();
    let mut req = client.get(&url);
    if let Some(t) = token.filter(|s| !s.trim().is_empty()) {
        req = req.bearer_auth(t);
    }
    if existing_len > 0 {
        req = req.header("Range", format!("bytes={existing_len}-"));
    }

    let mut resp = req.send().await?;
    let status = resp.status();
    if status.as_u16() == 416 {
        // Already fully downloaded.
        return Ok(out_path);
    }
    if !status.is_success() {
        let msg = resp.text().await.unwrap_or_default();
        return Err(CoreError::Provider {
            status: status.as_u16(),
            message: msg,
        });
    }

    let append_mode = status.as_u16() == 206 && existing_len > 0;
    let mut file = if append_mode {
        OpenOptions::new().append(true).open(&out_path).await?
    } else {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&out_path)
            .await?
    };

    while let Some(bytes) = resp.chunk().await? {
        file.write_all(&bytes).await?;
    }
    file.flush().await?;
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_hf_repo_and_filenames() {
        assert!(validate_repo_id("Qwen/Qwen2.5-Coder-7B-Instruct-GGUF").is_ok());
        assert!(validate_repo_id("../evil").is_err());
        assert!(validate_hf_filename("model-q4_k_m.gguf").is_ok());
        assert!(validate_hf_filename("../../etc/passwd").is_err());
    }
}
