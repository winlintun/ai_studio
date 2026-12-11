use crate::agent::{AgentRunner, PolicyApprovalHook};
use crate::config::{ApprovalMode, SandboxMode};
use crate::hooks::collect_workspace_diagnostics;
use crate::protocol::{AgentEvent, CoreResult, Message};
use crate::provider::LlmProvider;
use crate::security::write_atomic_0600;
use crate::session::SessionStore;
use crate::tools::{shell, ToolExecutor};
use crate::worktree::{create_worktree, worktree_diff, WorktreeInfo};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalPhase {
    Planning,
    Executing,
    Verifying,
    Repairing,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionChecklist {
    pub verifier_passed: bool,
    pub has_diff: bool,
    pub user_approved: bool,
    pub ready_to_merge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalRun {
    pub id: String,
    pub goal: String,
    pub verifier_command: String,
    pub max_attempts: usize,
    pub current_attempt: usize,
    pub phase: GoalPhase,
    pub session_id: String,
    pub workspace_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeInfo>,
    pub attempts: Vec<GoalAttempt>,
    pub checklist: CompletionChecklist,
    pub final_report: String,
    pub updated_at_ms: u64,
}

/// Atomic 0600 persistence store for resumable Goal lifecycle runs.
#[derive(Debug, Clone)]
pub struct GoalRunStore {
    path: PathBuf,
}

impl GoalRunStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_all(&self) -> CoreResult<Vec<GoalRun>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn get(&self, id: &str) -> CoreResult<Option<GoalRun>> {
        Ok(self.load_all()?.into_iter().find(|r| r.id == id))
    }

    pub fn upsert(&self, run: &GoalRun) -> CoreResult<()> {
        let mut all = self.load_all()?;
        if let Some(pos) = all.iter().position(|r| r.id == run.id) {
            all[pos] = run.clone();
        } else {
            all.insert(0, run.clone());
        }
        let encoded = serde_json::to_string_pretty(&all)?;
        write_atomic_0600(&self.path, encoded.as_bytes())
    }

    pub fn approve(&self, id: &str) -> CoreResult<Option<GoalRun>> {
        let Some(mut run) = self.get(id)? else {
            return Ok(None);
        };
        run.checklist.user_approved = true;
        run.checklist.ready_to_merge = run.checklist.verifier_passed && run.checklist.user_approved;
        run.updated_at_ms = Message::now_ms();
        self.upsert(&run)?;
        Ok(Some(run))
    }
}

/// Execute or resume a persisted `GoalRun` through:
/// Goal -> Plan -> Code Changes -> Diagnostics & Verifier -> Repair (within budget) -> Report.
/// Supports pausing via `pause_flag`, isolated Git Worktree execution, and state persistence after every step.
#[allow(clippy::too_many_arguments)]
pub async fn execute_goal_run(
    provider: Arc<dyn LlmProvider>,
    model: String,
    sandbox_mode: SandboxMode,
    session_store: &SessionStore,
    run_store: &GoalRunStore,
    mut run: GoalRun,
    use_worktree: bool,
    pause_flag: Option<Arc<AtomicBool>>,
) -> CoreResult<GoalRun> {
    if use_worktree && run.worktree.is_none() {
        if let Ok(wt) = create_worktree(&run.workspace_dir, &run.id) {
            run.worktree = Some(wt);
            run.updated_at_ms = Message::now_ms();
            run_store.upsert(&run)?;
        }
    }

    let exec_dir = run
        .worktree
        .as_ref()
        .map(|w| w.path.clone())
        .unwrap_or_else(|| run.workspace_dir.clone());

    let start_attempt = run.current_attempt + 1;
    let max_attempts = run.max_attempts.max(1);

    for attempt in start_attempt..=max_attempts {
        if pause_flag
            .as_ref()
            .map(|f| f.load(Ordering::SeqCst))
            .unwrap_or(false)
        {
            run.phase = GoalPhase::Paused;
            run.updated_at_ms = Message::now_ms();
            run_store.upsert(&run)?;
            return Ok(run);
        }

        run.phase = if attempt == 1 {
            GoalPhase::Planning
        } else {
            GoalPhase::Repairing
        };
        run.current_attempt = attempt;
        run.updated_at_ms = Message::now_ms();
        run_store.upsert(&run)?;

        let prompt = if attempt == 1 {
            format!(
                "Goal: {}\nFirst produce a concise plan, then apply minimal targeted code changes.\n\
                 Verification command that must exit 0: `{}`",
                run.goal, run.verifier_command
            )
        } else {
            let prev = run
                .attempts
                .last()
                .map(|a| a.verifier_output.as_str())
                .unwrap_or("");
            format!(
                "Attempt {attempt}/{max_attempts}: Verification `{}` failed.\n\
                 Fix the root cause using these diagnostics/output:\n{prev}",
                run.verifier_command
            )
        };

        run.phase = GoalPhase::Executing;
        run_store.upsert(&run)?;

        let runner = AgentRunner {
            provider: provider.clone(),
            model: model.clone(),
            executor: ToolExecutor::new(&exec_dir, sandbox_mode, 64 * 1024, 60),
            approval_mode: ApprovalMode::Yolo,
            max_turns: 8,
            system_prompt: AgentRunner::default_system_prompt(&exec_dir),
        };
        let (tx, _rx) = mpsc::channel::<AgentEvent>(64);
        let hook = Arc::new(PolicyApprovalHook { allow_all: true });
        let summary = runner
            .run_turn(session_store, &run.session_id, &prompt, hook, tx)
            .await?;

        run.phase = GoalPhase::Verifying;
        run_store.upsert(&run)?;

        let verify = shell::execute_command(
            &exec_dir,
            &run.verifier_command,
            sandbox_mode,
            60,
            32 * 1024,
        )
        .await?;

        let mut combined_output = verify.output.clone();
        if verify.exit_code != 0 {
            if let Ok(Some(diag)) = collect_workspace_diagnostics(&exec_dir, sandbox_mode).await {
                combined_output.push_str("\n\n");
                combined_output.push_str(&diag);
            }
        }

        let passed = verify.exit_code == 0 && !verify.timed_out;
        run.attempts.push(GoalAttempt {
            attempt,
            verifier_exit_code: verify.exit_code,
            verifier_output: combined_output,
            agent_summary: summary,
        });

        let has_diff = worktree_diff(&exec_dir)
            .map(|(st, df)| !st.trim().is_empty() || !df.trim().is_empty())
            .unwrap_or(false);

        run.checklist.verifier_passed = passed;
        run.checklist.has_diff = has_diff;
        run.checklist.ready_to_merge = passed && run.checklist.user_approved;

        if passed {
            run.phase = GoalPhase::Completed;
            run.final_report = format!(
                "Goal passed verifier `{}` on attempt {attempt}/{max_attempts} (has_diff={has_diff}).",
                run.verifier_command
            );
            run.updated_at_ms = Message::now_ms();
            run_store.upsert(&run)?;
            return Ok(run);
        }

        if pause_flag
            .as_ref()
            .map(|f| f.load(Ordering::SeqCst))
            .unwrap_or(false)
        {
            run.phase = GoalPhase::Paused;
            run.updated_at_ms = Message::now_ms();
            run_store.upsert(&run)?;
            return Ok(run);
        }

        run.updated_at_ms = Message::now_ms();
        run_store.upsert(&run)?;
    }

    run.phase = GoalPhase::Failed;
    run.final_report = format!(
        "Goal exhausted budget ({max_attempts} attempts) without passing `{}`.",
        run.verifier_command
    );
    run.updated_at_ms = Message::now_ms();
    run_store.upsert(&run)?;
    Ok(run)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalAttempt {
    pub attempt: usize,
    pub verifier_exit_code: i32,
    pub verifier_output: String,
    pub agent_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalReport {
    pub passed: bool,
    pub attempts: Vec<GoalAttempt>,
}

/// Verifiable `/goal` loop: runs the agent and verifies with an independent command (e.g. `cargo test`)
/// until checks pass or `max_attempts` is reached.
#[allow(clippy::too_many_arguments)]
pub async fn run_verifiable_goal(
    provider: Arc<dyn LlmProvider>,
    model: String,
    workspace_dir: PathBuf,
    sandbox_mode: SandboxMode,
    session_store: &SessionStore,
    goal_prompt: &str,
    verifier_command: &str,
    max_attempts: usize,
) -> CoreResult<GoalReport> {
    let mut attempts = Vec::new();
    let session_id = SessionStore::new_session_id();
    let mut next_prompt =
        format!("Goal: {goal_prompt}\nVerification command that must exit 0: `{verifier_command}`");

    for attempt in 1..=max_attempts.max(1) {
        let runner = AgentRunner {
            provider: provider.clone(),
            model: model.clone(),
            executor: ToolExecutor::new(&workspace_dir, sandbox_mode, 64 * 1024, 60),
            approval_mode: ApprovalMode::Yolo,
            max_turns: 8,
            system_prompt: AgentRunner::default_system_prompt(&workspace_dir),
        };
        let (tx, _rx) = mpsc::channel::<AgentEvent>(64);
        let hook = Arc::new(PolicyApprovalHook { allow_all: true });
        let summary = runner
            .run_turn(session_store, &session_id, &next_prompt, hook, tx)
            .await?;

        let verify = shell::execute_command(
            &workspace_dir,
            verifier_command,
            sandbox_mode,
            60,
            32 * 1024,
        )
        .await?;

        let passed = verify.exit_code == 0 && !verify.timed_out;
        attempts.push(GoalAttempt {
            attempt,
            verifier_exit_code: verify.exit_code,
            verifier_output: verify.output.clone(),
            agent_summary: summary,
        });
        if passed {
            return Ok(GoalReport {
                passed: true,
                attempts,
            });
        }
        next_prompt = format!(
            "Verification command `{verifier_command}` failed (exit {}). Fix the issues:\n{}",
            verify.exit_code, verify.output
        );
    }

    Ok(GoalReport {
        passed: false,
        attempts,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgeWorkerResult {
    pub worker: String,
    pub prompt: String,
    pub ok: bool,
    pub output: String,
}

/// Forge / SubAgents parallel worker runner: executes independent read-only/coding subtasks concurrently.
pub async fn run_forge_workers(
    provider: Arc<dyn LlmProvider>,
    model: String,
    workspace_dir: PathBuf,
    sandbox_mode: SandboxMode,
    session_store: Arc<SessionStore>,
    tasks: Vec<(String, String)>,
    approval_mode: ApprovalMode,
) -> Vec<ForgeWorkerResult> {
    let mut handles = Vec::new();
    for (worker_name, prompt) in tasks {
        let prov = provider.clone();
        let mdl = model.clone();
        let ws = workspace_dir.clone();
        let store = session_store.clone();
        handles.push(tokio::spawn(async move {
            let runner = AgentRunner {
                provider: prov,
                model: mdl,
                executor: ToolExecutor::new(&ws, sandbox_mode, 64 * 1024, 60),
                approval_mode,
                max_turns: 6,
                system_prompt: format!(
                    "You are SubAgent '{worker_name}' working in '{}'. Be concise and thorough.",
                    ws.display()
                ),
            };
            let (tx, _rx) = mpsc::channel::<AgentEvent>(64);
            let hook = Arc::new(PolicyApprovalHook {
                allow_all: approval_mode == ApprovalMode::Yolo,
            });
            let sid = format!(
                "{}-{}",
                SessionStore::new_session_id(),
                worker_name.replace(' ', "_")
            );
            match runner.run_turn(&store, &sid, &prompt, hook, tx).await {
                Ok(output) => ForgeWorkerResult {
                    worker: worker_name,
                    prompt,
                    ok: true,
                    output,
                },
                Err(e) => ForgeWorkerResult {
                    worker: worker_name,
                    prompt,
                    ok: false,
                    output: e.to_string(),
                },
            }
        }));
    }

    let mut results = Vec::new();
    for h in handles {
        if let Ok(r) = h.await {
            results.push(r);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Message, ProviderChunk, ToolDefinition};
    use crate::provider::ModelInfo;
    use async_trait::async_trait;
    use tempfile::tempdir;

    struct EchoProvider;

    #[async_trait]
    impl LlmProvider for EchoProvider {
        fn provider_name(&self) -> &'static str {
            "echo"
        }
        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Ok(vec![])
        }
        async fn chat_stream(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolDefinition],
            tx: mpsc::Sender<ProviderChunk>,
        ) -> CoreResult<()> {
            let last = messages.last().map(|m| m.content.as_str()).unwrap_or("");
            let _ = tx
                .send(ProviderChunk::TextDelta {
                    text: format!("Done: {last}"),
                })
                .await;
            let _ = tx.send(ProviderChunk::Done).await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn verifiable_goal_and_forge_workers_complete() {
        let ws = tempdir().unwrap();
        let store = Arc::new(SessionStore::new(ws.path().join("sessions")).unwrap());
        let prov: Arc<dyn LlmProvider> = Arc::new(EchoProvider);

        let report = run_verifiable_goal(
            prov.clone(),
            "mock".into(),
            ws.path().to_path_buf(),
            SandboxMode::Host,
            &store,
            "verify echo",
            "echo ok",
            2,
        )
        .await
        .unwrap();
        assert!(report.passed);
        assert_eq!(report.attempts.len(), 1);

        let workers = run_forge_workers(
            prov,
            "mock".into(),
            ws.path().to_path_buf(),
            SandboxMode::Host,
            store,
            vec![
                ("reviewer".into(), "Review code".into()),
                ("tester".into(), "Check tests".into()),
            ],
            ApprovalMode::Plan,
        )
        .await;
        assert_eq!(workers.len(), 2);
        assert!(workers.iter().all(|w| w.ok));
    }

    #[tokio::test]
    async fn goal_run_supports_pause_resume_and_user_approval() {
        let ws = tempdir().unwrap();
        let store = SessionStore::new(ws.path().join("sessions")).unwrap();
        let run_store = GoalRunStore::new(ws.path().join("goal_runs.json"));
        let prov: Arc<dyn LlmProvider> = Arc::new(EchoProvider);

        let initial = GoalRun {
            id: "goal-demo-1".into(),
            goal: "Run verifier".into(),
            verifier_command: "echo verified".into(),
            max_attempts: 3,
            current_attempt: 0,
            phase: GoalPhase::Planning,
            session_id: "sess-goal-1".into(),
            workspace_dir: ws.path().to_path_buf(),
            worktree: None,
            attempts: Vec::new(),
            checklist: CompletionChecklist {
                verifier_passed: false,
                has_diff: false,
                user_approved: false,
                ready_to_merge: false,
            },
            final_report: String::new(),
            updated_at_ms: Message::now_ms(),
        };

        // 1. Pause before first attempt -> persists Paused state.
        let paused = execute_goal_run(
            prov.clone(),
            "mock".into(),
            SandboxMode::Host,
            &store,
            &run_store,
            initial,
            false,
            Some(Arc::new(AtomicBool::new(true))),
        )
        .await
        .unwrap();
        assert_eq!(paused.phase, GoalPhase::Paused);
        assert_eq!(
            run_store.get("goal-demo-1").unwrap().unwrap().phase,
            GoalPhase::Paused
        );

        // 2. Resume from persisted Paused state -> passes verifier.
        let resumed = execute_goal_run(
            prov,
            "mock".into(),
            SandboxMode::Host,
            &store,
            &run_store,
            paused,
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(resumed.phase, GoalPhase::Completed);
        assert!(resumed.checklist.verifier_passed);
        assert!(!resumed.checklist.ready_to_merge);

        // 3. User approval completes measurable checklist.
        let approved = run_store.approve("goal-demo-1").unwrap().unwrap();
        assert!(approved.checklist.user_approved);
        assert!(approved.checklist.ready_to_merge);
    }
}
