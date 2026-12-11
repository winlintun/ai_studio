//! TDD tests for chat history persistence (JSONL).

use ai_studio_agent::agent::history::{append, from_message, load_all, StoredMessage};
use ai_studio_agent::provider::{Message, Role, ToolCall};

#[test]
fn append_and_load_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");

    append(
        &path,
        &StoredMessage {
            run_id: 1,
            role: "user".into(),
            content: "hello".into(),
            tool_name: None,
            tool_call_id: None,
            step: None,
        },
    )
    .unwrap();
    append(
        &path,
        &StoredMessage {
            run_id: 1,
            role: "tool".into(),
            content: "file body".into(),
            tool_name: Some("read_file".into()),
            tool_call_id: Some("call_1".into()),
            step: None,
        },
    )
    .unwrap();

    let loaded = load_all(&path).unwrap();
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].content, "hello");
    assert_eq!(loaded[1].tool_name.as_deref(), Some("read_file"));
}

#[test]
fn load_missing_file_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let loaded = load_all(dir.path().join("nope.jsonl")).unwrap();
    assert!(loaded.is_empty());
}

#[test]
fn assistant_tool_call_message_expands_to_lines() {
    let msg = Message {
        role: Role::Assistant,
        content: "thinking".into(),
        tool_calls: vec![ToolCall {
            id: "call_1".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path": "x"}),
        }],
        tool_call_id: None,
    };

    let lines = from_message(7, &msg);
    // One line for the assistant text + one for the requested tool call.
    assert!(lines
        .iter()
        .any(|l| l.run_id == 7 && l.role == "assistant" && l.content == "thinking"));
    assert!(lines
        .iter()
        .any(|l| l.tool_name.as_deref() == Some("read_file")
            && l.tool_call_id.as_deref() == Some("call_1")));
}

#[test]
fn from_outcome_tail_persists_only_new_turn_messages() {
    // Regression (error.md 2.2): no duplicate history, no leaked system prompt.
    let messages = vec![
        Message::system("system prompt"),
        Message::user("turn 1"),
        Message::assistant_tool_calls(
            "checking",
            vec![ToolCall {
                id: "call_1".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "x"}),
            }],
        ),
        Message::tool_result("call_1", "file body"),
        Message::assistant("done answer"),
    ];

    // The run was sent 2 messages (system + user); only messages[2..] are new.
    let lines = ai_studio_agent::agent::history::from_outcome_tail(9, 2, &messages);

    assert!(
        !lines.iter().any(|l| l.role == "system"),
        "system prompt must never be persisted"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.role == "user" && l.content == "turn 1"),
        "prior input must not be re-persisted"
    );
    assert!(lines
        .iter()
        .any(|l| l.role == "assistant" && l.content == "checking"));
    assert!(lines
        .iter()
        .any(|l| l.role == "tool" && l.content == "file body"));
    assert!(lines
        .iter()
        .any(|l| l.role == "assistant" && l.content == "done answer"));
    assert!(lines.iter().all(|l| l.run_id == 9));
}

#[test]
fn from_outcome_tail_handles_out_of_range_input_len() {
    let messages = vec![Message::user("hi")];
    // Defensive: input_len beyond the transcript must not panic.
    let lines = ai_studio_agent::agent::history::from_outcome_tail(1, 99, &messages);
    assert!(lines.is_empty());
}

// ---- Round 2 audit fixes ---------------------------------------------------

#[test]
fn from_outcome_tail_app_convention_persists_user_line_without_duplication() {
    // The app calls from_outcome_tail with input_len = messages.len() - 1
    // (input WITHOUT the just-added user message), so the new user prompt
    // must be included in the tail and prior turns must not repeat.
    let outcome = vec![
        Message::system("sys"),
        Message::user("turn 1 question"),
        Message::assistant("turn 1 answer"),
        Message::user("turn 2 question"), // the new prompt
        Message::assistant("turn 2 answer"),
    ];
    let input_len = 4 - 1; // app convention (Round 2 audit 2.1)
    let lines = ai_studio_agent::agent::history::from_outcome_tail(5, input_len, &outcome);

    assert!(
        lines
            .iter()
            .any(|l| l.role == "user" && l.content == "turn 2 question"),
        "the new user message MUST be persisted"
    );
    assert!(lines
        .iter()
        .any(|l| l.role == "assistant" && l.content == "turn 2 answer"));
    assert!(
        !lines.iter().any(|l| l.content == "turn 1 question"),
        "no duplication of prior turns"
    );
    assert!(!lines.iter().any(|l| l.content == "turn 1 answer"));
    assert!(!lines.iter().any(|l| l.role == "system"));
}

