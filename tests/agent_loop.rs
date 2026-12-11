//! TDD tests for the agent loop (代理迴圈) using a scripted mock provider.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ai_studio_agent::agent::runner::{Agent, AgentError, ApprovalOutcome, ToolApprovalHook};
use ai_studio_agent::agent::tools::ToolExecutor;
use ai_studio_agent::provider::{
    ChatRequest, ChatResponse, LlmProvider, Message, ProviderError, Role, ToolCall,
};
use serde_json::json;

/// Mock provider that replays a scripted queue of responses.
struct ScriptedMock {
    queue: Mutex<VecDeque<ChatResponse>>,
    calls: Mutex<Vec<ChatRequest>>,
}

impl ScriptedMock {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            queue: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedMock {
    fn name(&self) -> &str {
        "scripted"
    }
    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.calls.lock().unwrap().push(req.clone());
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ProviderError::BadResponse("script exhausted".into()))
    }
}

fn tool_call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args,
    }
}

#[tokio::test]
async fn agent_completes_two_step_tool_sequence() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "payload-42").unwrap();

    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "checking the file".into(),
            tool_calls: vec![tool_call(
                "call_1",
                "read_file",
                json!({"path": "note.txt"}),
            )],
        },
        ChatResponse {
            content: "the payload is 42".into(),
            tool_calls: vec![],
        },
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    let outcome = agent
        .run("test-model", &[Message::user("what is in note.txt?")])
        .await
        .expect("agent run should complete");

    assert_eq!(outcome.final_text, "the payload is 42");
    assert_eq!(outcome.steps.len(), 1);
    assert_eq!(outcome.steps[0].tool_name, "read_file");
    assert!(outcome.steps[0].result.contains("payload-42"));

    // Transcript must contain the assistant tool-call message and the tool result.
    assert!(outcome
        .messages
        .iter()
        .any(|m| m.role == Role::Assistant && m.tool_calls.len() == 1));
    assert!(outcome
        .messages
        .iter()
        .any(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_1")));
    // The tool result must have been fed back to the model.
    let mock_calls = agent.provider.calls.lock().unwrap();
    assert!(mock_calls
        .last()
        .unwrap()
        .messages
        .iter()
        .any(|m| m.role == Role::Tool && m.content.contains("payload-42")));
}

/// Denies every tool call regardless of arguments.
struct DenyAll;

#[async_trait::async_trait]
impl ToolApprovalHook for DenyAll {
    async fn approve(&self, _tool_name: &str, _arguments: &serde_json::Value) -> ApprovalOutcome {
        ApprovalOutcome::deny("user rejected the tool call")
    }
}

#[tokio::test]
async fn agent_denied_tool_is_reported_to_model() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "payload-42").unwrap();

    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "reading".into(),
            tool_calls: vec![tool_call(
                "call_1",
                "read_file",
                json!({"path": "note.txt"}),
            )],
        },
        ChatResponse {
            content: "I could not read the file".into(),
            tool_calls: vec![],
        },
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path())).with_approval(Arc::new(DenyAll));

    let outcome = agent
        .run("m", &[Message::user("read note.txt")])
        .await
        .expect("run completes");

    assert_eq!(outcome.final_text, "I could not read the file");
    assert!(outcome.steps[0].result.contains("[tool error]"));
    assert!(outcome.steps[0].result.contains("user rejected"));
    // The model must see the denial instead of the file contents.
    let calls = agent.provider.calls.lock().unwrap();
    let last = calls.last().unwrap();
    assert!(last
        .messages
        .iter()
        .any(|m| m.role == Role::Tool && m.content.contains("user rejected")));
    assert!(!last
        .messages
        .iter()
        .any(|m| m.role == Role::Tool && m.content.contains("payload-42")));
}

#[tokio::test]
async fn agent_reports_tool_errors_to_model_instead_of_aborting() {
    let dir = tempfile::tempdir().unwrap();
    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "trying a bad tool".into(),
            tool_calls: vec![tool_call("call_1", "no_such_tool", json!({}))],
        },
        ChatResponse {
            content: "recovered from the error".into(),
            tool_calls: vec![],
        },
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    let outcome = agent
        .run("m", &[Message::user("go")])
        .await
        .expect("run completes");
    assert_eq!(outcome.final_text, "recovered from the error");
    assert!(outcome.steps[0].result.contains("[tool error]"));
    // The error message must reach the model on the next call.
    let calls = agent.provider.calls.lock().unwrap();
    assert!(calls
        .last()
        .unwrap()
        .messages
        .iter()
        .any(|m| m.role == Role::Tool && m.content.contains("[tool error]")));
}

