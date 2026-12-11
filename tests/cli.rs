//! TDD tests for the terminal CLI surface (args, slash commands, sessions,
//! approval policy).

use std::sync::Arc;

use ai_studio_agent::agent::runner::{ApprovalOutcome, ToolApprovalHook};
use ai_studio_agent::agent::sandbox::ApprovalMode;
use ai_studio_agent::cli::approval::{shared_mode, CliEvent, InteractiveApproval, PolicyApproval};
use ai_studio_agent::cli::args::{self, parse_agent_mode, parse_approval};
use ai_studio_agent::cli::commands::InputLine;
use ai_studio_agent::cli::commands::{parse_line, SlashCommand};
use ai_studio_agent::cli::session::SessionStore;
use ai_studio_agent::config::Backend;
use ai_studio_agent::provider::Message;
use serde_json::json;
use tokio::sync::mpsc;

#[test]
fn headless_prompt_flag_switches_to_headless() {
    let args = args::parse(&["-p".into(), "hello".into()]).unwrap();
    assert!(!args.interactive);
    assert_eq!(args.prompt.as_deref(), Some("hello"));
}

#[test]
fn chat_subcommand_stays_interactive_and_accepts_an_initial_prompt() {
    let args = args::parse(&[
        "chat".into(),
        "--model".into(),
        "qwen2.5-coder:7b".into(),
        "explain".into(),
    ])
    .unwrap();
    assert!(args.interactive);
    assert_eq!(args.model.as_deref(), Some("qwen2.5-coder:7b"));
    assert_eq!(args.prompt.as_deref(), Some("explain"));
}

#[test]
fn run_subcommand_is_headless_and_requires_a_prompt_at_runtime() {
    let args = args::parse(&["run".into(), "fix the bug".into()]).unwrap();
    assert!(!args.interactive);
    assert_eq!(args.prompt.as_deref(), Some("fix the bug"));
}

#[test]
fn backend_flags_build_typed_backends() {
    let openai = args::parse(&[
        "run".into(),
        "-p".into(),
        "hi".into(),
        "--backend".into(),
        "openai".into(),
        "--base-url".into(),
        "http://127.0.0.1:1234".into(),
        "--api-key".into(),
        "secret".into(),
    ])
    .unwrap();
    assert_eq!(
        openai.backend,
        Some(Backend::OpenAiCompat {
            base_url: "http://127.0.0.1:1234".into(),
            api_key: Some("secret".into()),
        })
    );

    let ollama = args::parse(&["chat".into(), "--backend".into(), "ollama".into()]).unwrap();
    assert_eq!(
        ollama.backend,
        Some(Backend::Ollama {
            base_url: args::DEFAULT_OLLAMA_URL.into()
        })
    );

    let gguf = args::parse(&[
        "chat".into(),
        "--gguf".into(),
        "/models/qwen.gguf".into(),
        "--gguf-port".into(),
        "9099".into(),
    ])
    .unwrap();
    match gguf.backend {
        Some(Backend::Gguf {
            model_path, port, ..
        }) => {
            assert_eq!(model_path.to_string_lossy(), "/models/qwen.gguf");
            assert_eq!(port, 9099);
        }
        other => panic!("expected gguf backend, got {other:?}"),
    }
}

#[test]
fn openai_backend_without_base_url_is_rejected() {
    let err = args::parse(&["--backend".into(), "openai".into()]).unwrap_err();
    assert!(err.contains("--base-url"), "{err}");
}

#[test]
fn unknown_flags_and_modes_are_rejected() {
    assert!(args::parse(&["--nope".into()]).is_err());
    assert!(parse_approval("sometimes").is_err());
    assert!(parse_agent_mode("turbo").is_err());
    assert_eq!(parse_approval("always").unwrap(), ApprovalMode::Yolo);
    assert_eq!(parse_agent_mode("GOAL").unwrap().label(), "Goal");
}

#[test]
fn resume_flag_accepts_optional_session_id() {
    let latest = args::parse(&["chat".into(), "--resume".into()]).unwrap();
    assert_eq!(latest.resume, Some(None));
    let specific = args::parse(&["chat".into(), "--resume".into(), "abc".into()]).unwrap();
    assert_eq!(specific.resume, Some(Some("abc".into())));
    let continue_latest = args::parse(&["chat".into(), "--continue".into()]).unwrap();
    assert_eq!(continue_latest.resume, Some(None));
}

