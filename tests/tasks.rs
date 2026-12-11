//! TDD tests for multi-task management (v0.5 — new-task / task-management).

use ai_studio_agent::agent::runner::AgentMode;
use ai_studio_agent::agent::tasks::TaskStore;

#[test]
fn task_store_creates_switches_renames_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("tasks.json");

    let mut store = TaskStore::load(&store_path).expect("missing file loads empty");
    assert!(store.tasks.is_empty());

    let t1 = store.create_task("Fix parser bug", AgentMode::Agent);
    let t2 = store.create_task("Design v0.6 diff viewer", AgentMode::Plan);
    assert_eq!(store.tasks.len(), 2);
    assert_ne!(t1.id, t2.id);
    assert!(store
        .history_path_for(dir.path(), &t1.id)
        .ends_with(format!("task-{}.jsonl", t1.id)));

    assert!(store.rename_task(&t1.id, "Fix parser edge case"));
    store.save(&store_path).expect("save ok");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&store_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "tasks.json must be 0600");
    }

    let reloaded = TaskStore::load(&store_path).expect("reload ok");
    assert_eq!(reloaded.tasks.len(), 2);
    assert_eq!(reloaded.tasks[0].title, "Fix parser edge case");
    assert_eq!(reloaded.tasks[1].mode, AgentMode::Plan);
}

#[test]
fn task_store_tracks_kanban_status_transitions_and_counts() {
    use ai_studio_agent::agent::tasks::TaskStatus;

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("tasks.json");

    let mut store = TaskStore::default();
    let t1 = store.create_task("Implement MCP", AgentMode::Goal);
    let t2 = store.create_task("Review PR", AgentMode::Plan);
    let t3 = store.create_task("Fix lint", AgentMode::Agent);

    assert_eq!(t1.status, TaskStatus::Todo);
    assert!(store.set_status(&t1.id, TaskStatus::Running));
    assert!(store.set_status(&t2.id, TaskStatus::WaitingApproval));
    assert!(store.set_status(&t3.id, TaskStatus::Done));
    assert!(!store.set_status("missing-id", TaskStatus::Failed));

    let counts = store.kanban_counts();
    assert_eq!(counts.todo, 0);
    assert_eq!(counts.running, 1);
    assert_eq!(counts.waiting_approval, 1);
    assert_eq!(counts.done, 1);
    assert_eq!(counts.failed, 0);

    store.save(&store_path).unwrap();
    let reloaded = TaskStore::load(&store_path).unwrap();
    assert_eq!(reloaded.tasks[0].status, TaskStatus::Running);
    assert_eq!(reloaded.tasks[1].status, TaskStatus::WaitingApproval);
    assert_eq!(reloaded.tasks[2].status, TaskStatus::Done);
}