#[tokio::test]
async fn agent_stops_at_max_steps() {
    let dir = tempfile::tempdir().unwrap();

    let endless: Vec<ChatResponse> = (0..10)
        .map(|i| ChatResponse {
            content: format!("step {i}"),
            tool_calls: vec![tool_call(
                &format!("call_{i}"),
                "read_file",
                json!({"path": "note.txt"}),
            )],
        })
        .collect();
    let mock = ScriptedMock::new(endless);
    let mut agent = Agent::new(mock, ToolExecutor::new(dir.path()));
    agent.max_steps = 3;

    let err = agent
        .run("m", &[Message::user("loop forever")])
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::MaxStepsExceeded(3)));
}

#[tokio::test]
async fn agent_passes_tools_to_provider() {
    let dir = tempfile::tempdir().unwrap();
    let mock = ScriptedMock::new(vec![ChatResponse::text("immediate answer")]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    agent
        .run("m", &[Message::user("hi")])
        .await
        .expect("run completes");

    let calls = agent.provider.calls.lock().unwrap();
    let req = calls.last().unwrap();
    assert!(
        !req.tools.is_empty(),
        "tool specs must be advertised to the model"
    );
    assert!(req.tools.iter().any(|t| t.name == "read_file"));
}

#[tokio::test]
async fn agent_with_events_streams_steps_and_finish() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "payload-42").unwrap();

    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "checking".into(),
            tool_calls: vec![tool_call(
                "call_1",
                "read_file",
                json!({"path": "note.txt"}),
            )],
        },
        ChatResponse::text("done answer"),
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let outcome = agent
        .run_with_events("m", &[Message::user("go")], &tx)
        .await
        .expect("run completes");
    // The test owns the sender — drop it so the drain loop below can terminate.
    drop(tx);

    // Outcome must still be returned for history persistence.
    assert_eq!(outcome.final_text, "done answer");

    // Events: StepStarted → StepDone → Finished, in order.
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    use ai_studio_agent::agent::runner::AgentEvent::*;
    assert!(matches!(&events[0], StepStarted { tool_name, .. } if tool_name == "read_file"));
    assert!(matches!(&events[1], StepDone { result, .. } if result.contains("payload-42")));
    assert!(matches!(&events[2], Finished { final_text, .. } if final_text == "done answer"));
    assert_eq!(events.len(), 3);
}

#[tokio::test]
async fn agent_events_survive_backpressure() {
    // Regression (error.md 2.6): a tiny channel must not drop events.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "payload-42").unwrap();

    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "step 1".into(),
            tool_calls: vec![tool_call("c1", "read_file", json!({"path": "note.txt"}))],
        },
        ChatResponse {
            content: "step 2".into(),
            tool_calls: vec![tool_call("c2", "read_file", json!({"path": "note.txt"}))],
        },
        ChatResponse::text("finished answer"),
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    let (tx, mut rx) = tokio::sync::mpsc::channel(1); // backpressure!
    let run = tokio::spawn(async move {
        let outcome = agent
            .run_with_events("m", &[Message::user("go")], &tx)
            .await;
        drop(tx); // sender closed when the run task ends
        outcome
    });

    // Drain concurrently with the run (capacity 1 ⇒ the producer must await).
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    let outcome = run.await.expect("join").expect("run completes");
    assert_eq!(outcome.final_text, "finished answer");

    use ai_studio_agent::agent::runner::AgentEvent::*;
    let started = events
        .iter()
        .filter(|e| matches!(e, StepStarted { .. }))
        .count();
    let done = events
        .iter()
        .filter(|e| matches!(e, StepDone { .. }))
        .count();
    let finished = events
        .iter()
        .filter(|e| matches!(e, Finished { .. }))
        .count();
    assert_eq!(started, 2, "no StepStarted may be dropped, got: {started}");
    assert_eq!(done, 2, "no StepDone may be dropped, got: {done}");
    assert_eq!(finished, 1, "Finished must never be dropped");
}