#[test]
fn slash_commands_parse_into_typed_variants() {
    assert_eq!(parse_line("/help"), InputLine::Command(SlashCommand::Help));
    assert_eq!(parse_line("/quit"), InputLine::Command(SlashCommand::Quit));
    assert_eq!(
        parse_line("/model list"),
        InputLine::Command(SlashCommand::Models)
    );
    assert_eq!(
        parse_line("/model qwen2.5-coder:7b"),
        InputLine::Command(SlashCommand::Model(Some("qwen2.5-coder:7b".into())))
    );
    assert_eq!(
        parse_line("/mode plan"),
        InputLine::Command(SlashCommand::Mode(Some("plan".into())))
    );
    assert_eq!(
        parse_line("/yolo"),
        InputLine::Command(SlashCommand::Approval(Some("yolo".into())))
    );
    assert_eq!(
        parse_line("/approval ask"),
        InputLine::Command(SlashCommand::Approval(Some("ask".into())))
    );
    assert_eq!(
        parse_line("/history 5"),
        InputLine::Command(SlashCommand::History(5))
    );
    assert_eq!(
        parse_line("/hf download org/repo model.gguf"),
        InputLine::Command(SlashCommand::Hf(vec![
            "download".into(),
            "org/repo".into(),
            "model.gguf".into()
        ]))
    );
    assert_eq!(parse_line("/init"), InputLine::Command(SlashCommand::Init));
    assert_eq!(
        parse_line("/stats"),
        InputLine::Command(SlashCommand::Stats)
    );
    assert_eq!(
        parse_line("/memory add prefer small patches"),
        InputLine::Command(SlashCommand::Memory(vec![
            "add".into(),
            "prefer".into(),
            "small".into(),
            "patches".into()
        ]))
    );
    assert_eq!(
        parse_line("/review auth flow"),
        InputLine::Command(SlashCommand::Unknown {
            name: "review".into(),
            args: "auth flow".into()
        })
    );
}

#[test]
fn shell_prompts_and_empty_lines_are_classified() {
    assert_eq!(parse_line("   "), InputLine::Empty);
    assert_eq!(
        parse_line("!git status"),
        InputLine::Shell("git status".into())
    );
    assert_eq!(
        parse_line("@src/main.rs explain"),
        InputLine::Prompt("@src/main.rs explain".into())
    );
}

#[test]
fn session_roundtrip_and_zero_overwrite_export() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let session = store.create();

    let first = vec![
        Message::system("system"),
        Message::user("hello"),
        Message::assistant("hi there"),
    ];
    let written = store.append_turn(&session, 1, 1, &first).unwrap();
    assert_eq!(written, 2);
    assert_eq!(store.run_counter(&session), 1);

    let second = vec![
        Message::system("system"),
        Message::user("hello"),
        Message::assistant("hi there"),
        Message::user("next"),
        Message::assistant("done"),
    ];
    assert_eq!(store.append_turn(&session, 2, 3, &second).unwrap(), 2);

    let loaded = store.load_messages(&session).unwrap();
    assert_eq!(loaded.len(), 4);
    assert_eq!(loaded[0].content, "hello");
    assert_eq!(loaded[3].content, "done");
    assert_eq!(store.run_counter(&session), 2);

    let sessions = store.list();
    assert_eq!(sessions.len(), 1);
    assert_eq!(store.latest().unwrap().id, session.id);

    let export = dir.path().join("export.md");
    let written_path = store.export_markdown(&session, &export).unwrap();
    let text = std::fs::read_to_string(&written_path).unwrap();
    assert!(text.contains("# ai-studio-agent session"));
    assert!(text.contains("hello"));
    assert!(text.contains("done"));

    // Zero-overwrite: exporting to the same path must fail.
    assert!(store.export_markdown(&session, &export).is_err());
}

#[test]
fn session_ids_reject_path_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path());
    assert!(store.open("../../etc/passwd").is_err());
    assert!(store.open("..").is_err());
    assert!(store.open("valid-id_1.2").is_err()); // valid name, missing file
}

#[tokio::test]
async fn policy_approval_matches_modes() {
    let auto = PolicyApproval::new(ApprovalMode::AutoEdit);
    assert!(
        auto.approve("read_file", &json!({"path": "x"}))
            .await
            .allowed
    );
    assert!(
        auto.approve("write_file", &json!({"path": "x", "content": "y"}))
            .await
            .allowed
    );
    let denied = auto
        .approve("execute", &json!({"command": "cargo test"}))
        .await;
    assert!(!denied.allowed);
    assert!(denied.reason.unwrap().contains("confirmation"));

    let yolo = PolicyApproval::new(ApprovalMode::Yolo);
    assert!(
        yolo.approve("execute", &json!({"command": "cargo test"}))
            .await
            .allowed
    );

    let plan = PolicyApproval::new(ApprovalMode::Plan);
    assert!(
        plan.approve("read_file", &json!({"path": "x"}))
            .await
            .allowed
    );
    assert!(
        !plan
            .approve("write_file", &json!({"path": "x", "content": "y"}))
            .await
            .allowed
    );
}

#[tokio::test]
async fn interactive_approval_prompts_and_roundtrips_the_answer() {
    let (tx, mut rx) = mpsc::channel::<CliEvent>(4);
    let hook = Arc::new(InteractiveApproval::new(
        shared_mode(ApprovalMode::AutoEdit),
        tx,
    ));
    let asking = {
        let hook = hook.clone();
        tokio::spawn(async move {
            hook.approve("execute", &json!({"command": "cargo test"}))
                .await
        })
    };

    let event = rx.recv().await.expect("approval request");
    match event {
        CliEvent::Approval(request) => {
            assert_eq!(request.tool_name, "execute");
            request
                .reply
                .send(ApprovalOutcome::deny("nope"))
                .expect("reply");
        }
        CliEvent::Agent(_) => panic!("expected approval request"),
    }
    let outcome = asking.await.unwrap();
    assert!(!outcome.allowed);
    assert_eq!(outcome.reason.as_deref(), Some("nope"));
}
