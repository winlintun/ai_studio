//! TDD tests for the sandboxed tool executor (沙盒工具執行器).

use std::time::Duration;

use ai_studio_agent::agent::tools::ToolExecutor;
use serde_json::json;
use tempfile::TempDir;

fn executor_in_tempdir() -> (ToolExecutor, TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = ToolExecutor::new(dir.path());
    (exe, dir)
}

#[tokio::test]
async fn read_file_returns_content() {
    let (exe, dir) = executor_in_tempdir();
    std::fs::write(dir.path().join("note.txt"), "hello workspace").unwrap();

    let out = exe
        .execute("read_file", &json!({"path": "note.txt"}))
        .await
        .unwrap();
    assert_eq!(out, "hello workspace");
}

#[tokio::test]
async fn read_file_rejects_path_outside_root() {
    let (exe, _dir) = executor_in_tempdir();
    let err = exe
        .execute("read_file", &json!({"path": "../../etc/passwd"}))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ai_studio_agent::agent::tools::ToolError::PathOutsideRoot(_)
    ));
}

#[tokio::test]
async fn write_file_creates_file_and_parent_dirs() {
    let (exe, dir) = executor_in_tempdir();

    exe.execute(
        "write_file",
        &json!({"path": "src/lib.rs", "content": "pub fn hi() {}\n"}),
    )
    .await
    .unwrap();

    let written = std::fs::read_to_string(dir.path().join("src/lib.rs")).unwrap();
    assert_eq!(written, "pub fn hi() {}\n");
}

#[tokio::test]
async fn edit_file_replaces_unique_snippet() {
    let (exe, dir) = executor_in_tempdir();
    std::fs::write(dir.path().join("main.py"), "value = 1\nprint(value)\n").unwrap();

    exe.execute(
        "edit_file",
        &json!({"path": "main.py", "old_text": "value = 1", "new_text": "value = 2"}),
    )
    .await
    .unwrap();

    let after = std::fs::read_to_string(dir.path().join("main.py")).unwrap();
    assert_eq!(after, "value = 2\nprint(value)\n");
}

#[tokio::test]
async fn edit_file_errors_when_snippet_missing() {
    let (exe, dir) = executor_in_tempdir();
    std::fs::write(dir.path().join("main.py"), "value = 1\n").unwrap();

    let err = exe
        .execute(
            "edit_file",
            &json!({"path": "main.py", "old_text": "not there", "new_text": "x"}),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not found"));
}

#[tokio::test]
async fn list_dir_lists_entries() {
    let (exe, dir) = executor_in_tempdir();
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/b.txt"), "b").unwrap();

    let out = exe
        .execute("list_dir", &json!({"path": "."}))
        .await
        .unwrap();
    assert!(out.contains("a.txt"));
    assert!(out.contains("sub/"));
    assert!(!out.contains("b.txt"), "only the requested directory level");
}

#[tokio::test]
async fn execute_runs_command_in_workspace_root() {
    let (exe, _dir) = executor_in_tempdir();

    let out = exe
        .execute("execute", &json!({"command": "pwd"}))
        .await
        .unwrap();
    let canon = std::fs::canonicalize(&exe.root).unwrap();
    assert_eq!(out.trim(), canon.to_str().unwrap());
}

#[tokio::test]
async fn execute_captures_stdout() {
    let (exe, _dir) = executor_in_tempdir();
    let out = exe
        .execute("execute", &json!({"command": "echo agent-says-hi"}))
        .await
        .unwrap();
    assert!(out.contains("agent-says-hi"));
}

#[tokio::test]
async fn execute_times_out() {
    let (mut exe, _dir) = executor_in_tempdir();
    exe.command_timeout = Duration::from_millis(200);

    let err = exe
        .execute("execute", &json!({"command": "sleep 5"}))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ai_studio_agent::agent::tools::ToolError::Timeout(_)
    ));
}

#[tokio::test]
async fn unknown_tool_is_rejected() {
    let (exe, _dir) = executor_in_tempdir();
    let err = exe.execute("no_such_tool", &json!({})).await.unwrap_err();
    assert!(matches!(
        err,
        ai_studio_agent::agent::tools::ToolError::UnknownTool(_)
    ));
}