#[tokio::test]
async fn agent_run_streaming_emits_tokens_and_step_arguments() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "payload-42").unwrap();

    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "checking".into(),
            tool_calls: vec![tool_call(
                "call_1",
                "read_file",
                json!({"path": "note.txt"}),
            )],
        },
        ChatResponse::text("done answer"),
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let outcome = agent
        .run_streaming("m", &[Message::user("go")], &tx)
        .await
        .expect("streaming run completes");
    drop(tx);
    assert_eq!(outcome.final_text, "done answer");

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    use ai_studio_agent::agent::runner::AgentEvent::*;
    assert!(events
        .iter()
        .any(|e| matches!(e, Token(t) if t == "done answer")));
    assert!(events.iter().any(|e| matches!(
        e,
        StepDone {
            tool_name,
            arguments,
            result,
            ..
        } if tool_name == "read_file" && arguments["path"] == "note.txt" && result.contains("payload-42")
    )));
    assert!(events
        .iter()
        .any(|e| matches!(e, Finished { final_text, .. } if final_text == "done answer")));
}

// ---- v0.4: JSON-protocol tool-call fallback & context budget ---------------

#[tokio::test]
async fn agent_json_protocol_fallback_executes_tool_from_content() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "fallback-secret-99").unwrap();

    // Small local model that emits a JSON tool call block in content instead of native tool_calls.
    let mock = ScriptedMock::new(vec![
        ChatResponse::text(
            "I will read the file.\n```json\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"note.txt\"}}\n```",
        ),
        ChatResponse::text("The note contains fallback-secret-99."),
    ]);
    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));

    let outcome = agent
        .run("small-gguf", &[Message::user("read note.txt")])
        .await
        .expect("fallback tool call must complete");
    assert_eq!(outcome.final_text, "The note contains fallback-secret-99.");
    assert_eq!(outcome.steps.len(), 1);
    assert_eq!(outcome.steps[0].tool_name, "read_file");
    assert!(outcome.steps[0].result.contains("fallback-secret-99"));
}

#[test]
fn trim_to_budget_preserves_system_and_summarizes_oldest_tool_outputs_first() {
    use ai_studio_agent::agent::runner::{approximate_tokens, trim_to_budget};

    let msgs = vec![
        Message::system("stable system prompt"),
        Message::user("first task"),
        Message::tool_result("c1", "X".repeat(2000)),
        Message::assistant("checked"),
        Message::user("latest question"),
    ];
    assert!(approximate_tokens(&msgs) > 400);

    let trimmed = trim_to_budget(&msgs, 120);
    assert_eq!(trimmed[0].role, Role::System);
    assert_eq!(trimmed[0].content, "stable system prompt");
    assert_eq!(trimmed.last().unwrap().content, "latest question");
    assert!(
        approximate_tokens(&trimmed) <= 120,
        "trimmed tokens {} must fit budget",
        approximate_tokens(&trimmed)
    );
}

#[test]
fn trim_to_budget_never_orphans_parallel_tool_results() {
    use ai_studio_agent::agent::runner::trim_to_budget;

    let msgs = vec![
        Message::system("sys"),
        Message::user("first turn"),
        Message::assistant_tool_calls(
            "running tools",
            vec![
                ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path": "a.txt"}),
                },
                ToolCall {
                    id: "c2".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path": "b.txt"}),
                },
            ],
        ),
        Message::tool_result("c1", "result one"),
        Message::tool_result("c2", "result two"),
        Message::assistant("done with first turn"),
        Message::user("second turn question"),
    ];

    // Budget tight enough to force Phase 2 dropping past the assistant tool_calls message.
    let trimmed = trim_to_budget(&msgs, 45);
    let first_non_sys = trimmed.iter().find(|m| m.role != Role::System).unwrap();
    assert_ne!(
        first_non_sys.role,
        Role::Tool,
        "R5-B1: Role::Tool must never be orphaned at head of trimmed transcript: {trimmed:?}"
    );
    assert_eq!(trimmed.last().unwrap().content, "second turn question");
}

