//! Integration tests for v2.0 M4: Approval Modes & Stdio LSP Diagnostics Client.

use std::time::Duration;

use ai_studio_agent::agent::sandbox::{ApprovalDecision, ApprovalMode};
use ai_studio_agent::harness::{format_diagnostics, LspClient};

#[test]
fn approval_modes_enforce_plan_ask_auto_edit_and_yolo() {
    assert_eq!(
        ApprovalMode::Plan.decide("read_file", false),
        ApprovalDecision::Allow
    );
    assert_eq!(
        ApprovalMode::Plan.decide("write_file", false),
        ApprovalDecision::Deny
    );
    assert_eq!(
        ApprovalMode::Plan.decide("execute", false),
        ApprovalDecision::Deny
    );

    assert_eq!(
        ApprovalMode::AskPerTool.decide("list_dir", false),
        ApprovalDecision::Allow
    );
    assert_eq!(
        ApprovalMode::AskPerTool.decide("write_file", false),
        ApprovalDecision::RequireConfirmation
    );

    assert_eq!(
        ApprovalMode::AutoEdit.decide("write_file", false),
        ApprovalDecision::Allow
    );
    assert_eq!(
        ApprovalMode::AutoEdit.decide("execute", false),
        ApprovalDecision::RequireConfirmation
    );

    assert_eq!(
        ApprovalMode::Yolo.decide("execute", true),
        ApprovalDecision::Allow
    );
}

/// Tiny POSIX `sh` mock stdio LSP server speaking `Content-Length` framing.
const MOCK_LSP_SH: &str = r#"
send_msg() {
  body="$1"
  len=$(printf '%s' "$body" | wc -c | tr -d ' ')
  printf 'Content-Length: %s\r\n\r\n%s' "$len" "$body"
}
# Read initialize request
while IFS= read -r hdr; do
  hdr=$(printf '%s' "$hdr" | tr -d '\r')
  [ -z "$hdr" ] && break
  case "$hdr" in Content-Length:*) len=${hdr#Content-Length: };; esac
done
dd bs=1 count="$len" 2>/dev/null >/dev/null
send_msg '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'

# Read initialized notification
while IFS= read -r hdr; do
  hdr=$(printf '%s' "$hdr" | tr -d '\r')
  [ -z "$hdr" ] && break
  case "$hdr" in Content-Length:*) len=${hdr#Content-Length: };; esac
done
dd bs=1 count="$len" 2>/dev/null >/dev/null

# Read didOpen notification and emit publishDiagnostics
while IFS= read -r hdr; do
  hdr=$(printf '%s' "$hdr" | tr -d '\r')
  [ -z "$hdr" ] && break
  case "$hdr" in Content-Length:*) len=${hdr#Content-Length: };; esac
done
dd bs=1 count="$len" 2>/dev/null >/dev/null
send_msg '{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":"file:///tmp/demo.rs","diagnostics":[{"range":{"start":{"line":4,"character":2},"end":{"line":4,"character":8}},"severity":1,"message":"cannot find value `foo`"}]}}'
sleep 1
"#;

#[tokio::test]
async fn lsp_client_handshake_and_collects_publish_diagnostics() {
    let mut client = LspClient::connect(
        "sh",
        &["-c".into(), MOCK_LSP_SH.into()],
        "file:///tmp",
        Duration::from_secs(3),
    )
    .await
    .expect("lsp connect ok");

    let diags = client
        .did_open_and_collect_diagnostics(
            "file:///tmp/demo.rs",
            "rust",
            "fn main() { foo(); }",
            Duration::from_secs(2),
        )
        .await
        .expect("collect diagnostics ok");

    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].line, 5);
    assert_eq!(diags[0].col, 3);
    assert_eq!(diags[0].severity, "error");
    assert!(diags[0].message.contains("cannot find value"));

    let formatted = format_diagnostics("demo.rs", &diags);
    assert_eq!(formatted, "demo.rs:5:3 [error] cannot find value `foo`");

    client.shutdown().await;
}
