//! Unified Tool Execution Pipeline (`tool-execution-pipeline`).
//!
//! Routes tool invocations through composable `before` / `after` middleware
//! stages: Policy enforcement → Dispatch → Secret redaction → Output cap → Audit events.

use std::future::Future;
use std::sync::Arc;

use serde_json::{json, Value};

use super::kernel::EventBus;
use crate::agent::history::redact_secrets;
use crate::agent::sandbox::ToolPolicyMatrix;

/// Mutable context passed through middleware stages for one tool invocation.
#[derive(Debug, Clone)]
pub struct ToolCallContext {
    pub tool_name: String,
    pub arguments: Value,
}

impl ToolCallContext {
    pub fn new(tool_name: impl Into<String>, arguments: Value) -> Self {
        Self {
            tool_name: tool_name.into(),
            arguments,
        }
    }
}

/// Composable middleware hook around tool execution.
pub trait ToolMiddleware: Send + Sync {
    fn name(&self) -> &'static str;

    /// Runs before dispatch; returning `Err(reason)` short-circuits execution.
    fn before(&self, _ctx: &mut ToolCallContext) -> Result<(), String> {
        Ok(())
    }

    /// Runs after dispatch on the tool's textual output.
    fn after(&self, _ctx: &ToolCallContext, _output: &mut String) {}
}

/// Enforces [`ToolPolicyMatrix`] before any tool executes.
pub struct PolicyMiddleware {
    policy: ToolPolicyMatrix,
}

impl PolicyMiddleware {
    pub fn new(policy: ToolPolicyMatrix) -> Self {
        Self { policy }
    }
}

impl ToolMiddleware for PolicyMiddleware {
    fn name(&self) -> &'static str {
        "policy"
    }

    fn before(&self, ctx: &mut ToolCallContext) -> Result<(), String> {
        self.policy.check_tool(&ctx.tool_name, &ctx.arguments)
    }
}

/// Redacts secrets from tool output before it reaches the LLM or persistence.
pub struct SecretRedactionMiddleware;

impl ToolMiddleware for SecretRedactionMiddleware {
    fn name(&self) -> &'static str {
        "secret_redaction"
    }

    fn after(&self, _ctx: &ToolCallContext, output: &mut String) {
        *output = redact_secrets(output);
    }
}

/// Caps tool output size to prevent context blowup.
pub struct OutputCapMiddleware {
    max_bytes: usize,
}

impl OutputCapMiddleware {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(32),
        }
    }
}

impl ToolMiddleware for OutputCapMiddleware {
    fn name(&self) -> &'static str {
        "output_cap"
    }

    fn after(&self, _ctx: &ToolCallContext, output: &mut String) {
        if output.len() > self.max_bytes {
            let marker = "\n[truncated]";
            let budget = self.max_bytes.saturating_sub(marker.len());
            let mut end = budget.min(output.len());
            while end > 0 && !output.is_char_boundary(end) {
                end -= 1;
            }
            output.truncate(end);
            output.push_str(marker);
        }
    }
}

/// Centralized middleware pipeline with lifecycle event emission.
pub struct ToolPipeline {
    events: Arc<EventBus>,
    middlewares: Vec<Arc<dyn ToolMiddleware>>,
}

impl ToolPipeline {
    pub fn new(events: Arc<EventBus>) -> Self {
        Self {
            events,
            middlewares: Vec::new(),
        }
    }

    pub fn add_middleware(&mut self, mw: Arc<dyn ToolMiddleware>) {
        self.middlewares.push(mw);
    }

    pub fn middleware_names(&self) -> Vec<&'static str> {
        self.middlewares.iter().map(|m| m.name()).collect()
    }

    /// Run `before` hooks → `dispatch` → `after` hooks (reverse order), emitting
    /// `tool.before`, `tool.denied`, and `tool.after` lifecycle events.
    pub async fn execute<F, Fut>(
        &self,
        ctx: &mut ToolCallContext,
        dispatch: F,
    ) -> Result<String, String>
    where
        F: FnOnce(&ToolCallContext) -> Fut,
        Fut: Future<Output = Result<String, String>>,
    {
        self.events
            .emit("tool.before", json!({"tool": ctx.tool_name}));
        for mw in &self.middlewares {
            if let Err(reason) = mw.before(ctx) {
                self.events.emit(
                    "tool.denied",
                    json!({"tool": ctx.tool_name, "middleware": mw.name(), "reason": reason}),
                );
                return Err(reason);
            }
        }

        let mut output = dispatch(ctx).await?;
        for mw in self.middlewares.iter().rev() {
            mw.after(ctx, &mut output);
        }
        self.events.emit(
            "tool.after",
            json!({"tool": ctx.tool_name, "bytes": output.len()}),
        );
        Ok(output)
    }
}