#[test]
fn transcript_from_stored_restores_user_and_assistant_turns() {
    let stored = vec![
        StoredMessage {
            run_id: 1,
            role: "user".into(),
            content: "hi".into(),
            tool_name: None,
            tool_call_id: None,
            step: None,
        },
        StoredMessage {
            run_id: 1,
            role: "assistant-tool-call".into(),
            content: "{}".into(),
            tool_name: Some("read_file".into()),
            tool_call_id: Some("c1".into()),
            step: None,
        },
        StoredMessage {
            run_id: 1,
            role: "tool".into(),
            content: "body".into(),
            tool_name: Some("read_file".into()),
            tool_call_id: Some("c1".into()),
            step: None,
        },
        StoredMessage {
            run_id: 1,
            role: "assistant".into(),
            content: "done".into(),
            tool_name: None,
            tool_call_id: None,
            step: None,
        },
    ];
    let transcript = ai_studio_agent::agent::history::transcript_from_stored(&stored);
    assert_eq!(
        transcript.len(),
        2,
        "only user/assistant text turns return to context"
    );
    assert_eq!(transcript[0].content, "hi");
    assert_eq!(transcript[1].content, "done");
}

#[test]
fn max_run_id_returns_highest_or_zero() {
    let mk = |id: u64| StoredMessage {
        run_id: id,
        role: "user".into(),
        content: String::new(),
        tool_name: None,
        tool_call_id: None,
        step: None,
    };
    let stored = vec![mk(3), mk(7), mk(2)];
    assert_eq!(ai_studio_agent::agent::history::max_run_id(&stored), 7);
    assert_eq!(ai_studio_agent::agent::history::max_run_id(&[]), 0);
}

#[test]
fn append_batch_writes_all_lines_in_one_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.jsonl");
    let mk = |id: u64, c: &str| StoredMessage {
        run_id: id,
        role: "user".into(),
        content: c.into(),
        tool_name: None,
        tool_call_id: None,
        step: None,
    };
    let msgs = vec![mk(1, "a"), mk(1, "b"), mk(2, "c")];

    ai_studio_agent::agent::history::append_batch(&path, &msgs).unwrap();
    let loaded = ai_studio_agent::agent::history::load_all(&path).unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(ai_studio_agent::agent::history::append_batch(&path, &[]).is_ok());
}

// ---- Round 3 audit fixes (B-2, B-4, P-4, S-5, S-4) --------------------------

#[test]
fn malformed_history_line_is_skipped_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.jsonl");
    let mk = |c: &str| StoredMessage {
        run_id: 1,
        role: "user".into(),
        content: c.into(),
        tool_name: None,
        tool_call_id: None,
        step: None,
    };
    ai_studio_agent::agent::history::append(&path, &mk("good-1")).unwrap();
    // simulated power loss: truncated JSON line
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{{\"run_id\": 2, \"role\": \"us").unwrap();
    }
    ai_studio_agent::agent::history::append(&path, &mk("good-2")).unwrap();

    let loaded = ai_studio_agent::agent::history::load_all(&path).unwrap();
    let contents: Vec<&str> = loaded.iter().map(|m| m.content.as_str()).collect();
    assert!(
        contents.contains(&"good-1"),
        "must keep lines before the corrupt one"
    );
    assert!(
        contents.contains(&"good-2"),
        "must keep lines after the corrupt one"
    );
}

#[test]
fn load_tail_returns_only_last_n_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.jsonl");
    for i in 0..300u64 {
        let m = StoredMessage {
            run_id: i,
            role: "user".into(),
            content: format!("line-{i}"),
            tool_name: None,
            tool_call_id: None,
            step: None,
        };
        ai_studio_agent::agent::history::append(&path, &m).unwrap();
    }

    let tail = ai_studio_agent::agent::history::load_tail(&path, 50).unwrap();
    assert_eq!(tail.len(), 50);
    assert_eq!(tail[0].content, "line-250");
    assert_eq!(tail[49].content, "line-299");
}

