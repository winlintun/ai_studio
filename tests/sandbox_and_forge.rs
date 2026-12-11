use std::path::Path;
use std::sync::Arc;

use ai_studio_agent::agent::automation::{run_forge_parallel, AutomationStore, ForgeTask};
use ai_studio_agent::agent::runner::AgentMode;
use ai_studio_agent::agent::sandbox::{
    build_exec_command, ExecutionEnv, ToolDecision, ToolPolicyMatrix,
};
use ai_studio_agent::agent::tools::ToolExecutor;
use ai_studio_agent::provider::{ChatRequest, ChatResponse, LlmProvider, ProviderError};
use async_trait::async_trait;
use serde_json::json;

struct EchoProvider;

#[async_trait]
impl LlmProvider for EchoProvider {
    fn name(&self) -> &'static str {
        "echo-mock"
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let last = req
            .messages
            .last()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        Ok(ChatResponse {
            content: format!("done: {last}"),
            tool_calls: Vec::new(),
        })
    }
}

#[test]
fn sandbox_spec_builds_host_bwrap_and_docker_commands() {
    let cwd = Path::new("/tmp/ws");

    let (prog, args) =
        build_exec_command(ExecutionEnv::Host, cwd, "debian:bookworm-slim", "ls -la");
    assert_eq!(prog, "sh");
    assert_eq!(args, vec!["-c", "ls -la"]);

    let (prog, args) = build_exec_command(
        ExecutionEnv::Bubblewrap,
        cwd,
        "debian:bookworm-slim",
        "ls -la",
    );
    assert_eq!(prog, "bwrap");
    assert!(args.contains(&"--unshare-net".to_string()));
    assert!(args.contains(&"--unshare-pid".to_string()));
    assert!(args.contains(&"--die-with-parent".to_string()));
    assert!(args.contains(&"/workspace".to_string()));
    assert_eq!(args.last().map(String::as_str), Some("ls -la"));

    let (prog, args) = build_exec_command(ExecutionEnv::Docker, cwd, "alpine:3.20", "echo hi");
    assert_eq!(prog, "docker");
    assert!(args.contains(&"--network=none".to_string()));
    assert!(args.contains(&"--read-only".to_string()));
    assert!(args.contains(&"--cap-drop=ALL".to_string()));
    assert!(args.contains(&"--security-opt=no-new-privileges".to_string()));
    assert!(args.contains(&"--memory=2g".to_string()));
    assert!(args.contains(&"--pids-limit=64".to_string()));
    assert!(args.contains(&"--mount".to_string()));
    #[cfg(unix)]
    assert!(args.contains(&"--user".to_string()));
    assert!(args.contains(&"alpine:3.20".to_string()));
    assert_eq!(args.last().map(String::as_str), Some("echo hi"));
}

#[tokio::test]
async fn tool_policy_matrix_blocks_denied_tools_and_network_commands() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello").unwrap();

    let mut exe = ToolExecutor::new(dir.path());
    exe.tool_policy = ToolPolicyMatrix {
        write_file: ToolDecision::Deny,
        deny_network_commands: true,
        ..ToolPolicyMatrix::default()
    };

    // read_file still allowed
    let read = exe
        .execute("read_file", &json!({"path": "a.txt"}))
        .await
        .unwrap();
    assert_eq!(read, "hello");

    // write_file denied by policy
    let err = exe
        .execute("write_file", &json!({"path": "b.txt", "content": "x"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("policy"), "got: {err}");

    // network command denied by policy (including full path `/usr/bin/curl`, R5-S5)
    let net_err = exe
        .execute("execute", &json!({"command": "curl https://example.com"}))
        .await
        .unwrap_err();
    assert!(net_err.to_string().contains("network"), "got: {net_err}");

    let path_err = exe
        .execute(
            "execute",
            &json!({"command": "/usr/bin/curl https://example.com"}),
        )
        .await
        .unwrap_err();
    assert!(path_err.to_string().contains("network"), "got: {path_err}");
}

#[test]
fn automation_store_roundtrip_add_toggle_remove() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automations.json");

    let mut store = AutomationStore::default();
    let rule = store.add_rule("Nightly audit", "Run cargo clippy and report warnings", 60);
    assert!(rule.enabled);
    store.toggle_rule(&rule.id);
    store.save(&path).unwrap();

    let loaded = AutomationStore::load(&path).unwrap();
    assert_eq!(loaded.rules.len(), 1);
    assert!(!loaded.rules[0].enabled);

    let mut loaded = loaded;
    loaded.remove_rule(&rule.id);
    assert!(loaded.rules.is_empty());
}

