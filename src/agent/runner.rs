//! Agent loop (代理迴圈) — model → tool calls → execute → results → model,
//! until a final answer or the step limit.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::harness::{ToolCallContext, ToolPipeline};
use crate::provider::{
    next_call_id, ChatRequest, LlmProvider, Message, ProviderError, StreamEvent, ToolCall,
};

use super::tools::{ToolError, ToolExecutor};

/// Execution mode for the agent loop (v0.5 — Ask / Plan / Agent / Goal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// Read-only exploration and Q&A (`read_file`, `list_dir` only).
    Ask,
    /// Plan-driven design mode (read-only tools + structured implementation plan).
    Plan,
    /// Autonomous coding mode (all workspace tools enabled).
    #[default]
    Agent,
    /// Goal-driven mode (all tools + iterate and verify with tests before finishing).
    Goal,
}

impl AgentMode {
    pub fn label(self) -> &'static str {
        match self {
            AgentMode::Ask => "Ask",
            AgentMode::Plan => "Plan",
            AgentMode::Agent => "Agent",
            AgentMode::Goal => "Goal",
        }
    }

    /// True when mutating tools (`write_file`, `edit_file`, `execute`) are blocked.
    pub fn is_read_only(self) -> bool {
        matches!(self, AgentMode::Ask | AgentMode::Plan)
    }

    /// Extra system instruction appended for mode discipline.
    pub fn system_hint(self) -> &'static str {
        match self {
            AgentMode::Ask => {
                " Mode: ASK (read-only). Answer questions using read_file and list_dir only; do not modify files."
            }
            AgentMode::Plan => {
                " Mode: PLAN (read-only). Inspect the workspace and output a concise, ordered implementation plan; do not modify files."
            }
            AgentMode::Agent => {
                " Mode: AGENT. Complete the entire task end-to-end using tools; do not stop halfway or only describe a plan."
            }
            AgentMode::Goal => {
                " Mode: GOAL-DRIVEN. Plan, implement all required changes, run tests/checks via execute, fix any failures, and only finish after everything passes."
            }
        }
    }
}

/// One executed tool call, kept for UI inspection (步驟日誌).
#[derive(Debug, Clone)]
pub struct StepLog {
    pub step: usize,
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub result: String,
}

/// Final transcript after a completed run.
#[derive(Debug, Clone)]
pub struct AgentOutcome {
    pub final_text: String,
    pub steps: Vec<StepLog>,
    pub messages: Vec<Message>,
}

/// Result of asking a [`ToolApprovalHook`] whether one tool call may run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOutcome {
    pub allowed: bool,
    /// Human-readable reason shown to the model when the call is denied.
    pub reason: Option<String>,
}

impl ApprovalOutcome {
    pub fn allow() -> Self {
        Self {
            allowed: true,
            reason: None,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            allowed: false,
            reason: Some(reason.into()),
        }
    }
}

/// Interactive approval gate consulted before each tool call.
///
/// This is the CLI's hook into the agent loop: it can prompt over a channel
/// while the loop awaits. When no hook is attached the loop keeps its
/// existing behaviour (tools always run).
#[async_trait::async_trait]
pub trait ToolApprovalHook: Send + Sync {
    async fn approve(&self, tool_name: &str, arguments: &serde_json::Value) -> ApprovalOutcome;
}

/// Configuration for an independent `/goal` verifier loop (v2.0 M1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalVerifyConfig {
    /// Shell verification command run through the sandboxed `ToolExecutor`
    /// after each agent pass (e.g. `cargo test`, `pytest`, `test -f done.txt`).
    pub verify_command: String,
    /// Maximum agent + verify rounds before stopping.
    pub max_verify_rounds: usize,
}

impl GoalVerifyConfig {
    pub fn new(verify_command: impl Into<String>, max_verify_rounds: usize) -> Self {
        Self {
            verify_command: verify_command.into(),
            max_verify_rounds: max_verify_rounds.max(1),
        }
    }
}

/// Result of [`Agent::run_until_verified`].
#[derive(Debug, Clone)]
pub struct GoalVerifyOutcome {
    pub outcome: AgentOutcome,
    pub verified: bool,
    pub rounds: usize,
    pub last_verify_output: String,
}

/// Errors from the agent loop.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("max steps exceeded ({0}) — the model kept calling tools without finishing")]
    MaxStepsExceeded(usize),
}