#[test]
fn tool_lines_keep_call_id_and_name_in_persistence() {
    // B-4: round-trip must preserve tool_call_id and resolve tool_name.
    let messages = vec![
        Message::assistant_tool_calls(
            "checking",
            vec![ToolCall {
                id: "c9".into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({"path": "x"}),
            }],
        ),
        Message::tool_result("c9", "OK: replaced 1 occurrence"),
    ];
    let lines = ai_studio_agent::agent::history::from_outcome_tail(1, 0, &messages);
    let tool_line = lines.iter().find(|l| l.role == "tool").expect("tool line");
    assert_eq!(tool_line.tool_call_id.as_deref(), Some("c9"));
    assert_eq!(tool_line.tool_name.as_deref(), Some("edit_file"));
}

#[test]
fn append_redacts_secrets_in_persisted_content() {
    // S-5: common secret patterns never reach disk.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.jsonl");
    let m = StoredMessage {
        run_id: 1,
        role: "tool".into(),
        content: "MY_API_TOKEN=super-secret-value-123\nalso sk-abcdef0123456789abcdef here\nAuthorization: Bearer tok_999888777".into(),
        tool_name: None,
        tool_call_id: None,
        step: None,
    };
    ai_studio_agent::agent::history::append(&path, &m).unwrap();

    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        !raw.contains("super-secret-value-123"),
        "env-style token must be redacted"
    );
    assert!(
        !raw.contains("sk-abcdef0123456789abcdef"),
        "sk- key must be redacted"
    );
    assert!(
        !raw.contains("tok_999888777"),
        "bearer token must be redacted"
    );
    assert!(raw.contains("MY_API_TOKEN="), "variable name stays visible");
}

#[cfg(unix)]
#[test]
fn history_file_is_owner_only() {
    // S-4: plaintext history must be chmod 600.
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.jsonl");
    let m = StoredMessage {
        run_id: 1,
        role: "user".into(),
        content: "hi".into(),
        tool_name: None,
        tool_call_id: None,
        step: None,
    };
    ai_studio_agent::agent::history::append(&path, &m).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "history must be 0600, got {:o}",
        mode & 0o777
    );
}

#[cfg(unix)]
#[test]
fn config_file_is_owner_only() {
    // S-4 + B-5: config written atomically with chmod 600.
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    ai_studio_agent::config::AppConfig::default()
        .save(&path)
        .unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "config must be 0600, got {:o}",
        mode & 0o777
    );
}

// ---- v0.4: Daily rotation path & zero-overwrite compaction -----------------

#[test]
fn rotated_path_formats_daily_file_and_compact_preserves_source() {
    use ai_studio_agent::agent::history::{compact_to_new_file, rotated_path};

    let dir = tempfile::tempdir().unwrap();
    let daily = rotated_path(dir.path(), "20261211");
    assert_eq!(daily, dir.path().join("history-20261211.jsonl"));

    let src = dir.path().join("history.jsonl");
    for run in 1..=5u64 {
        let m = StoredMessage {
            run_id: run,
            role: "user".into(),
            content: format!("turn-{run}"),
            tool_name: None,
            tool_call_id: None,
            step: None,
        };
        ai_studio_agent::agent::history::append(&src, &m).unwrap();
    }

    let dst = dir.path().join("history-compacted.jsonl");
    let kept = compact_to_new_file(&src, &dst, 2).expect("compact ok");
    assert_eq!(kept, 2);

    // Zero-overwrite rule: original file stays completely untouched (5 lines).
    assert_eq!(
        ai_studio_agent::agent::history::load_all(&src)
            .unwrap()
            .len(),
        5
    );
    let compacted = ai_studio_agent::agent::history::load_all(&dst).unwrap();
    assert_eq!(compacted.len(), 2);
    assert_eq!(compacted[0].run_id, 4);
    assert_eq!(compacted[1].run_id, 5);
}

// ---- Round 4 audit fixes (N-2, S-10) ----------------------------------------

