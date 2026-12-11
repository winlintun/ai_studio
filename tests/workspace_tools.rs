//! TDD tests for v0.6 workspace tools: File Viewer, Git Review & Commit, and App Snapshots.

use std::process::Command;

use ai_studio_agent::agent::workspace::{
    create_snapshot, git_commit_all, inspect_git, list_snapshots, list_workspace_files,
    restore_latest_snapshot,
};

fn init_git_repo(dir: &std::path::Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git must be installed");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "test@local"]);
    run(&["config", "user.name", "Test User"]);
}

#[test]
fn list_workspace_files_skips_heavy_dirs_and_sorts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
    std::fs::create_dir_all(dir.path().join(".git/objects")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(dir.path().join("README.md"), "# hi").unwrap();
    std::fs::write(dir.path().join("target/debug/bin"), "x").unwrap();
    std::fs::write(dir.path().join(".git/objects/obj"), "x").unwrap();

    let files = list_workspace_files(dir.path(), 100).expect("list ok");
    assert_eq!(files, vec!["README.md", "src/main.rs"]);
}

#[test]
fn git_review_commit_and_snapshot_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    init_git_repo(dir.path());

    std::fs::write(dir.path().join("app.txt"), "v1\n").unwrap();
    git_commit_all(dir.path(), "initial commit").expect("initial commit ok");

    // Modify file -> inspect_git sees status and diff.
    std::fs::write(dir.path().join("app.txt"), "v2\n").unwrap();
    let review = inspect_git(dir.path(), 32 * 1024).expect("inspect ok");
    assert!(review.status_lines.iter().any(|l| l.contains("app.txt")));
    assert!(review.diff_text.contains("-v1"));
    assert!(review.diff_text.contains("+v2"));

    // Snapshot saves dirty state and leaves working tree clean at v1.
    let snap_msg = create_snapshot(dir.path(), "before-refactor").expect("snapshot ok");
    assert!(!snap_msg.is_empty());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("app.txt")).unwrap(),
        "v1\n"
    );

    let snaps = list_snapshots(dir.path()).expect("list snapshots ok");
    assert!(snaps.iter().any(|s| s.contains("before-refactor")));

    // Restore snapshot brings v2 back without dropping the stash entry.
    restore_latest_snapshot(dir.path()).expect("restore ok");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("app.txt")).unwrap(),
        "v2\n"
    );
    assert!(!list_snapshots(dir.path()).unwrap().is_empty());
}

#[test]
fn git_commit_all_excludes_ai_studio_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out);
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);

    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir_all(dir.path().join(".ai-studio")).unwrap();
    std::fs::write(dir.path().join(".ai-studio/memory.md"), "- private note\n").unwrap();

    git_commit_all(dir.path(), "feat: add main").expect("commit ok");

    // R5-S4: `.ai-studio/` must not be committed by `git_commit_all`.
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["ls-tree", "-r", "--name-only", "HEAD"])
        .output()
        .unwrap();
    let committed = String::from_utf8_lossy(&out.stdout);
    assert!(committed.contains("main.rs"));
    assert!(
        !committed.contains(".ai-studio"),
        ".ai-studio artifacts must be excluded from commit, got: {committed}"
    );
}
