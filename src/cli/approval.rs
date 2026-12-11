//! Approval plumbing for the terminal agent.
//!
//! The agent loop runs on a tokio task; an [`InteractiveApproval`] sends a
//! request to the REPL over the same event channel and awaits a oneshot reply.
//! Headless runs use [`PolicyApproval`], which never blocks.

use std::sync::{Arc, Mutex};

use crate::agent::runner::{AgentEvent, ApprovalOutcome, ToolApprovalHook};
use crate::agent::sandbox::{ApprovalDecision, ApprovalMode};
use crate::agent::tools::is_command_destructive;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

/// Events consumed by the REPL's event loop.
pub enum CliEvent {
    Agent(AgentEvent),
    Approval(ApprovalRequest),
}

/// A pending decision the REPL must answer on the main thread.
pub struct ApprovalRequest {
    pub tool_name: String,
    pub arguments: Value,
    pub reply: oneshot::Sender<ApprovalOutcome>,
}

/// Shared, mutable approval mode (the REPL can upgrade it to YOLO with "always").
pub type SharedApprovalMode = Arc<Mutex<ApprovalMode>>;

pub fn shared_mode(mode: ApprovalMode) -> SharedApprovalMode {
    Arc::new(Mutex::new(mode))
}

pub fn get_mode(shared: &SharedApprovalMode) -> ApprovalMode {
    *shared.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn set_mode(shared: &SharedApprovalMode, mode: ApprovalMode) {
    *shared.lock().unwrap_or_else(|p| p.into_inner()) = mode;
}

/// True when a tool call is a destructive shell command (nudge, not boundary).
pub fn is_destructive(tool_name: &str, arguments: &Value) -> bool {
    if tool_name != "execute" {
        return false;
    }
    arguments
        .get("command")
        .and_then(Value::as_str)
        .map(is_command_destructive)
        .unwrap_or(false)
}

/// Evaluate the mode without prompting; `None` means "ask the user".
pub fn pending_confirmation(
    mode: ApprovalMode,
    tool_name: &str,
    arguments: &Value,
) -> Option<ApprovalOutcome> {
    match mode.decide(tool_name, is_destructive(tool_name, arguments)) {
        ApprovalDecision::Allow => Some(ApprovalOutcome::allow()),
        ApprovalDecision::Deny => Some(ApprovalOutcome::deny(format!(
            "`{tool_name}` denied by {} approval mode",
            mode.label()
        ))),
        ApprovalDecision::RequireConfirmation => None,
    }
}

/// Approval hook that asks the REPL over a channel.
pub struct InteractiveApproval {
    mode: SharedApprovalMode,
    tx: mpsc::Sender<CliEvent>,
}

impl InteractiveApproval {
    pub fn new(mode: SharedApprovalMode, tx: mpsc::Sender<CliEvent>) -> Self {
        Self { mode, tx }
    }
}

#[async_trait::async_trait]
impl ToolApprovalHook for InteractiveApproval {
    async fn approve(&self, tool_name: &str, arguments: &Value) -> ApprovalOutcome {
        if let Some(decision) = pending_confirmation(get_mode(&self.mode), tool_name, arguments) {
            return decision;
        }
        let (reply, answer) = oneshot::channel();
        let request = ApprovalRequest {
            tool_name: tool_name.to_string(),
            arguments: arguments.clone(),
            reply,
        };
        if self.tx.send(CliEvent::Approval(request)).await.is_err() {
            return ApprovalOutcome::deny("approval UI is no longer available");
        }
        match answer.await {
            Ok(outcome) => outcome,
            Err(_) => ApprovalOutcome::deny("approval prompt was cancelled"),
        }
    }
}

/// Non-interactive approval: confirmation-required calls are denied with a
/// hint instead of blocking forever.
pub struct PolicyApproval {
    mode: ApprovalMode,
}

impl PolicyApproval {
    pub fn new(mode: ApprovalMode) -> Self {
        Self { mode }
    }
}

#[async_trait::async_trait]
impl ToolApprovalHook for PolicyApproval {
    async fn approve(&self, tool_name: &str, arguments: &Value) -> ApprovalOutcome {
        if let Some(decision) = pending_confirmation(self.mode, tool_name, arguments) {
            return decision;
        }
        ApprovalOutcome::deny(format!(
            "`{tool_name}` needs confirmation, but headless mode cannot prompt — rerun with --yolo or --approval yolo"
        ))
    }
}