/// Live progress events emitted by [`Agent::run_with_events`] / [`Agent::run_streaming`].
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Incremental assistant text token (emitted by [`Agent::run_streaming`]).
    Token(String),
    StepStarted {
        step: usize,
        tool_name: String,
        arguments: serde_json::Value,
    },
    StepDone {
        step: usize,
        tool_name: String,
        arguments: serde_json::Value,
        result: String,
    },
    /// Final answer with the full expanded transcript (for persistence/continuation).
    Finished {
        final_text: String,
        messages: Vec<Message>,
    },
    /// Non-fatal runtime notices surfaced in the chat (e.g. history save failure).
    Notice(String),
    /// Loop failure (bridge fills this in); never emitted by the loop itself.
    Failed { error: String },
}

/// Runs the tool-call loop against any [`LlmProvider`] with a sandboxed [`ToolExecutor`].
pub struct Agent<P: LlmProvider> {
    pub provider: P,
    pub executor: ToolExecutor,
    /// Maximum model round-trips per run.
    pub max_steps: usize,
    /// Parse JSON tool-call blocks from `resp.content` when native `tool_calls`
    /// are empty (v0.4 item 6 — small local model compatibility).
    pub json_tool_fallback: bool,
    /// Approximate token budget per model call (0 = unlimited, v0.4 item 7).
    pub max_context_tokens: usize,
    /// Execution mode controlling read-only vs full tool access (v0.5).
    pub mode: AgentMode,
    /// Optional unified middleware tool pipeline (v1.0 — policy, redaction, cap, events).
    pub pipeline: Option<Arc<ToolPipeline>>,
    /// Optional interactive approval gate consulted before each tool call.
    pub approval: Option<Arc<dyn ToolApprovalHook>>,
}

impl<P: LlmProvider> Agent<P> {
    pub fn new(provider: P, executor: ToolExecutor) -> Self {
        Self {
            provider,
            executor,
            max_steps: 8,
            json_tool_fallback: true,
            max_context_tokens: 0,
            mode: AgentMode::Agent,
            pipeline: None,
            approval: None,
        }
    }

    /// Attach an interactive approval gate (used by the terminal CLI).
    pub fn with_approval(mut self, approval: Arc<dyn ToolApprovalHook>) -> Self {
        self.approval = Some(approval);
        self
    }

    /// Attach a live [`ToolPipeline`] so every tool call runs through the
    /// middleware chain (Policy → Dispatch → Secret Redaction → Cap → Events).
    pub fn with_pipeline(mut self, pipeline: Arc<ToolPipeline>) -> Self {
        self.pipeline = Some(pipeline);
        self
    }

    /// Run the loop until a final answer (no tool calls) or [`AgentError::MaxStepsExceeded`].
    ///
    /// Tool *failures* are reported back to the model as `[tool error]` messages
    /// instead of aborting the run. This variant emits no events.
    pub async fn run(&self, model: &str, messages: &[Message]) -> Result<AgentOutcome, AgentError> {
        self.run_inner(model, messages, None, false).await
    }

    /// Run the agent in a verifiable `/goal` loop (v2.0 M1): after each pass, runs
    /// `cfg.verify_command` independently through `self.executor` (inheriting the
    /// configured sandbox, policy, timeout, and output cap). If verification fails,
    /// feeds the verifier output back into the transcript and iterates until it
    /// passes or `cfg.max_verify_rounds` is reached.
    pub async fn run_until_verified(
        &self,
        model: &str,
        messages: &[Message],
        cfg: &GoalVerifyConfig,
    ) -> Result<GoalVerifyOutcome, AgentError> {
        let mut transcript = messages.to_vec();
        let mut all_steps: Vec<StepLog> = Vec::new();
        let rounds_limit = cfg.max_verify_rounds.max(1);

        for round in 1..=rounds_limit {
            let outcome = self.run(model, &transcript).await?;
            all_steps.extend(outcome.steps.clone());
            transcript = outcome.messages.clone();

            let verify_res = self
                .executor
                .execute(
                    "execute",
                    &serde_json::json!({ "command": cfg.verify_command }),
                )
                .await;

            let (passed, output) = match verify_res {
                Ok(out) => {
                    let ok = !out.contains("\n[exit ") && !out.starts_with("[exit ");
                    (ok, out)
                }
                Err(e) => (false, format!("[verifier error: {e}]")),
            };

            if passed {
                return Ok(GoalVerifyOutcome {
                    outcome: AgentOutcome {
                        final_text: outcome.final_text,
                        steps: all_steps,
                        messages: transcript,
                    },
                    verified: true,
                    rounds: round,
                    last_verify_output: output,
                });
            }

            if round == rounds_limit {
                return Ok(GoalVerifyOutcome {
                    outcome: AgentOutcome {
                        final_text: outcome.final_text,
                        steps: all_steps,
                        messages: transcript,
                    },
                    verified: false,
                    rounds: round,
                    last_verify_output: output,
                });
            }

            transcript.push(Message::user(format!(
                "Independent verification command `{}` failed on round {round}/{rounds_limit}:\n{output}\n\nPlease fix the remaining issue and finish the task.",
                cfg.verify_command
            )));
        }

        unreachable!("rounds_limit >= 1 guarantees loop returns inside body")
    }

