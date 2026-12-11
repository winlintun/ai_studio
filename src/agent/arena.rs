//! Focused SubAgents & Git Worktree Agent Arena (v2.0 M2).
//!
//! - **SubAgents:** delegate focused subtasks with isolated transcript, role prompt,
//!   and `AgentMode` while strictly inheriting the caller's configured `ToolExecutor`
//!   and `ToolPipeline` (sandbox/policy can never be bypassed).
//! - **Agent Arena:** run multiple candidate models/providers on the same task inside
//!   isolated `git worktree` checkouts, collect side-by-side diffs, merge the winner
//!   locally (never pushes), and clean up temporary worktrees.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use super::runner::{Agent, AgentMode};
use super::tools::ToolExecutor;
use crate::harness::ToolPipeline;
use crate::provider::{LlmProvider, Message};

/// Specification for a focused SubAgent delegation.
#[derive(Debug, Clone)]
pub struct SubAgentSpec {
    pub role: String,
    pub system_prompt: String,
    pub task_prompt: String,
    pub mode: AgentMode,
    pub max_steps: usize,
    pub max_context_tokens: usize,
}

/// Result returned by a completed SubAgent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubAgentResult {
    pub role: String,
    pub ok: bool,
    pub output: String,
    pub steps_taken: usize,
}

/// Run a focused SubAgent in the foreground with isolated transcript while inheriting
/// the caller's configured `ToolExecutor` and optional `ToolPipeline`.
pub async fn run_subagent(
    provider: Arc<dyn LlmProvider>,
    executor: ToolExecutor,
    pipeline: Option<Arc<ToolPipeline>>,
    model: String,
    spec: SubAgentSpec,
) -> SubAgentResult {
    let mut agent = Agent::new(provider, executor);
    if let Some(p) = pipeline {
        agent = agent.with_pipeline(p);
    }
    agent.mode = spec.mode;
    agent.max_steps = spec.max_steps.max(1);
    agent.max_context_tokens = spec.max_context_tokens;

    let sys = format!(
        "You are a focused SubAgent (role: {}). {}{}",
        spec.role,
        spec.system_prompt,
        spec.mode.system_hint()
    );
    let messages = vec![Message::system(sys), Message::user(spec.task_prompt)];

    match agent.run(&model, &messages).await {
        Ok(outcome) => SubAgentResult {
            role: spec.role,
            ok: true,
            output: outcome.final_text,
            steps_taken: outcome.steps.len(),
        },
        Err(e) => SubAgentResult {
            role: spec.role,
            ok: false,
            output: e.to_string(),
            steps_taken: 0,
        },
    }
}

/// Spawn a focused SubAgent in the background and return its join handle.
pub fn spawn_subagent(
    provider: Arc<dyn LlmProvider>,
    executor: ToolExecutor,
    pipeline: Option<Arc<ToolPipeline>>,
    model: String,
    spec: SubAgentSpec,
) -> tokio::task::JoinHandle<SubAgentResult> {
    tokio::spawn(run_subagent(provider, executor, pipeline, model, spec))
}

/// One competing candidate in a Git Worktree Agent Arena run.
pub struct ArenaCandidate {
    pub label: String,
    pub model: String,
    pub provider: Arc<dyn LlmProvider>,
}

/// Side-by-side result for one Arena candidate inside its isolated `git worktree`.
#[derive(Debug, Clone)]
pub struct ArenaRunResult {
    pub label: String,
    pub model: String,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub ok: bool,
    pub final_text: String,
    pub changed_files: Vec<String>,
    pub diff_stat: String,
}

fn run_git_cmd(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(repo_root)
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

fn sanitize_branch_part(raw: &str) -> String {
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
        "cand".into()
    } else {
        trimmed.into()
    }
}

