//! Integration tests for v2.0 M2: SubAgents & Git Worktree Agent Arena.

use std::sync::Arc;

use ai_studio_agent::agent::arena::{
    cleanup_arena_worktree, merge_arena_winner, run_subagent, run_worktree_arena, spawn_subagent,
    ArenaCandidate, SubAgentSpec,
};
use ai_studio_agent::agent::runner::AgentMode;
use ai_studio_agent::agent::sandbox::{ToolDecision, ToolPolicyMatrix};
use ai_studio_agent::agent::tools::ToolExecutor;
use ai_studio_agent::provider::{
    ChatRequest, ChatResponse, LlmProvider, ProviderError, Role, ToolCall,
};
use async_trait::async_trait;
use serde_json::json;

struct WriteOneFileProvider {
    file: String,
    content: String,
}

#[async_trait]
impl LlmProvider for WriteOneFileProvider {
    fn name(&self) -> &str {
        "arena-writer-mock"
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let already_wrote = req.messages.iter().any(|m| m.role == Role::Tool);
        if !already_wrote {
            return Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: format!("call_{}", self.file),
                    name: "write_file".into(),
                    arguments: json!({"path": self.file, "content": self.content}),
                }],
            });
        }
        Ok(ChatResponse::text(format!("wrote {}", self.file)))
    }
}

#[tokio::test]
async fn subagent_runs_foreground_and_background_and_obeys_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut exe = ToolExecutor::new(dir.path());
    exe.tool_policy = ToolPolicyMatrix {
        write_file: ToolDecision::Deny,
        ..ToolPolicyMatrix::default()
    };

    let provider: Arc<dyn LlmProvider> = Arc::new(WriteOneFileProvider {
        file: "blocked.txt".into(),
        content: "nope".into(),
    });

    let spec = SubAgentSpec {
        role: "investigator".into(),
        system_prompt: "Inspect code safely.".into(),
        task_prompt: "try writing".into(),
        mode: AgentMode::Agent,
        max_steps: 4,
        max_context_tokens: 4096,
    };

    let fg = run_subagent(
        provider.clone(),
        exe.clone(),
        None,
        "m".into(),
        spec.clone(),
    )
    .await;
    assert!(fg.ok);
    assert!(
        !dir.path().join("blocked.txt").exists(),
        "SubAgent must inherit ToolPolicyMatrix"
    );

    let bg = spawn_subagent(provider, exe, None, "m".into(), spec)
        .await
        .unwrap();
    assert!(bg.ok);
    assert_eq!(bg.role, "investigator");
}

#[tokio::test]
async fn worktree_arena_runs_isolated_candidates_and_merges_winner() {
    let repo = tempfile::tempdir().unwrap();
    let wt_base = tempfile::tempdir().unwrap();

    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    git(&["init"]);
    git(&["config", "user.email", "arena@example.com"]);
    git(&["config", "user.name", "Arena"]);
    std::fs::write(repo.path().join("README.md"), "# Base\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "base commit"]);

    let base_exec = ToolExecutor::new(repo.path());
    let candidates = vec![
        ArenaCandidate {
            label: "model-a".into(),
            model: "qwen-7b".into(),
            provider: Arc::new(WriteOneFileProvider {
                file: "solution.txt".into(),
                content: "solution from A\n".into(),
            }),
        },
        ArenaCandidate {
            label: "model-b".into(),
            model: "llama-8b".into(),
            provider: Arc::new(WriteOneFileProvider {
                file: "solution.txt".into(),
                content: "solution from B\n".into(),
            }),
        },
    ];

    let results = run_worktree_arena(
        repo.path(),
        wt_base.path(),
        &base_exec,
        None,
        "Write solution.txt",
        4,
        candidates,
    )
    .await
    .expect("arena run ok");

    assert_eq!(results.len(), 2);
    assert!(results[0].ok && results[1].ok);
    assert!(results[0]
        .changed_files
        .contains(&"solution.txt".to_string()));
    assert!(results[1]
        .changed_files
        .contains(&"solution.txt".to_string()));
    // Main repo is still clean before merging winner
    assert!(!repo.path().join("solution.txt").exists());

    // Pick candidate B as winner and merge locally
    merge_arena_winner(repo.path(), &results[1].branch).expect("merge winner ok");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("solution.txt")).unwrap(),
        "solution from B\n"
    );

    // Clean up both temporary worktrees
    for r in &results {
        cleanup_arena_worktree(repo.path(), &r.worktree_path, &r.branch).unwrap();
    }
}
