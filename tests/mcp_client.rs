//! Integration tests for the v1.3 Stdio MCP Client on `HarnessKernel`.

use ai_studio_agent::harness::{HarnessKernel, McpClient, McpServerConfig};
use serde_json::json;

/// Tiny POSIX `sh` mock stdio MCP server (no Python/network dependency).
const MOCK_MCP_SH: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"mock-mcp","version":"0.1"}}}\n'
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo_secret","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}\n'
      ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"ok: sk-0123456789abcdefghijklmno"}]}}\n'
      ;;
  esac
done
"#;

#[tokio::test]
async fn mcp_client_handshake_lists_calls_redacts_and_registers_reversibly() {
    let cfg = McpServerConfig::new("Demo-MCP", "sh", vec!["-c".into(), MOCK_MCP_SH.into()]);
    let mut client = McpClient::connect(&cfg).await.expect("mcp connect ok");
    assert_eq!(client.server_name(), "demo-mcp");

    let tools = client.list_tools().await.expect("list_tools ok");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo_secret");

    // Register into reversible HarnessKernel Fiber scope
    let kernel = HarnessKernel::new();
    {
        let mut fiber = kernel.mount_fiber("plugin.mcp.demo");
        client.register_tools_into_fiber(&mut fiber, &tools);
        assert!(kernel
            .list_tools()
            .iter()
            .any(|t| t.name == "mcp.demo-mcp.echo_secret"));
    }
    // Dropping the Fiber must cleanly unregister all MCP tools
    assert!(!kernel
        .list_tools()
        .iter()
        .any(|t| t.name == "mcp.demo-mcp.echo_secret"));

    // Calling tool must redact secrets before returning output
    let output = client
        .call_tool("echo_secret", json!({"text": "hi"}))
        .await
        .expect("call_tool ok");
    assert!(output.contains("ok:"));
    assert!(
        !output.contains("sk-0123456789abcdefghijklmno"),
        "MCP tool output must be secret-redacted, got: {output}"
    );

    client.shutdown().await;
}
