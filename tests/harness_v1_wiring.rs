use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use ai_studio_agent::agent::history::{
    append_batch, branch_history_until, list_checkpoints, load_all, StoredMessage,
};
use ai_studio_agent::agent::runner::Agent;
use ai_studio_agent::agent::sandbox::{ExecutionEnv, ToolDecision, ToolPolicyMatrix};
use ai_studio_agent::agent::tools::ToolExecutor;
use ai_studio_agent::config::AppConfig;
use ai_studio_agent::harness::{
    HarnessKernel, ModelBackendSeam, OutputCapMiddleware, PolicyMiddleware,
    SecretRedactionMiddleware, ToolPipeline,
};
use ai_studio_agent::provider::{
    ChatRequest, ChatResponse, LlmProvider, Message, ProviderError, ToolCall,
};
use async_trait::async_trait;
use serde_json::json;

struct TwoTurnToolProvider {
    turn: AtomicUsize,
}

#[async_trait]
impl LlmProvider for TwoTurnToolProvider {
    fn name(&self) -> &'static str {
        "mock-pipeline"
    }

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let n = self.turn.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "secret.txt"}),
                }],
            })
        } else {
            let tool_out = req
                .messages
                .last()
                .map(|m| m.content.clone())
                .unwrap_or_default();
            Ok(ChatResponse {
                content: format!("saw: {tool_out}"),
                tool_calls: Vec::new(),
            })
        }
    }
}

#[test]
fn branch_history_until_creates_zero_overwrite_branch_and_lists_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("history.jsonl");
    let dst = dir.path().join("branch-run1.jsonl");

    let msgs = vec![
        StoredMessage {
            run_id: 1,
            step: None,
            role: "user".into(),
            content: "first prompt".into(),
            tool_name: None,
            tool_call_id: None,
        },
        StoredMessage {
            run_id: 1,
            step: None,
            role: "assistant".into(),
            content: "first answer".into(),
            tool_name: None,
            tool_call_id: None,
        },
        StoredMessage {
            run_id: 2,
            step: None,
            role: "user".into(),
            content: "second prompt".into(),
            tool_name: None,
            tool_call_id: None,
        },
        StoredMessage {
            run_id: 2,
            step: None,
            role: "assistant".into(),
            content: "second answer".into(),
            tool_name: None,
            tool_call_id: None,
        },
    ];
    append_batch(&src, &msgs).unwrap();

    let checkpoints = list_checkpoints(&src).unwrap();
    assert_eq!(checkpoints.len(), 2);
    assert_eq!(checkpoints[0].0, 1);
    assert!(checkpoints[0].1.contains("first prompt"));
    assert_eq!(checkpoints[1].0, 2);

    let copied = branch_history_until(&src, &dst, 1).unwrap();
    assert_eq!(copied, 2);
    assert_eq!(load_all(&dst).unwrap().len(), 2);
    // Original history file must remain untouched (zero-overwrite).
    assert_eq!(load_all(&src).unwrap().len(), 4);
}

#[test]
fn workspace_profile_toml_overrides_global_config_without_mutating_global() {
    let dir = tempfile::tempdir().unwrap();
    let global_path = dir.path().join("config.toml");
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".ai-studio")).unwrap();

    let mut global = AppConfig {
        execution_env: ExecutionEnv::Bubblewrap,
        block_destructive: true,
        command_allowlist: vec!["cargo".into()],
        ..AppConfig::default()
    };
    global.save(&global_path).unwrap();

    std::fs::write(
        ws.join(".ai-studio/profile.toml"),
        r#"
model = "qwen2.5-coder:14b"
execution_env = "host"
block_destructive = false
max_steps = 12
command_allowlist = []
"#,
    )
    .unwrap();

    // R5-S2: Untrusted workspace may override safe keys only; security downgrade is refused.
    let untrusted = AppConfig::load_with_workspace_profile(&global_path, &ws).unwrap();
    assert_eq!(untrusted.model, "qwen2.5-coder:14b");
    assert_eq!(untrusted.max_steps, 12);
    assert_eq!(untrusted.execution_env, ExecutionEnv::Bubblewrap);
    assert!(untrusted.block_destructive);
    assert_eq!(untrusted.command_allowlist, vec!["cargo"]);

    // Once the user explicitly trusts the workspace in global config, privileged keys apply.
    global.trusted_workspaces.push(ws.canonicalize().unwrap());
    global.save(&global_path).unwrap();
    let trusted = AppConfig::load_with_workspace_profile(&global_path, &ws).unwrap();
    assert_eq!(trusted.model, "qwen2.5-coder:14b");
    assert_eq!(trusted.execution_env, ExecutionEnv::Host);
    assert!(!trusted.block_destructive);
    assert!(trusted.command_allowlist.is_empty());

    // Global config on disk stays unchanged in model.
    let reloaded_global = AppConfig::load(&global_path).unwrap();
    assert_eq!(reloaded_global.model, global.model);
}

#[tokio::test]
async fn agent_with_live_tool_pipeline_enforces_policy_redacts_secrets_and_emits_events() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("secret.txt"),
        "api_key=sk-1234567890abcdefghijklmnop",
    )
    .unwrap();

    let kernel = HarnessKernel::new();
    let after_hits = Arc::new(AtomicUsize::new(0));
    let after_clone = after_hits.clone();
    let _fiber = {
        let mut f = kernel.mount_fiber("test.audit");
        f.on_event("tool.after", move |_| {
            after_clone.fetch_add(1, Ordering::SeqCst);
        });
        f
    };

    let mut pipeline = ToolPipeline::new(kernel.events());
    pipeline.add_middleware(Arc::new(PolicyMiddleware::new(ToolPolicyMatrix {
        write_file: ToolDecision::Deny,
        ..ToolPolicyMatrix::default()
    })));
    pipeline.add_middleware(Arc::new(SecretRedactionMiddleware));
    pipeline.add_middleware(Arc::new(OutputCapMiddleware::new(4096)));

    let provider: Arc<dyn LlmProvider> = Arc::new(TwoTurnToolProvider {
        turn: AtomicUsize::new(0),
    });
    let executor = ToolExecutor::new(dir.path());
    let agent = Agent::new(provider, executor).with_pipeline(Arc::new(pipeline));

    let outcome = agent
        .run("mock", &[Message::user("read secret.txt")])
        .await
        .unwrap();

    assert!(
        !outcome.final_text.contains("sk-1234567890"),
        "secret must be redacted by live pipeline before reaching LLM: {}",
        outcome.final_text
    );
    assert_eq!(after_hits.load(Ordering::SeqCst), 1);
}

#[test]
fn model_backend_seam_swaps_provider_and_exposes_descriptor() {
    let cfg = AppConfig::default();
    let seam = ModelBackendSeam::from_config(&cfg);
    assert_eq!(seam.descriptor().kind, "ollama");
    assert_eq!(seam.descriptor().model, cfg.model);
    assert_eq!(seam.provider().name(), "ollama");

    let mut cfg2 = cfg.clone();
    cfg2.model = "gemma-4-26b".into();
    cfg2.backend = ai_studio_agent::config::Backend::OpenAiCompat {
        base_url: "http://127.0.0.1:8000".into(),
        api_key: None,
    };
    seam.swap_from_config(&cfg2);
    assert_eq!(seam.descriptor().kind, "openai-compat");
    assert_eq!(seam.descriptor().model, "gemma-4-26b");
    assert_eq!(seam.provider().name(), "openai-compat");
}