    /// Like [`Agent::run`] but streams live step [`AgentEvent`]s as work happens.
    pub async fn run_with_events(
        &self,
        model: &str,
        messages: &[Message],
        events: &tokio::sync::mpsc::Sender<AgentEvent>,
    ) -> Result<AgentOutcome, AgentError> {
        self.run_inner(model, messages, Some(events), false).await
    }

    /// Like [`Agent::run_with_events`] but also streams live [`AgentEvent::Token`]
    /// deltas from [`LlmProvider::chat_stream`].
    pub async fn run_streaming(
        &self,
        model: &str,
        messages: &[Message],
        events: &tokio::sync::mpsc::Sender<AgentEvent>,
    ) -> Result<AgentOutcome, AgentError> {
        self.run_inner(model, messages, Some(events), true).await
    }

    /// Send one event if an event channel is attached.
    ///
    /// Uses `send().await` so events survive backpressure (error.md 2.6);
    /// a dropped receiver is not an error — the run continues.
    async fn emit(events: Option<&tokio::sync::mpsc::Sender<AgentEvent>>, event: AgentEvent) {
        if let Some(ev) = events {
            let _ = ev.send(event).await;
        }
    }

    /// Ask the optional approval hook; returns the denial reason when blocked.
    async fn approval_denial(&self, tc: &ToolCall) -> Option<String> {
        let hook = self.approval.as_ref()?;
        let decision = hook.approve(&tc.name, &tc.arguments).await;
        if decision.allowed {
            None
        } else {
            Some(
                decision
                    .reason
                    .unwrap_or_else(|| "denied by approval policy".into()),
            )
        }
    }

    async fn run_inner(
        &self,
        model: &str,
        messages: &[Message],
        events: Option<&tokio::sync::mpsc::Sender<AgentEvent>>,
        stream_tokens: bool,
    ) -> Result<AgentOutcome, AgentError> {
        let tools: Vec<_> = if self.mode.is_read_only() {
            ToolExecutor::specs()
                .into_iter()
                .filter(|t| matches!(t.name.as_str(), "read_file" | "list_dir"))
                .collect()
        } else {
            ToolExecutor::specs()
        };
        let mut transcript = messages.to_vec();
        let mut steps: Vec<StepLog> = Vec::new();

        for step in 1..=self.max_steps {
            let outbound_messages = if self.max_context_tokens > 0 {
                trim_to_budget(&transcript, self.max_context_tokens)
            } else {
                transcript.clone()
            };
            let req = ChatRequest {
                model: model.to_string(),
                messages: outbound_messages,
                tools: tools.clone(),
                ..Default::default()
            };
            let mut resp = if stream_tokens {
                if let Some(ev_tx) = events {
                    let (tok_tx, mut tok_rx) = tokio::sync::mpsc::channel::<StreamEvent>(64);
                    let chat_fut = self.provider.chat_stream(&req, tok_tx);
                    let fwd_fut = async {
                        while let Some(StreamEvent::Token(delta)) = tok_rx.recv().await {
                            let _ = ev_tx.send(AgentEvent::Token(delta)).await;
                        }
                    };
                    let (res, ()) = tokio::join!(chat_fut, fwd_fut);
                    res?
                } else {
                    self.provider.chat(&req).await?
                }
            } else {
                self.provider.chat(&req).await?
            };

            // v0.4: JSON-protocol fallback for small models without native tool calls.
            if resp.tool_calls.is_empty() && self.json_tool_fallback {
                let parsed = parse_json_tool_calls(&resp.content);
                if !parsed.is_empty() {
                    resp.tool_calls = parsed;
                }
            }

            // No tool calls → final answer.
            if resp.tool_calls.is_empty() {
                transcript.push(Message::assistant(resp.content.clone()));
                // `send().await` — Finished must survive channel backpressure
                // and is never silently dropped (error.md 2.6).
                Self::emit(
                    events,
                    AgentEvent::Finished {
                        final_text: resp.content.clone(),
                        messages: transcript.clone(),
                    },
                )
                .await;
                return Ok(AgentOutcome {
                    final_text: resp.content,
                    steps,
                    messages: transcript,
                });
            }

            // Record the assistant's tool-call message, then run each call.
            transcript.push(Message::assistant_tool_calls(
                resp.content.clone(),
                resp.tool_calls.clone(),
            ));
            for tc in &resp.tool_calls {
                Self::emit(
                    events,
                    AgentEvent::StepStarted {
                        step,
                        tool_name: tc.name.clone(),
                        arguments: tc.arguments.clone(),
                    },
                )
                .await;
                let result = if self.mode.is_read_only()
                    && !matches!(tc.name.as_str(), "read_file" | "list_dir")
                {
                    format!(
                        "[tool error] `{}` is disabled in {} (read-only) mode",
                        tc.name,
                        self.mode.label()
                    )
                } else if let Some(denial) = self.approval_denial(tc).await {
                    format!("[tool error] tool call denied: {denial}")
                } else if let Some(pipeline) = &self.pipeline {
                    let mut call_ctx = ToolCallContext::new(tc.name.clone(), tc.arguments.clone());
                    let executor = &self.executor;
                    match pipeline
                        .execute(&mut call_ctx, |c| {
                            let name = c.tool_name.clone();
                            let args = c.arguments.clone();
                            async move {
                                executor.execute(&name, &args).await.map_err(|e| match e {
                                    ToolError::UnknownTool(t) => format!("unknown tool: {t}"),
                                    other => other.to_string(),
                                })
                            }
                        })
                        .await
                    {
                        Ok(out) => out,
                        Err(e) => format!("[tool error] {e}"),
                    }
                } else {
                    match self.executor.execute(&tc.name, &tc.arguments).await {
                        Ok(out) => out,
                        Err(ToolError::UnknownTool(t)) => format!("[tool error] unknown tool: {t}"),
                        Err(e) => format!("[tool error] {e}"),
                    }
                };
                steps.push(StepLog {
                    step,
                    tool_name: tc.name.clone(),
                    arguments: tc.arguments.clone(),
                    result: result.clone(),
                });
                transcript.push(Message::tool_result(tc.id.clone(), result.clone()));
                Self::emit(
                    events,
                    AgentEvent::StepDone {
                        step,
                        tool_name: tc.name.clone(),
                        arguments: tc.arguments.clone(),
                        result,
                    },
                )
                .await;
            }
        }

        Err(AgentError::MaxStepsExceeded(self.max_steps))
    }
}

