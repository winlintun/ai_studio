pub mod fs;
pub mod recovery;
pub mod shell;

use crate::config::{ApprovalMode, SandboxMode};
use crate::protocol::{CoreResult, DiffPreview, ToolCall, ToolDefinition};
use crate::tools::recovery::RecoveryStore;
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRisk {
    ReadOnly,
    FileMutation,
    ShellExecution,
}

impl ToolRisk {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::FileMutation => "file_mutation",
            Self::ShellExecution => "shell_execution",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolExecutionOutcome {
    pub ok: bool,
    pub output: String,
    pub diff: Option<DiffPreview>,
}

#[derive(Debug, Clone)]
pub struct ToolExecutor {
    pub workspace_dir: PathBuf,
    pub sandbox_mode: SandboxMode,
    pub max_output_bytes: usize,
    pub command_timeout_secs: u64,
    pub recovery: RecoveryStore,
}

impl ToolExecutor {
    pub fn new(
        workspace_dir: impl Into<PathBuf>,
        sandbox_mode: SandboxMode,
        max_output_bytes: usize,
        command_timeout_secs: u64,
    ) -> Self {
        Self {
            workspace_dir: workspace_dir.into(),
            sandbox_mode,
            max_output_bytes,
            command_timeout_secs,
            recovery: RecoveryStore::new(),
        }
    }

