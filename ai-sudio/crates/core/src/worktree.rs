use crate::protocol::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub id: String,
    pub branch: String,
    pub path: PathBuf,
    pub base_branch: String,
}

fn run_git(dir: &Path, args: &[&str]) -> CoreResult<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| CoreError::Tool(format!("Failed to execute git: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Err(CoreError::Tool(format!(
            "git {} failed: {}",
            args.join(" "),
            if !stderr.is_empty() { stderr } else { stdout }
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn sanitize_id(raw: &str) -> CoreResult<String> {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(48)
        .collect();
    if clean.is_empty() {
        return Err(CoreError::Security("Invalid worktree id".into()));
    }
    Ok(clean)
}

/// Create an isolated Git worktree + branch under `<repo>/.ai-studio/worktrees/<id>`
/// so autonomous agent runs never mutate the user's primary working tree.
pub fn create_worktree(repo_root: &Path, run_id: &str) -> CoreResult<WorktreeInfo> {
    let canon = std::fs::canonicalize(repo_root)?;
    let id = sanitize_id(run_id)?;
    let base_branch = run_git(&canon, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = format!("ai-studio/run-{id}");
    let wt_root = canon.join(".ai-studio").join("worktrees");
    std::fs::create_dir_all(&wt_root)?;
    let wt_path = wt_root.join(&id);

    let wt_str = wt_path.display().to_string();
    run_git(&canon, &["worktree", "add", "-b", &branch, &wt_str, "HEAD"])?;

    Ok(WorktreeInfo {
        id,
        branch,
        path: wt_path,
        base_branch,
    })
}

/// Inspect status and unified diff inside an isolated worktree (including untracked files).
pub fn worktree_diff(wt_path: &Path) -> CoreResult<(String, String)> {
    let status = run_git(wt_path, &["status", "--short"])?;
    let diff = run_git(wt_path, &["diff", "HEAD"])?;
    Ok((status, diff))
}

/// Commit any pending changes in the isolated worktree, merge its branch into the main repo,
/// and clean up the temporary worktree.
pub fn merge_worktree(repo_root: &Path, info: &WorktreeInfo) -> CoreResult<String> {
    let canon = std::fs::canonicalize(repo_root)?;
    let status = run_git(&info.path, &["status", "--short"])?;
    if !status.trim().is_empty() {
        run_git(&info.path, &["add", "-A"])?;
        run_git(
            &info.path,
            &[
                "-c",
                "user.name=AI Studio Agent",
                "-c",
                "user.email=agent@ai-studio.local",
                "commit",
                "-m",
                &format!("ai-studio: apply autonomous run {}", info.id),
            ],
        )?;
    }

    let merge_out = run_git(
        &canon,
        &[
            "-c",
            "user.name=AI Studio Agent",
            "-c",
            "user.email=agent@ai-studio.local",
            "merge",
            "--no-ff",
            "-m",
            &format!("Merge AI Studio run {}", info.id),
            &info.branch,
        ],
    )?;

    let wt_str = info.path.display().to_string();
    let _ = run_git(&canon, &["worktree", "remove", "--force", &wt_str]);
    let _ = run_git(&canon, &["branch", "-d", &info.branch]);
    Ok(merge_out)
}

/// Discard an isolated worktree and delete its branch without touching the main working tree.
pub fn discard_worktree(repo_root: &Path, info: &WorktreeInfo) -> CoreResult<()> {
    let canon = std::fs::canonicalize(repo_root)?;
    let wt_str = info.path.display().to_string();
    let _ = run_git(&canon, &["worktree", "remove", "--force", &wt_str]);
    let _ = run_git(&canon, &["branch", "-D", &info.branch]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn worktree_isolates_edits_and_merges_cleanly() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        run_git(root, &["init"]).unwrap();
        std::fs::write(root.join("app.txt"), "v1\n").unwrap();
        run_git(root, &["add", "."]).unwrap();
        run_git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        )
        .unwrap();

        let wt = create_worktree(root, "demo1").unwrap();
        assert!(wt.path.exists());

        // Edit inside isolated worktree -> main working tree remains untouched!
        std::fs::write(wt.path.join("app.txt"), "v2 from worktree\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("app.txt")).unwrap(),
            "v1\n"
        );

        let (status, diff) = worktree_diff(&wt.path).unwrap();
        assert!(status.contains("app.txt"));
        assert!(diff.contains("+v2 from worktree"));

        // Merge into main -> main now receives the change.
        merge_worktree(root, &wt).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("app.txt")).unwrap(),
            "v2 from worktree\n"
        );
    }
}