/// Extract structured JSON tool calls from assistant text when a small local
/// model does not support native OpenAI/Ollama tool calling (v0.4 item 6).
///
/// Supports fenced ```` ```json ... ``` ```` blocks or a bare JSON object with
/// `{"name": "...", "arguments": {...}}`, `{"tool_call": {...}}`, or
/// `{"tool_calls": [...]}`.
pub fn parse_json_tool_calls(content: &str) -> Vec<ToolCall> {
    let mut candidates: Vec<&str> = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body_start = after.find('\n').map(|n| n + 1).unwrap_or(0);
        let body = &after[body_start..];
        if let Some(end) = body.find("```") {
            candidates.push(body[..end].trim());
            rest = &body[end + 3..];
        } else {
            break;
        }
    }
    if candidates.is_empty() {
        let trimmed = content.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            candidates.push(trimmed);
        }
    }

    let mut out = Vec::new();
    for raw in candidates {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
            continue;
        };
        if let Some(arr) = v.get("tool_calls").and_then(|x| x.as_array()) {
            for item in arr {
                if let Some(tc) = value_to_tool_call(item) {
                    out.push(tc);
                }
            }
        } else if let Some(inner) = v.get("tool_call") {
            if let Some(tc) = value_to_tool_call(inner) {
                out.push(tc);
            }
        } else if let Some(tc) = value_to_tool_call(&v) {
            out.push(tc);
        }
    }
    out
}

fn value_to_tool_call(v: &serde_json::Value) -> Option<ToolCall> {
    let name = v.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let arguments = v
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if !arguments.is_object() {
        return None;
    }
    Some(ToolCall {
        id: next_call_id(),
        name: name.to_string(),
        arguments,
    })
}

fn message_tokens(m: &Message) -> usize {
    let mut chars = m.content.len();
    for tc in &m.tool_calls {
        chars += tc.name.len() + tc.arguments.to_string().len();
    }
    chars.div_ceil(4) + 6
}

/// Approximate token count (~4 chars/token + per-message framing overhead)
/// for local model context-window budgeting (v0.4 item 7).
pub fn approximate_tokens(messages: &[Message]) -> usize {
    messages.iter().map(message_tokens).sum()
}

