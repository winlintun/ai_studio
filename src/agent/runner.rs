//! Agent loop (代理迴圈) — model → tool calls → execute → results → model,
//! until a final answer or the step limit.

use crate::provider::{
    next_call_id, ChatRequest, LlmProvider, Message, ProviderError, StreamEvent, ToolCall,
};

use super::tools::{ToolError, ToolExecutor};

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
}

impl<P: LlmProvider> Agent<P> {
    pub fn new(provider: P, executor: ToolExecutor) -> Self {
        Self {
            provider,
            executor,
            max_steps: 8,
            json_tool_fallback: true,
            max_context_tokens: 0,
        }
    }

    /// Run the loop until a final answer (no tool calls) or [`AgentError::MaxStepsExceeded`].
    ///
    /// Tool *failures* are reported back to the model as `[tool error]` messages
    /// instead of aborting the run. This variant emits no events.
    pub async fn run(&self, model: &str, messages: &[Message]) -> Result<AgentOutcome, AgentError> {
        self.run_inner(model, messages, None, false).await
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

    async fn run_inner(
        &self,
        model: &str,
        messages: &[Message],
        events: Option<&tokio::sync::mpsc::Sender<AgentEvent>>,
        stream_tokens: bool,
    ) -> Result<AgentOutcome, AgentError> {
        let tools = ToolExecutor::specs();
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
                let result = match self.executor.execute(&tc.name, &tc.arguments).await {
                    Ok(out) => out,
                    Err(ToolError::UnknownTool(t)) => format!("[tool error] unknown tool: {t}"),
                    Err(e) => format!("[tool error] {e}"),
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
    // and always keeping the last message).
    let start_idx = usize::from(trimmed.first().is_some_and(|m| m.role == Role::System));
    let mut drop_count = 0usize;
    let max_droppable = trimmed.len().saturating_sub(start_idx + 1);
    while total > max_tokens && drop_count < max_droppable {
        total = total.saturating_sub(message_tokens(&trimmed[start_idx + drop_count]));
        drop_count += 1;
    }
    if drop_count > 0 {
        trimmed.drain(start_idx..start_idx + drop_count);
    }
    trimmed
}
