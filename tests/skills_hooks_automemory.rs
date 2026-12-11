//! Integration tests for v2.0 M3: Auto-Memory, Slash Skills, and Lifecycle Hooks.

use std::sync::Arc;

use ai_studio_agent::agent::knowledge::{extract_and_save_auto_memory, load_project_memory};
use ai_studio_agent::agent::skills::SkillRegistry;
use ai_studio_agent::harness::{
    HarnessKernel, HookEvent, HookMiddleware, HookRule, HookRunner, ToolPipeline,
};
use serde_json::json;

#[test]
fn auto_memory_extracts_redacts_and_deduplicates_notes() {
    let dir = tempfile::tempdir().unwrap();
    let assistant_text = "\
Completed the refactor.\n\
- RULE: Always run cargo clippy --all-targets before commit.\n\
- LESSON: Never leak sk-0123456789abcdefghijklmno into logs.\n\
Regular chatter line that should be ignored.\n";

    let count1 = extract_and_save_auto_memory(dir.path(), assistant_text).unwrap();
    assert_eq!(count1, 2);

    // Second pass must deduplicate and add 0 duplicates.
    let count2 = extract_and_save_auto_memory(dir.path(), assistant_text).unwrap();
    assert_eq!(count2, 0);

    let mem = load_project_memory(dir.path());
    assert!(mem.contains("RULE: Always run cargo clippy"));
    assert!(!mem.contains("sk-0123456789abcdefghijklmno"));
}

#[test]
fn skill_registry_loads_builtins_workspace_skills_and_expands_slash_commands() {
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join(".agents/skills/deploy-check");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: deploy-check\ndescription: Verify release readiness\n---\n\nCheck Cargo.toml and CI.\n",
    )
    .unwrap();

    let mut reg = SkillRegistry::with_builtins();
    assert!(reg.get("review").is_some());
    assert!(reg.get("bugfix").is_some());

    let loaded = reg.load_workspace_skills(dir.path()).unwrap();
    assert_eq!(loaded, 1);

    let (name, prompt) = reg
        .expand_slash_command("/deploy-check verify v2.0")
        .expect("workspace skill expands");
    assert_eq!(name, "deploy-check");
    assert!(prompt.contains("Check Cargo.toml and CI."));
    assert!(prompt.contains("verify v2.0"));
}

#[tokio::test]
async fn lifecycle_hooks_block_pre_tool_use_and_run_post_tool_use() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("post_hook.txt");

    let runner = Arc::new(HookRunner::new(
        dir.path(),
        vec![
            HookRule {
                event: HookEvent::PreToolUse,
                tool_matcher: Some("write_file".into()),
                command: "echo 'policy denied write_file' >&2; exit 1".into(),
                timeout_secs: 5,
            },
            HookRule {
                event: HookEvent::PostToolUse,
                tool_matcher: Some("read_file".into()),
                command: format!("echo \"$AI_STUDIO_TOOL_NAME\" > {}", marker.display()),
                timeout_secs: 5,
            },
        ],
    ));

    let kernel = HarnessKernel::new();
    let mut pipeline = ToolPipeline::new(kernel.events());
    pipeline.add_middleware(Arc::new(HookMiddleware::new(runner)));

    // PreToolUse hook blocks write_file
    let mut ctx_write =
        ai_studio_agent::harness::ToolCallContext::new("write_file", json!({"path": "x"}));
    let blocked = pipeline
        .execute(&mut ctx_write, |_| async { Ok("should not run".into()) })
        .await;
    assert!(blocked.is_err());
    assert!(blocked.unwrap_err().contains("policy denied write_file"));

    // read_file passes PreToolUse and triggers PostToolUse
    let mut ctx_read =
        ai_studio_agent::harness::ToolCallContext::new("read_file", json!({"path": "a"}));
    let allowed = pipeline
        .execute(&mut ctx_read, |_| async { Ok("file contents".into()) })
        .await
        .expect("read_file allowed");
    assert_eq!(allowed, "file contents");
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        "read_file"
    );
}
