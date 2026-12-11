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
