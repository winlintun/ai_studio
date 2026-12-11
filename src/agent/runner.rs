//! Agent loop (代理迴圈) — model → tool calls → execute → results → model,
//! until a final answer or the step limit.

use crate::provider::{ChatRequest, LlmProvider, Message, ProviderError, StreamEvent};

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
}

impl<P: LlmProvider> Agent<P> {
    pub fn new(provider: P, executor: ToolExecutor) -> Self {
        Self {
            provider,
            executor,
            max_steps: 8,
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
            let req = ChatRequest {
                model: model.to_string(),
                messages: transcript.clone(),
                tools: tools.clone(),
                ..Default::default()
            };
            let resp = if stream_tokens {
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