/// Trim a transcript to fit within `max_tokens` in O(n) time (v0.4 item 7 / Round 4 P-8):
/// 1. Preserves any leading `Role::System` message (stable prefix for KV cache).
/// 2. First summarizes the oldest `Role::Tool` outputs.
/// 3. If still over budget, drops the oldest non-system turns while keeping the
///    latest message intact.
pub fn trim_to_budget(messages: &[Message], max_tokens: usize) -> Vec<Message> {
    use crate::provider::Role;
    if max_tokens == 0 {
        return messages.to_vec();
    }
    let mut total: usize = messages.iter().map(message_tokens).sum();
    if total <= max_tokens {
        return messages.to_vec();
    }
    let mut trimmed = messages.to_vec();
    // Phase 1: summarize oldest tool outputs first (O(n) running total).
    for msg in &mut trimmed {
        if total <= max_tokens {
            return trimmed;
        }
        if msg.role == Role::Tool && msg.content.len() > 80 {
            let before = message_tokens(msg);
            msg.content = "[trimmed earlier tool output to fit context budget]".into();
            let after = message_tokens(msg);
            total = total.saturating_sub(before).saturating_add(after);
        }
    }
    // Phase 2: drop oldest non-system messages (preserving index 0 if System
    // and always keeping the last message), dropping any immediately following
    // `Role::Tool` results with their preceding assistant tool-call so tool
    // messages are never orphaned (R5-B1).
    let start_idx = usize::from(trimmed.first().is_some_and(|m| m.role == Role::System));
    let mut drop_count = 0usize;
    let max_droppable = trimmed.len().saturating_sub(start_idx + 1);
    while total > max_tokens && drop_count < max_droppable {
        total = total.saturating_sub(message_tokens(&trimmed[start_idx + drop_count]));
        drop_count += 1;
        while drop_count < max_droppable && trimmed[start_idx + drop_count].role == Role::Tool {
            total = total.saturating_sub(message_tokens(&trimmed[start_idx + drop_count]));
            drop_count += 1;
        }
    }
    if drop_count > 0 {
        trimmed.drain(start_idx..start_idx + drop_count);
    }
    trimmed
}

/// Expand `@path/to/file` (also `@[path]`, `@./path`, `(@path)`, trailing `.`,
/// and `@dir` directory mentions) in a user prompt through the sandboxed [`ToolExecutor`].
/// Returns `(expanded_prompt, attached_paths, missing_paths)`.
pub async fn expand_file_mentions_detailed(
    input: &str,
    executor: &ToolExecutor,
) -> (String, Vec<String>, Vec<String>) {
    let mut attached_blocks = Vec::new();
    let mut attached_paths = Vec::new();
    let mut missing_paths = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for token in input.split_whitespace() {
        let stripped_left = token.trim_start_matches(['(', '[', '"', '\'']);
        let Some(after_at) = stripped_left.strip_prefix('@') else {
            continue;
        };
        let trimmed_outer = after_at.trim_end_matches(|c: char| {
            matches!(c, ',' | ';' | ':' | '?' | '!' | ')' | '"' | '\'')
        });
        let raw = trimmed_outer
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(trimmed_outer);
        let cleaned = raw
            .trim_matches(|c: char| {
                matches!(c, ',' | ';' | ':' | '?' | '!' | ')' | ']' | '"' | '\'')
            })
            .trim_end_matches('.')
            .trim_start_matches("./");
        if cleaned.is_empty() || !seen.insert(cleaned.to_string()) {
            continue;
        }
        let args = serde_json::json!({"path": cleaned});
        if let Ok(content) = executor.execute("read_file", &args).await {
            attached_blocks.push(format!("\n\n--- @{cleaned} ---\n{content}"));
            attached_paths.push(cleaned.to_string());
        } else if let Ok(listing) = executor.execute("list_dir", &args).await {
            attached_blocks.push(format!("\n\n--- @{cleaned}/ (directory) ---\n{listing}"));
            attached_paths.push(format!("{cleaned}/"));
        } else {
            missing_paths.push(cleaned.to_string());
        }
    }

    if attached_blocks.is_empty() {
        (input.to_string(), attached_paths, missing_paths)
    } else {
        let mut out = input.to_string();
        for block in attached_blocks {
            out.push_str(&block);
        }
        (out, attached_paths, missing_paths)
    }
}

/// Expand `@path/to/file` mentions in a user prompt by reading each referenced
/// file through the sandboxed [`ToolExecutor`] (v0.5 — `conversation-input`).
/// Escapes outside the workspace or missing files are safely ignored.
pub async fn expand_file_mentions(input: &str, executor: &ToolExecutor) -> String {
    expand_file_mentions_detailed(input, executor).await.0
}