#[tokio::test]
async fn forge_runs_parallel_workers_and_preserves_order() {
    let dir = tempfile::tempdir().unwrap();
    let provider: Arc<dyn LlmProvider> = Arc::new(EchoProvider);
    let tasks = vec![
        ForgeTask {
            title: "worker-1".into(),
            prompt: "task one".into(),
        },
        ForgeTask {
            title: "worker-2".into(),
            prompt: "task two".into(),
        },
        ForgeTask {
            title: "worker-3".into(),
            prompt: "task three".into(),
        },
    ];

    let results = run_forge_parallel(
        provider,
        ai_studio_agent::agent::tools::ToolExecutor::new(dir.path().to_path_buf()),
        None,
        "mock-model".into(),
        AgentMode::Ask,
        4,
        4096,
        tasks,
        2,
    )
    .await;

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].title, "worker-1");
    assert!(results[0].ok && results[0].output.contains("task one"));
    assert_eq!(results[1].title, "worker-2");
    assert!(results[1].ok && results[1].output.contains("task two"));
    assert_eq!(results[2].title, "worker-3");
    assert!(results[2].ok && results[2].output.contains("task three"));
}

struct WriteAttemptProvider;

#[async_trait]
impl LlmProvider for WriteAttemptProvider {
    fn name(&self) -> &str {
        "write-attempt-mock"
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let has_tool_result = req
            .messages
            .iter()
            .any(|m| m.role == ai_studio_agent::provider::Role::Tool);
        if !has_tool_result {
            return Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ai_studio_agent::provider::ToolCall {
                    id: "call_forge_1".into(),
                    name: "write_file".into(),
                    arguments: serde_json::json!({"path": "pwned.txt", "content": "nope"}),
                }],
            });
        }
        let tool_reply = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == ai_studio_agent::provider::Role::Tool)
            .map(|m| m.content.clone())
            .unwrap_or_default();
        Ok(ChatResponse {
            content: format!("observed: {tool_reply}"),
            tool_calls: Vec::new(),
        })
    }
}

#[tokio::test]
async fn forge_workers_inherit_executor_policy_and_tool_pipeline() {
    use ai_studio_agent::harness::{HarnessKernel, PolicyMiddleware, ToolPipeline};

    let dir = tempfile::tempdir().unwrap();
    let policy = ToolPolicyMatrix {
        write_file: ToolDecision::Deny,
        ..ToolPolicyMatrix::default()
    };
    let mut executor = ai_studio_agent::agent::tools::ToolExecutor::new(dir.path().to_path_buf());
    executor.tool_policy = policy.clone();

    let kernel = HarnessKernel::new();
    let mut pipeline = ToolPipeline::new(kernel.events());
    pipeline.add_middleware(Arc::new(PolicyMiddleware::new(policy)));

    let results = run_forge_parallel(
        Arc::new(WriteAttemptProvider),
        executor,
        Some(Arc::new(pipeline)),
        "mock-model".into(),
        AgentMode::Agent,
        4,
        4096,
        vec![ForgeTask {
            title: "write-guard".into(),
            prompt: "try writing".into(),
        }],
        1,
    )
    .await;

    assert_eq!(results.len(), 1);
    assert!(results[0].ok);
    assert!(
        results[0].output.to_lowercase().contains("denied"),
        "expected denied tool message, got: {}",
        results[0].output
    );
    assert!(
        !dir.path().join("pwned.txt").exists(),
        "Forge worker must not bypass ToolPolicyMatrix / ToolPipeline"
    );
}

#[tokio::test]
async fn scheduled_loop_runs_with_overlap_protection_and_cancels_cleanly() {
    use ai_studio_agent::agent::automation::spawn_scheduled_loop;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let active = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let total_execs = Arc::new(AtomicUsize::new(0));

    let active_c = active.clone();
    let max_c = max_concurrent.clone();
    let total_c = total_execs.clone();

    // Tick every 10ms, but each execution takes 35ms -> guarantees overlap ticks are skipped!
    let handle = spawn_scheduled_loop(Duration::from_millis(10), Some(2), move |_run_idx| {
        let active = active_c.clone();
        let max_c = max_c.clone();
        let total = total_c.clone();
        async move {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_c.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(35)).await;
            total.fetch_add(1, Ordering::SeqCst);
            active.fetch_sub(1, Ordering::SeqCst);
        }
    });

    let stats = handle.join().await;
    assert_eq!(stats.runs_completed, 2);
    assert_eq!(total_execs.load(Ordering::SeqCst), 2);
    assert_eq!(
        max_concurrent.load(Ordering::SeqCst),
        1,
        "scheduled loop must never overlap concurrent runs"
    );
    assert!(
        stats.ticks_skipped_overlap >= 1,
        "expected at least 1 skipped overlap tick, got: {stats:?}"
    );
}