/// Run multiple candidate models on the same prompt inside isolated `git worktree`
/// checkouts under `worktree_base_dir`, committing each candidate's workspace edits
/// onto its own `arena/<label>-<ts>` branch so the caller can compare diffs side-by-side
/// and merge the winner.
#[allow(clippy::too_many_arguments)]
pub async fn run_worktree_arena(
    repo_root: &Path,
    worktree_base_dir: &Path,
    base_executor: &ToolExecutor,
    pipeline: Option<Arc<ToolPipeline>>,
    prompt: &str,
    max_steps: usize,
    candidates: Vec<ArenaCandidate>,
) -> Result<Vec<ArenaRunResult>, String> {
    std::fs::create_dir_all(worktree_base_dir)
        .map_err(|e| format!("failed to create arena worktree dir: {e}"))?;

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    let mut handles = Vec::with_capacity(candidates.len());

    for (idx, cand) in candidates.into_iter().enumerate() {
        let safe_label = sanitize_branch_part(&cand.label);
        let branch = format!("arena/{safe_label}-{ts}-{idx}");
        let wt_path = worktree_base_dir.join(format!("wt-{safe_label}-{ts}-{idx}"));
        let wt_str = wt_path.to_string_lossy().into_owned();

        run_git_cmd(
            repo_root,
            &["worktree", "add", "-b", &branch, &wt_str, "HEAD"],
        )?;

        let mut worker_exec = base_executor.clone();
        worker_exec.root = wt_path.clone();
        let worker_pipe = pipeline.clone();
        let task_prompt = prompt.to_string();

        let handle = tokio::spawn(async move {
            let mut agent = Agent::new(cand.provider, worker_exec);
            if let Some(p) = worker_pipe {
                agent = agent.with_pipeline(p);
            }
            agent.mode = AgentMode::Agent;
            agent.max_steps = max_steps.max(1);

            let messages = vec![
                Message::system(
                    "You are an Arena candidate working inside an isolated git worktree. \
                     Complete the requested changes cleanly using tools.",
                ),
                Message::user(task_prompt),
            ];

            let (ok, final_text) = match agent.run(&cand.model, &messages).await {
                Ok(out) => (true, out.final_text),
                Err(e) => (false, e.to_string()),
            };

            // Stage & commit candidate changes on its isolated branch (excluding .ai-studio).
            let _ = run_git_cmd(&wt_path, &["add", "-A", "--", ".", ":!.ai-studio"]);
            let status_raw = run_git_cmd(&wt_path, &["status", "--porcelain"]).unwrap_or_default();
            if !status_raw.trim().is_empty() {
                let _ = run_git_cmd(
                    &wt_path,
                    &[
                        "commit",
                        "-m",
                        &format!("arena({}): candidate patch", cand.label),
                    ],
                );
            }

            let changed_raw =
                run_git_cmd(&wt_path, &["diff", "--name-only", "HEAD~1..HEAD"]).unwrap_or_default();
            let changed_files: Vec<String> = changed_raw
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect();
            let diff_stat =
                run_git_cmd(&wt_path, &["diff", "--stat", "HEAD~1..HEAD"]).unwrap_or_default();

            (
                idx,
                ArenaRunResult {
                    label: cand.label,
                    model: cand.model,
                    branch,
                    worktree_path: wt_path,
                    ok,
                    final_text,
                    changed_files,
                    diff_stat: diff_stat.trim().to_string(),
                },
            )
        });
        handles.push(handle);
    }

    let mut results = Vec::with_capacity(handles.len());
    for h in handles {
        let pair = h
            .await
            .map_err(|e| format!("arena candidate panicked: {e}"))?;
        results.push(pair);
    }
    results.sort_by_key(|(idx, _)| *idx);
    Ok(results.into_iter().map(|(_, r)| r).collect())
}

/// Merge the chosen Arena winning branch into the current branch of `repo_root` (local only, never pushes).
pub fn merge_arena_winner(repo_root: &Path, winner_branch: &str) -> Result<String, String> {
    run_git_cmd(
        repo_root,
        &[
            "merge",
            "--no-ff",
            winner_branch,
            "-m",
            &format!("merge: arena winner {winner_branch}"),
        ],
    )
}

/// Remove a temporary Arena worktree and delete its branch cleanly.
pub fn cleanup_arena_worktree(
    repo_root: &Path,
    worktree_path: &Path,
    branch: &str,
) -> Result<(), String> {
    let wt_str = worktree_path.to_string_lossy().into_owned();
    let _ = run_git_cmd(repo_root, &["worktree", "remove", "--force", &wt_str]);
    let _ = run_git_cmd(repo_root, &["branch", "-D", branch]);
    Ok(())
}