    pub fn with_recovery(mut self, recovery: RecoveryStore) -> Self {
        self.recovery = recovery;
        self
    }

    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    pub fn definitions() -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "read_file".into(),
                description: "Read a file inside the workspace with optional line range.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative path inside workspace" },
                        "start_line": { "type": "integer" },
                        "end_line": { "type": "integer" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "write_file".into(),
                description: "Create or overwrite a file inside the workspace.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }),
            },
            ToolDefinition {
                name: "edit_file".into(),
                description: "Replace an exact snippet in a workspace file.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "target": { "type": "string" },
                        "replacement": { "type": "string" }
                    },
                    "required": ["path", "target", "replacement"]
                }),
            },
            ToolDefinition {
                name: "list_dir".into(),
                description: "List files and subdirectories in a workspace directory.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative directory path (default '.')" }
                    }
                }),
            },
            ToolDefinition {
                name: "search_files".into(),
                description: "Search for a text pattern across workspace files.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" }
                    },
                    "required": ["query"]
                }),
            },
            ToolDefinition {
                name: "execute".into(),
                description: "Run a shell command inside the workspace sandbox.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" }
                    },
                    "required": ["command"]
                }),
            },
        ]
    }

    pub fn classify_risk(tool_name: &str) -> ToolRisk {
        match tool_name {
            "read_file" | "list_dir" | "search_files" => ToolRisk::ReadOnly,
            "write_file" | "edit_file" => ToolRisk::FileMutation,
            "execute" => ToolRisk::ShellExecution,
            _ => ToolRisk::ShellExecution,
        }
    }

    pub fn requires_approval(mode: ApprovalMode, risk: ToolRisk) -> bool {
        match (mode, risk) {
            (_, ToolRisk::ReadOnly) => false,
            (ApprovalMode::Yolo, _) => false,
            (ApprovalMode::AutoEdit, ToolRisk::FileMutation) => false,
            (ApprovalMode::AutoEdit, ToolRisk::ShellExecution) => true,
            (ApprovalMode::Ask, _) => true,
            (ApprovalMode::Plan, _) => false, // Plan mode blocks mutations directly.
        }
    }

    pub fn preview_diff(&self, call: &ToolCall) -> Option<DiffPreview> {
        match call.name.as_str() {
            "write_file" => {
                let path = call.arguments.get("path")?.as_str()?;
                let content = call.arguments.get("content")?.as_str()?;
                fs::preview_write_file(&self.workspace_dir, path, content).ok()
            }
            "edit_file" => {
                let path = call.arguments.get("path")?.as_str()?;
                let target = call.arguments.get("target")?.as_str()?;
                let replacement = call.arguments.get("replacement")?.as_str()?;
                fs::preview_edit_file(&self.workspace_dir, path, target, replacement).ok()
            }
            _ => None,
        }
    }

    pub async fn execute(&self, call: &ToolCall) -> CoreResult<ToolExecutionOutcome> {
        match call.name.as_str() {
            "read_file" => {
                let path = call
                    .arguments
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let start = call
                    .arguments
                    .get("start_line")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let end = call
                    .arguments
                    .get("end_line")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                match fs::read_workspace_file(
                    &self.workspace_dir,
                    path,
                    start,
                    end,
                    self.max_output_bytes,
                ) {
                    Ok(content) => Ok(ToolExecutionOutcome {
                        ok: true,
                        output: content,
                        diff: None,
                    }),
                    Err(e) => Ok(ToolExecutionOutcome {
                        ok: false,
                        output: format!("read_file error: {e}"),
                        diff: None,
                    }),
                }
            }
            "write_file" => {
                let path = call
                    .arguments
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let content = call
                    .arguments
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let _ = self.recovery.capture(&self.workspace_dir, path);
                match fs::write_workspace_file(&self.workspace_dir, path, content) {
                    Ok(diff) => Ok(ToolExecutionOutcome {
                        ok: true,
                        output: format!(
                            "Wrote '{path}' (+{} / -{} lines).",
                            diff.additions, diff.deletions
                        ),
                        diff: Some(diff),
                    }),
                    Err(e) => Ok(ToolExecutionOutcome {
                        ok: false,
                        output: format!("write_file error: {e}"),
                        diff: None,
                    }),
                }
            }
            "edit_file" => {
                let path = call
                    .arguments
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let target = call
                    .arguments
                    .get("target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let replacement = call
                    .arguments
                    .get("replacement")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let _ = self.recovery.capture(&self.workspace_dir, path);
                match fs::edit_workspace_file(&self.workspace_dir, path, target, replacement) {
                    Ok(diff) => Ok(ToolExecutionOutcome {
                        ok: true,
                        output: format!(
                            "Edited '{path}' (+{} / -{} lines).",
                            diff.additions, diff.deletions
                        ),
                        diff: Some(diff),
                    }),
                    Err(e) => Ok(ToolExecutionOutcome {
                        ok: false,
                        output: format!("edit_file error: {e}"),
                        diff: None,
                    }),
                }
            }
            "list_dir" => {
                let path = call
                    .arguments
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".");
                match fs::list_workspace_dir(&self.workspace_dir, path, 200) {
                    Ok(items) => Ok(ToolExecutionOutcome {
                        ok: true,
                        output: items.join("\n"),
                        diff: None,
                    }),
                    Err(e) => Ok(ToolExecutionOutcome {
                        ok: false,
                        output: format!("list_dir error: {e}"),
                        diff: None,
                    }),
                }
            }
            "search_files" => {
                let query = call
                    .arguments
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match fs::search_workspace_files(
                    &self.workspace_dir,
                    query,
                    80,
                    self.max_output_bytes,
                ) {
                    Ok(matches) => Ok(ToolExecutionOutcome {
                        ok: true,
                        output: matches,
                        diff: None,
                    }),
                    Err(e) => Ok(ToolExecutionOutcome {
                        ok: false,
                        output: format!("search_files error: {e}"),
                        diff: None,
                    }),
                }
            }
            "execute" => {
                let command = call
                    .arguments
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match shell::execute_command(
                    &self.workspace_dir,
                    command,
                    self.sandbox_mode,
                    self.command_timeout_secs,
                    self.max_output_bytes,
                )
                .await
                {
                    Ok(res) => Ok(ToolExecutionOutcome {
                        ok: res.exit_code == 0 && !res.timed_out,
                        output: format!("exit_code={}\n{}", res.exit_code, res.output),
                        diff: None,
                    }),
                    Err(e) => Ok(ToolExecutionOutcome {
                        ok: false,
                        output: format!("execute error: {e}"),
                        diff: None,
                    }),
                }
            }
            other => Ok(ToolExecutionOutcome {
                ok: false,
                output: format!("Unknown tool: '{other}'"),
                diff: None,
            }),
        }
    }
}
