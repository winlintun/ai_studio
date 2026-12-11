use crate::config::SandboxMode;
use crate::protocol::CoreResult;
use crate::tools::shell;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookConfig {
    #[serde(default)]
    pub pre_tool: Vec<HookRule>,
    #[serde(default)]
    pub post_tool: Vec<HookRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookRule {
    /// Tool name filter (e.g. `"write_file"`, `"edit_file"`, `"execute"`, or `"*"`).
    pub tool: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSkill {
    pub name: String,
    pub content: String,
}

impl HookConfig {
    pub fn load_from_workspace(workspace: &Path) -> Self {
        let path = workspace.join(".ai-studio").join("hooks.json");
        if !path.exists() {
            return Self::default();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub async fn run_pre_hooks(
        &self,
        workspace: &Path,
        tool_name: &str,
        sandbox: SandboxMode,
    ) -> Result<(), String> {
        for rule in &self.pre_tool {
            if rule.tool == "*" || rule.tool == tool_name {
                let res = shell::execute_command(workspace, &rule.command, sandbox, 15, 8 * 1024)
                    .await
                    .map_err(|e| format!("pre_tool hook error: {e}"))?;
                if res.exit_code != 0 || res.timed_out {
                    return Err(format!(
                        "Blocked by pre_tool hook '{}' (exit {}): {}",
                        rule.command, res.exit_code, res.output
                    ));
                }
            }
        }
        Ok(())
    }

    pub async fn run_post_hooks(
        &self,
        workspace: &Path,
        tool_name: &str,
        sandbox: SandboxMode,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        for rule in &self.post_tool {
            if rule.tool == "*" || rule.tool == tool_name {
                if let Ok(res) =
                    shell::execute_command(workspace, &rule.command, sandbox, 15, 8 * 1024).await
                {
                    if !res.output.trim().is_empty() || res.exit_code != 0 {
                        notes.push(format!(
                            "[post_tool hook '{}' exit={}]: {}",
                            rule.command,
                            res.exit_code,
                            res.output.trim()
                        ));
                    }
                }
            }
        }
        notes
    }
}

/// Load project-specific slash skills from `.ai-studio/skills/*.md`.
pub fn load_project_skills(workspace: &Path) -> Vec<ProjectSkill> {
    let dir = workspace.join(".ai-studio").join("skills");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Ok(content) = fs::read_to_string(&path) {
            skills.push(ProjectSkill {
                name: stem.to_string(),
                content,
            });
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Collect lightweight compiler / LSP-style diagnostics for the workspace to feed back to the agent.
pub async fn collect_workspace_diagnostics(
    workspace: &Path,
    sandbox: SandboxMode,
) -> CoreResult<Option<String>> {
    if workspace.join("Cargo.toml").exists() {
        let res = shell::execute_command(
            workspace,
            "cargo check --message-format=short",
            sandbox,
            45,
            16 * 1024,
        )
        .await?;
        if res.exit_code != 0 {
            return Ok(Some(format!("Rust compiler diagnostics:\n{}", res.output)));
        }
        return Ok(None);
    }
    if workspace.join("tsconfig.json").exists() && workspace.join("node_modules").exists() {
        let res = shell::execute_command(
            workspace,
            "npx --no-install tsc --noEmit",
            sandbox,
            30,
            16 * 1024,
        )
        .await?;
        if res.exit_code != 0 {
            return Ok(Some(format!("TypeScript diagnostics:\n{}", res.output)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn hooks_block_and_run_and_skills_load() {
        let dir = tempdir().unwrap();
        let ai_dir = dir.path().join(".ai-studio");
        fs::create_dir_all(ai_dir.join("skills")).unwrap();
        fs::write(
            ai_dir.join("skills/review.md"),
            "Always check error handling.",
        )
        .unwrap();
        fs::write(
            ai_dir.join("hooks.json"),
            r#"{
              "pre_tool": [{"tool": "execute", "command": "exit 1"}],
              "post_tool": [{"tool": "write_file", "command": "echo post-ok"}]
            }"#,
        )
        .unwrap();

        let skills = load_project_skills(dir.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "review");

        let hooks = HookConfig::load_from_workspace(dir.path());
        assert!(hooks
            .run_pre_hooks(dir.path(), "execute", SandboxMode::Host)
            .await
            .is_err());
        assert!(hooks
            .run_pre_hooks(dir.path(), "write_file", SandboxMode::Host)
            .await
            .is_ok());
        let post = hooks
            .run_post_hooks(dir.path(), "write_file", SandboxMode::Host)
            .await;
        assert!(post.iter().any(|s| s.contains("post-ok")));
    }
}
