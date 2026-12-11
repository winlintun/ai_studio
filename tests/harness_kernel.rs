use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use ai_studio_agent::agent::sandbox::{ToolDecision, ToolPolicyMatrix};
use ai_studio_agent::harness::{
    HarnessKernel, OutputCapMiddleware, PolicyMiddleware, SecretRedactionMiddleware,
    ToolCallContext, ToolPipeline,
};
use ai_studio_agent::provider::ToolSpec;
use serde_json::json;

#[test]
fn fiber_dispose_reverses_service_and_event_registrations() {
    let kernel = HarnessKernel::new();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();

    let mut fiber = kernel.mount_fiber("plugin.demo");
    fiber.register_service::<String>("demo-service-value".into());
    fiber.on_event("agent.step", move |_payload| {
        hits_clone.fetch_add(1, Ordering::SeqCst);
    });

    assert_eq!(
        kernel
            .get_service::<String>()
            .as_deref()
            .map(String::as_str),
        Some("demo-service-value")
    );
    kernel.emit("agent.step", json!({"step": 1}));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Disposing the fiber must reverse BOTH the service registration and the event listener.
    fiber.dispose();
    assert!(kernel.get_service::<String>().is_none());
    kernel.emit("agent.step", json!({"step": 2}));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "disposed listener must not fire"
    );
}

#[tokio::test]
async fn tool_pipeline_runs_policy_redaction_cap_and_emits_events() {
    let kernel = HarnessKernel::new();
    let seen_events = Arc::new(AtomicUsize::new(0));
    let seen_clone = seen_events.clone();
    let _fiber = {
        let mut f = kernel.mount_fiber("audit.listener");
        f.on_event("tool.after", move |_| {
            seen_clone.fetch_add(1, Ordering::SeqCst);
        });
        f
    };

    let mut pipeline = ToolPipeline::new(kernel.events());
    pipeline.add_middleware(Arc::new(PolicyMiddleware::new(ToolPolicyMatrix {
        write_file: ToolDecision::Deny,
        ..ToolPolicyMatrix::default()
    })));
    pipeline.add_middleware(Arc::new(SecretRedactionMiddleware));
    pipeline.add_middleware(Arc::new(OutputCapMiddleware::new(80)));

    // 1. Denied tool must be blocked before dispatch.
    let mut denied_ctx = ToolCallContext::new("write_file", json!({"path": "x.txt"}));
    let err = pipeline
        .execute(&mut denied_ctx, |_c| async { Ok("should not run".into()) })
        .await
        .unwrap_err();
    assert!(err.contains("denied by authorization policy"), "got: {err}");

    // 2. Allowed tool output has secrets redacted and length capped, and emits tool.after.
    let mut ok_ctx = ToolCallContext::new("read_file", json!({"path": "a.txt"}));
    let out = pipeline
        .execute(&mut ok_ctx, |_c| async {
            Ok(format!(
                "token=sk-1234567890abcdefghijklmnop {}",
                "x".repeat(200)
            ))
        })
        .await
        .unwrap();
    assert!(!out.contains("sk-1234567890"), "secret must be redacted");
    assert!(
        out.contains("[truncated]"),
        "oversized output must be capped"
    );
    assert_eq!(seen_events.load(Ordering::SeqCst), 1);
}

#[test]
fn tool_registry_catalog_supports_register_and_fiber_cleanup() {
    let kernel = HarnessKernel::new();
    let mut fiber = kernel.mount_fiber("plugin.custom_tool");
    fiber.register_tool(ToolSpec {
        name: "custom_ping".into(),
        description: "Ping test tool".into(),
        parameters: json!({"type": "object"}),
    });

    let specs = kernel.list_tools();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "custom_ping");

    fiber.dispose();
    assert!(
        kernel.list_tools().is_empty(),
        "disposing fiber must remove its registered tools"
    );
}

#[test]
fn harness_kernel_snapshot_reports_fibers_tools_and_events() {
    let kernel = HarnessKernel::new();
    let mut fiber = kernel.mount_fiber("core.fs");
    fiber.register_tool(ToolSpec {
        name: "read_file".into(),
        description: "Read file".into(),
        parameters: json!({"type": "object"}),
    });
    kernel.emit("lifecycle.ready", json!({"ok": true}));

    let snap = kernel.snapshot();
    assert!(snap.active_fibers.contains(&"core.fs".to_string()));
    assert!(snap.registered_tools.contains(&"read_file".to_string()));
    assert!(snap.recent_events.iter().any(|e| e == "lifecycle.ready"));
}