#[test]
fn load_tail_survives_multibyte_at_window_boundary() {
    // N-2: the 256 KiB seek offset can land inside a multi-byte UTF-8 char
    // (very likely with Burmese/Chinese content). Must not fail the read.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.jsonl");

    // Craft: byte 262144 (window start) is the SECOND byte of a multi-byte char.
    let mut data = vec![b'x'; 262148];
    let ch = "名".as_bytes(); // 3 bytes: E5 90 8D
    data[262142] = ch[0];
    data[262143] = ch[1];
    data[262144] = ch[2];
    let tail_line =
        "\n{\"run_id\":7,\"role\":\"user\",\"content\":\"ok\",\"tool_name\":null,\"tool_call_id\":null}";
    data.extend_from_slice(tail_line.as_bytes());
    std::fs::write(&path, &data).unwrap();

    let tail = ai_studio_agent::agent::history::load_tail(&path, 50)
        .expect("mid-char window start must not be an error");
    assert!(
        tail.iter().any(|m| m.run_id == 7),
        "valid tail line must load"
    );
}

#[test]
fn redact_covers_common_token_families() {
    // S-10: extend coverage beyond env/Bearer/sk-.
    let content = "auth Basic dXNlcjpwYXNz\nhf_abc123def456\ntoken ghp_111222333444\nkey AKIAIOSFODNN7EXAMPLE\nslack xoxb-123-456-abc\nurl http://x/?key=supersecret&token=tok123\nplain text stays";
    let out = ai_studio_agent::agent::history::redact_secrets(content);
    assert!(!out.contains("dXNlcjpwYXNz"), "Basic auth must be redacted");
    assert!(
        !out.contains("hf_abc123def456"),
        "HF tokens must be redacted"
    );
    assert!(
        !out.contains("ghp_111222333444"),
        "GitHub tokens must be redacted"
    );
    assert!(
        !out.contains("AKIAIOSFODNN7EXAMPLE"),
        "AWS keys must be redacted"
    );
    assert!(
        !out.contains("xoxb-123-456-abc"),
        "Slack tokens must be redacted"
    );
    assert!(
        !out.contains("key=supersecret"),
        "URL query keys must be redacted"
    );
    assert!(
        !out.contains("token=tok123"),
        "URL query tokens must be redacted"
    );
    assert!(
        out.contains("plain text stays"),
        "ordinary text must survive"
    );
}

#[test]
fn from_outcome_tail_persists_step_numbers_on_tool_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("steps.jsonl");
    let messages = vec![
        Message::user("do work"),
        Message::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "a.txt"}),
            }],
        ),
        Message::tool_result("c1", "contents-a"),
        Message::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "c2".into(),
                name: "list_dir".into(),
                arguments: serde_json::json!({"path": "."}),
            }],
        ),
        Message::tool_result("c2", "a.txt"),
        Message::assistant("done"),
    ];
    let lines = ai_studio_agent::agent::history::from_outcome_tail(1, 0, &messages);
    ai_studio_agent::agent::history::append_batch(&path, &lines).unwrap();
    let loaded = ai_studio_agent::agent::history::load_all(&path).unwrap();

    let call1 = loaded
        .iter()
        .find(|m| m.role == "assistant-tool-call" && m.tool_call_id.as_deref() == Some("c1"))
        .unwrap();
    let res1 = loaded
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("c1"))
        .unwrap();
    let call2 = loaded
        .iter()
        .find(|m| m.role == "assistant-tool-call" && m.tool_call_id.as_deref() == Some("c2"))
        .unwrap();
    let res2 = loaded
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("c2"))
        .unwrap();

    assert_eq!(call1.step, Some(1));
    assert_eq!(res1.step, Some(1));
    assert_eq!(call2.step, Some(2));
    assert_eq!(res2.step, Some(2));
}

#[test]
fn compact_and_branch_refuse_existing_destination() {
    use ai_studio_agent::agent::history::{branch_history_until, compact_to_new_file};

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.jsonl");
    let dst = dir.path().join("dst.jsonl");
    let msg = StoredMessage {
        run_id: 1,
        role: "user".into(),
        content: "hello".into(),
        tool_name: None,
        tool_call_id: None,
        step: None,
    };
    ai_studio_agent::agent::history::append(&src, &msg).unwrap();

    // First compact creates dst cleanly.
    assert_eq!(compact_to_new_file(&src, &dst, 1).unwrap(), 1);
    // R5-B5: repeating compact or branch into an existing dst must error instead of duplicating.
    assert!(compact_to_new_file(&src, &dst, 1).is_err());
    assert!(branch_history_until(&src, &dst, 1).is_err());
    assert_eq!(
        ai_studio_agent::agent::history::load_all(&dst)
            .unwrap()
            .len(),
        1
    );
}