// ---- v0.5: AgentMode (Ask/Plan/Agent/Goal) & @file mentions ----------------

#[tokio::test]
async fn ask_mode_advertises_only_read_only_tools_and_blocks_mutations() {
    use ai_studio_agent::agent::runner::AgentMode;

    let dir = tempfile::tempdir().unwrap();
    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: "trying write".into(),
            tool_calls: vec![tool_call(
                "c1",
                "write_file",
                json!({"path": "hack.txt", "content": "nope"}),
            )],
        },
        ChatResponse::text("understood, read-only mode"),
    ]);
    let mut agent = Agent::new(mock, ToolExecutor::new(dir.path()));
    agent.mode = AgentMode::Ask;

    let outcome = agent
        .run("m", &[Message::user("explain repo")])
        .await
        .expect("ask run completes");
    assert_eq!(outcome.final_text, "understood, read-only mode");
    assert!(
        !dir.path().join("hack.txt").exists(),
        "Ask mode must never write files"
    );
    assert!(
        outcome.steps[0].result.contains("read-only"),
        "step result: {}",
        outcome.steps[0].result
    );

    let calls = agent.provider.calls.lock().unwrap();
    let tool_names: Vec<&str> = calls[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(tool_names.contains(&"read_file"));
    assert!(tool_names.contains(&"list_dir"));
    assert!(!tool_names.contains(&"write_file"));
    assert!(!tool_names.contains(&"execute"));
}

#[tokio::test]
async fn expand_file_mentions_injects_workspace_files_and_blocks_escapes() {
    use ai_studio_agent::agent::runner::expand_file_mentions;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.rs"), "fn main() {}\n").unwrap();
    let exe = ToolExecutor::new(dir.path());

    let expanded =
        expand_file_mentions("Please review @hello.rs and @../../etc/passwd", &exe).await;
    assert!(expanded.contains("fn main() {}"));
    assert!(!expanded.contains("root:x:"));
}

#[tokio::test]
async fn expand_file_mentions_detailed_handles_brackets_dots_dirs_and_missing() {
    use ai_studio_agent::agent::runner::expand_file_mentions_detailed;

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/app.rs"), "pub fn run() {}\n").unwrap();
    let exe = ToolExecutor::new(dir.path());

    let (expanded, attached, missing) = expand_file_mentions_detailed(
        "Fix @[src/app.rs], inspect @./src. and check @missing.txt?",
        &exe,
    )
    .await;
    assert!(expanded.contains("pub fn run() {}"));
    assert!(expanded.contains("app.rs"));
    assert!(attached.contains(&"src/app.rs".to_string()));
    assert!(attached.contains(&"src/".to_string()));
    assert_eq!(missing, vec!["missing.txt".to_string()]);
}

#[tokio::test]
async fn goal_verifier_iterates_until_independent_check_passes() {
    use ai_studio_agent::agent::runner::GoalVerifyConfig;

    let dir = tempfile::tempdir().unwrap();
    // Round 1: model writes incomplete content ("draft").
    // Verifier (`grep -q READY status.txt`) fails -> feeds failure back to model.
    // Round 2: model writes "READY" -> verifier succeeds!
    let mock = ScriptedMock::new(vec![
        ChatResponse {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "g1".into(),
                name: "write_file".into(),
                arguments: serde_json::json!({"path": "status.txt", "content": "draft"}),
            }],
        },
        ChatResponse::text("wrote initial draft"),
        ChatResponse {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "g2".into(),
                name: "write_file".into(),
                arguments: serde_json::json!({"path": "status.txt", "content": "READY"}),
            }],
        },
        ChatResponse::text("fixed status to READY"),
    ]);

    let agent = Agent::new(mock, ToolExecutor::new(dir.path()));
    let cfg = GoalVerifyConfig::new("grep -q READY status.txt", 3);
    let res = agent
        .run_until_verified("m", &[Message::user("Make status.txt READY")], &cfg)
        .await
        .expect("goal verify run ok");

    assert!(res.verified, "expected verifier to pass on round 2");
    assert_eq!(res.rounds, 2);
    assert_eq!(res.outcome.final_text, "fixed status to READY");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("status.txt")).unwrap(),
        "READY"
    );
}