#[tokio::test]
async fn specs_cover_all_core_tools() {
    let names: Vec<String> = ToolExecutor::specs().into_iter().map(|s| s.name).collect();
    for expected in [
        "read_file",
        "write_file",
        "edit_file",
        "list_dir",
        "execute",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing spec: {expected}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn write_file_rejects_new_file_under_symlink_escape() {
    // Regression (error.md 2.4): non-existent target inside a symlinked dir.
    let (exe, dir) = executor_in_tempdir();
    let outside = tempfile::tempdir().expect("outside dir");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();

    let err = exe
        .execute(
            "write_file",
            &json!({"path": "link/new.txt", "content": "x"}),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ai_studio_agent::agent::tools::ToolError::PathOutsideRoot(_)
    ));
    assert!(
        !outside.path().join("new.txt").exists(),
        "nothing may be written outside the root"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn write_file_rejects_new_nested_path_under_symlink_escape() {
    // Regression (error.md 2.4): non-existent *parent chain* under a symlink.
    let (exe, dir) = executor_in_tempdir();
    let outside = tempfile::tempdir().expect("outside dir");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();

    let err = exe
        .execute(
            "write_file",
            &json!({"path": "link/sub/new.txt", "content": "x"}),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ai_studio_agent::agent::tools::ToolError::PathOutsideRoot(_)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn read_file_rejects_symlink_escape() {
    // Regression (error.md 2.4): reading through a symlink that leaves the root.
    let (exe, dir) = executor_in_tempdir();
    let outside = tempfile::tempdir().expect("outside dir");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "top secret").unwrap();
    std::os::unix::fs::symlink(&secret, dir.path().join("leak.txt")).unwrap();

    let err = exe
        .execute("read_file", &json!({"path": "leak.txt"}))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ai_studio_agent::agent::tools::ToolError::PathOutsideRoot(_)
    ));
}

// ---- Round 2 audit fixes ---------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn write_file_rejects_dangling_symlink_escape() {
    // Round 2 audit 2.2: a DANGLING symlink pointing outside the root must
    // not be followed by write_file.
    let (exe, dir) = executor_in_tempdir();
    let outside = tempfile::tempdir().expect("outside dir");
    let target = outside.path().join("not_yet.txt"); // does not exist
    std::os::unix::fs::symlink(&target, dir.path().join("evil.txt")).unwrap();

    let err = exe
        .execute("write_file", &json!({"path": "evil.txt", "content": "x"}))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            ai_studio_agent::agent::tools::ToolError::PathOutsideRoot(_)
        ),
        "dangling symlink escape must be rejected, got: {err}"
    );
    assert!(!target.exists(), "nothing may be created outside the root");
}

#[cfg(unix)]
#[tokio::test]
async fn write_file_allows_dangling_symlink_inside_root() {
    // A dangling symlink that stays INSIDE the root is legitimate.
    let (exe, dir) = executor_in_tempdir();
    std::fs::create_dir(dir.path().join("notes")).unwrap();
    std::os::unix::fs::symlink("notes/new.txt", dir.path().join("draft.txt")).unwrap();

    exe.execute("write_file", &json!({"path": "draft.txt", "content": "hi"}))
        .await
        .expect("dangling symlink inside root must be writable");
    assert!(dir.path().join("notes").join("new.txt").exists());
}

#[tokio::test]
async fn read_file_truncates_oversized_output() {
    // Round 2 audit 3.3: tool outputs must be capped.
    let (mut exe, dir) = executor_in_tempdir();
    exe.max_output_bytes = 10;
    std::fs::write(dir.path().join("big.txt"), "0123456789ABCDEF").unwrap();

    let out = exe
        .execute("read_file", &json!({"path": "big.txt"}))
        .await
        .unwrap();
    assert!(out.contains("[truncated"), "result: {out}");
    assert!(!out.contains("ABCDEF"));
}

#[tokio::test]
async fn execute_truncates_oversized_output() {
    let (mut exe, _dir) = executor_in_tempdir();
    exe.max_output_bytes = 5;

    let out = exe
        .execute("execute", &json!({"command": "echo hello_world_more"}))
        .await
        .unwrap();
    assert!(out.contains("[truncated"), "result: {out}");
}

// ---- Round 3 audit fixes ---------------------------------------------------

#[tokio::test]
async fn read_file_bounds_memory_on_invalid_utf8_tail() {
    // B-1: a bounded reader must succeed where whole-file read_to_string
    // fails (invalid UTF-8 beyond the cap).
    let (mut exe, dir) = executor_in_tempdir();
    exe.max_output_bytes = 100;
    let mut data = vec![b'A'; 200];
    data.extend_from_slice(&[0xFF, 0xFE, 0xFD]); // invalid UTF-8 tail
    std::fs::write(dir.path().join("big.txt"), &data).unwrap();

    let out = exe
        .execute("read_file", &json!({"path": "big.txt"}))
        .await
        .expect("bounded read must not fail on unreadable tail");
    assert!(out.contains("[truncated"), "result: {out}");
    assert!(out.len() < 200);
}

#[tokio::test]
async fn execute_caps_output_without_buffering_forever() {
    // B-1: hitting the output cap must stop buffering (and finish fast),
    // not buffer the whole 2 MB stream before truncating.
    let (mut exe, _dir) = executor_in_tempdir();
    exe.max_output_bytes = 50;

    let out = exe
        .execute(
            "execute",
            &json!({"command": "yes ABCDEFGHIJ | head -c 2000000"}),
        )
        .await
        .expect("capped output must return, not error");
    assert!(out.contains("output truncated"), "result: {out}");
}

#[tokio::test]
async fn list_dir_truncates_oversized_output() {
    // B-9.
    let (mut exe, dir) = executor_in_tempdir();
    exe.max_output_bytes = 40;
    for i in 0..60 {
        std::fs::write(dir.path().join(format!("file_{i:03}.txt")), "x").unwrap();
    }

    let out = exe
        .execute("list_dir", &json!({"path": "."}))
        .await
        .unwrap();
    assert!(out.contains("[truncated"), "result: {out}");
}

#[cfg(unix)]
#[tokio::test]
async fn execute_timeout_kills_orphaned_children() {
    // B-7: timeout must kill the whole process group, not just `sh`.
    let (mut exe, _dir) = executor_in_tempdir();
    exe.command_timeout = std::time::Duration::from_millis(300);

    let err = exe
        .execute("execute", &json!({"command": "sleep 61 & wait"}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ai_studio_agent::agent::tools::ToolError::Timeout(_)),
        "expected timeout, got {err}"
    );

    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let probe = std::process::Command::new("sh")
        .arg("-c")
        .arg("ps -eo args | grep -c '[s]leep 61' || true")
        .output()
        .unwrap();
    let count: u32 = String::from_utf8_lossy(&probe.stdout)
        .trim()
        .parse()
        .unwrap_or(1);
    assert_eq!(
        count, 0,
        "orphaned `sleep 61` must be killed with the group"
    );
}

// ---- v0.4: Command safety allow-list & destructive detection ---------------

#[tokio::test]
async fn execute_allowlist_permits_allowed_and_rejects_disallowed_or_chained() {
    let (mut exe, _dir) = executor_in_tempdir();
    exe.command_allowlist = vec!["echo".into(), "pwd".into()];

    let ok = exe
        .execute("execute", &json!({"command": "echo safe"}))
        .await
        .expect("allowed command must run");
    assert_eq!(ok.trim(), "safe");

    let err = exe
        .execute("execute", &json!({"command": "ls -la"}))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            ai_studio_agent::agent::tools::ToolError::CommandDenied(_)
        ),
        "disallowed command must be denied, got: {err}"
    );

    // Shell chaining must not bypass the allow-list.
    let chained = exe
        .execute("execute", &json!({"command": "echo ok; rm -rf /tmp/x"}))
        .await
        .unwrap_err();
    assert!(
        matches!(
            chained,
            ai_studio_agent::agent::tools::ToolError::CommandDenied(_)
        ),
        "chained command must be denied, got: {chained}"
    );
}

#[test]
fn is_command_destructive_flags_risky_commands() {
    use ai_studio_agent::agent::tools::is_command_destructive;

    assert!(is_command_destructive("rm -rf ./target"));
    assert!(is_command_destructive("git reset --hard HEAD~1"));
    assert!(is_command_destructive("sudo apt remove curl"));
    assert!(!is_command_destructive("cargo test"));
    assert!(!is_command_destructive("ls -la"));
}
