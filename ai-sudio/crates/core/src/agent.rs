use crate::config::ApprovalMode;
use crate::protocol::{
    AgentEvent, ApprovalDecision, CoreResult, Message, PendingApproval, ProviderChunk, Role,
    ToolCall,
};
use crate::provider::LlmProvider;
use crate::session::SessionStore;
use crate::tools::{ToolExecutor, ToolRisk};
use async_trait::async_trait;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::mpsc;

#[async_trait]
pub trait ApprovalHook: Send + Sync {
    async fn request_approval(&self, pending: PendingApproval) -> ApprovalDecision;
}

/// Non-interactive approval hook used for headless runs or tests.
pub struct PolicyApprovalHook {
    pub allow_all: bool,
}

#[async_trait]
impl ApprovalHook for PolicyApprovalHook {
    async fn request_approval(&self, _pending: PendingApproval) -> ApprovalDecision {
        if self.allow_all {
            ApprovalDecision::AllowOnce
        } else {
            ApprovalDecision::Deny {
                feedback: Some("Denied by non-interactive policy".into()),
            }
        }
    }
}

/// Expand `@relative/file` mentions in a user prompt using workspace-contained reads.
pub fn expand_at_mentions(workspace: &Path, prompt: &str, max_bytes_per_file: usize) -> String {
    let mut attachments = Vec::new();
    let mut seen = HashSet::new();

    for token in prompt.split_whitespace() {
        if let Some(raw_path) = token.strip_prefix('@') {
            let trimmed =
                raw_path.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ')' | ']' | '"'));
            if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
                continue;
            }
            if let Ok(content) = crate::tools::fs::read_workspace_file(
                workspace,
                trimmed,
                None,
                None,
                max_bytes_per_file,
            ) {
                attachments.push(format!(
                    "\n<attached_file path=\"{trimmed}\">\n{content}\n</attached_file>"
                ));
            }
        }
    }

    if attachments.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n{}", attachments.join("\n"))
    }
}

pub struct AgentRunner {
    pub provider: Arc<dyn LlmProvider>,
    pub model: String,
    pub executor: ToolExecutor,
    pub approval_mode: ApprovalMode,
    pub max_turns: usize,
    pub system_prompt: String,
}

impl AgentRunner {
    pub fn default_system_prompt(workspace: &Path) -> String {
        format!(
            "You are AI Studio v2, a focused Rust-powered coding agent working in workspace '{}'. \
             Use tools to inspect files, make minimal targeted edits, and verify your changes.",
            workspace.display()
        )
    }

    pub async fn run_turn(
        &self,
        session_store: &SessionStore,
        session_id: &str,
        user_prompt: &str,
        approval_hook: Arc<dyn ApprovalHook>,
        event_tx: mpsc::Sender<AgentEvent>,
    ) -> CoreResult<String> {
        let mut history = session_store.load(session_id)?;
        if history.is_empty() || history.first().map(|m| &m.role) != Some(&Role::System) {
            let sys = Message::system(&self.system_prompt);
            session_store.append(session_id, &sys)?;
            history.insert(0, sys);
        }

        let expanded = expand_at_mentions(self.executor.workspace_dir(), user_prompt, 16 * 1024);
        let user_msg = Message::user(expanded);
        session_store.append(session_id, &user_msg)?;
        history.push(user_msg);

        let tool_defs = ToolExecutor::definitions();
        let hooks = crate::hooks::HookConfig::load_from_workspace(self.executor.workspace_dir());
        let mut always_allowed: HashSet<String> = HashSet::new();
        let mut final_text = String::new();

        for turn in 1..=self.max_turns.max(1) {
            let _ = event_tx.send(AgentEvent::TurnStart { turn }).await;

            let (chunk_tx, mut chunk_rx) = mpsc::channel::<ProviderChunk>(64);
            let provider = self.provider.clone();
            let model = self.model.clone();
            let req_history = history.clone();
            let req_tools = tool_defs.clone();

            let stream_task = tokio::spawn(async move {
                provider
                    .chat_stream(&model, &req_history, &req_tools, chunk_tx)
                    .await
            });

            let mut assistant_text = String::new();
            let mut assistant_thought = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut prompt_tokens = 0u64;
            let mut completion_tokens = 0u64;

            while let Some(chunk) = chunk_rx.recv().await {
                match chunk {
                    ProviderChunk::ThoughtDelta { text } => {
                        assistant_thought.push_str(&text);
                        let _ = event_tx.send(AgentEvent::ThoughtDelta { text }).await;
                    }
                    ProviderChunk::TextDelta { text } => {
                        assistant_text.push_str(&text);
                        let _ = event_tx.send(AgentEvent::TextDelta { text }).await;
                    }
                    ProviderChunk::ToolCall { call } => {
                        tool_calls.push(call);
                    }
                    ProviderChunk::Usage {
                        prompt_tokens: pt,
                        completion_tokens: ct,
                    } => {
                        prompt_tokens = pt;
                        completion_tokens = ct;
                    }
                    ProviderChunk::Done => break,
                }
            }

            if let Err(err) = stream_task
                .await
                .unwrap_or_else(|e| Err(crate::protocol::CoreError::Tool(e.to_string())))
            {
                let _ = event_tx
                    .send(AgentEvent::Error {
                        message: err.to_string(),
                    })
                    .await;
                return Err(err);
            }

            let mut assistant_msg = Message::assistant(&assistant_text);
            if !assistant_thought.is_empty() {
                assistant_msg.thought = Some(assistant_thought);
            }
            assistant_msg.tool_calls = tool_calls.clone();
            session_store.append(session_id, &assistant_msg)?;
            history.push(assistant_msg);

            let _ = event_tx
                .send(AgentEvent::TurnComplete {
                    turn,
                    prompt_tokens,
                    completion_tokens,
                })
                .await;

            final_text = assistant_text;
            if tool_calls.is_empty() {
                break;
            }

            for (idx, call) in tool_calls.into_iter().enumerate() {
                let risk = ToolExecutor::classify_risk(&call.name);
                let preview = self.executor.preview_diff(&call);
                let _ = event_tx
                    .send(AgentEvent::ToolRequested {
                        call: call.clone(),
                        diff: preview.clone(),
                    })
                    .await;

                if self.approval_mode == ApprovalMode::Plan && risk != ToolRisk::ReadOnly {
                    let msg = format!("Tool '{}' blocked in Plan mode (read-only).", call.name);
                    let _ = event_tx
                        .send(AgentEvent::ToolCompleted {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            ok: false,
                            output: msg.clone(),
                            diff: preview,
                        })
                        .await;
                    let tr = Message::tool_result(call.id, call.name, msg);
                    session_store.append(session_id, &tr)?;
                    history.push(tr);
                    continue;
                }

                let needs_approval = ToolExecutor::requires_approval(self.approval_mode, risk)
                    && !always_allowed.contains(&call.name);

                if needs_approval {
                    let pending = PendingApproval {
                        approval_id: format!("appr-{turn}-{idx}-{}", Message::now_ms()),
                        tool_call: call.clone(),
                        diff: preview.clone(),
                        risk: risk.label().to_string(),
                    };
                    let _ = event_tx
                        .send(AgentEvent::ApprovalRequired {
                            pending: pending.clone(),
                        })
                        .await;
                    match approval_hook.request_approval(pending).await {
                        ApprovalDecision::AllowOnce => {}
                        ApprovalDecision::AllowAlways => {
                            always_allowed.insert(call.name.clone());
                        }
                        ApprovalDecision::Deny { feedback } => {
                            let reason = feedback
                                .unwrap_or_else(|| "User denied tool execution.".to_string());
                            let _ = event_tx
                                .send(AgentEvent::ToolCompleted {
                                    tool_call_id: call.id.clone(),
                                    tool_name: call.name.clone(),
                                    ok: false,
                                    output: reason.clone(),
                                    diff: preview,
                                })
                                .await;
                            let tr = Message::tool_result(call.id, call.name, reason);
                            session_store.append(session_id, &tr)?;
                            history.push(tr);
                            continue;
                        }
                    }
                }

                if let Err(hook_err) = hooks
                    .run_pre_hooks(
                        self.executor.workspace_dir(),
                        &call.name,
                        self.executor.sandbox_mode,
                    )
                    .await
                {
                    let _ = event_tx
                        .send(AgentEvent::ToolCompleted {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            ok: false,
                            output: hook_err.clone(),
                            diff: preview,
                        })
                        .await;
                    let tr = Message::tool_result(call.id, call.name, hook_err);
                    session_store.append(session_id, &tr)?;
                    history.push(tr);
                    continue;
                }

                let mut outcome = self.executor.execute(&call).await?;
                let post_notes = hooks
                    .run_post_hooks(
                        self.executor.workspace_dir(),
                        &call.name,
                        self.executor.sandbox_mode,
                    )
                    .await;
                if !post_notes.is_empty() {
                    outcome.output.push('\n');
                    outcome.output.push_str(&post_notes.join("\n"));
                }
                let _ = event_tx
                    .send(AgentEvent::ToolCompleted {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        ok: outcome.ok,
                        output: outcome.output.clone(),
                        diff: outcome.diff.clone(),
                    })
                    .await;
                let tr = Message::tool_result(call.id, call.name, outcome.output);
                session_store.append(session_id, &tr)?;
                history.push(tr);
            }
        }

        let _ = event_tx
            .send(AgentEvent::Done {
                session_id: session_id.to_string(),
                final_text: final_text.clone(),
            })
            .await;

        Ok(final_text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SandboxMode;
    use crate::protocol::ToolDefinition;
    use crate::provider::ModelInfo;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;

    struct MockCodingProvider {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for MockCodingProvider {
        fn provider_name(&self) -> &'static str {
            "mock"
        }

        async fn list_models(&self) -> CoreResult<Vec<ModelInfo>> {
            Ok(vec![])
        }

        async fn chat_stream(
            &self,
            _model: &str,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            tx: mpsc::Sender<ProviderChunk>,
        ) -> CoreResult<()> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let _ = tx
                    .send(ProviderChunk::ThoughtDelta {
                        text: "Creating hello.txt".into(),
                    })
                    .await;
                let _ = tx
                    .send(ProviderChunk::ToolCall {
                        call: ToolCall {
                            id: "c1".into(),
                            name: "write_file".into(),
                            arguments: json!({"path": "hello.txt", "content": "hi from v2\n"}),
                        },
                    })
                    .await;
            } else {
                let _ = tx
                    .send(ProviderChunk::TextDelta {
                        text: "Created hello.txt successfully.".into(),
                    })
                    .await;
            }
            let _ = tx.send(ProviderChunk::Done).await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn agent_loop_executes_tool_with_approval_and_persists_session() {
        let ws = tempdir().unwrap();
        let sess_dir = tempdir().unwrap();
        let store = SessionStore::new(sess_dir.path()).unwrap();

        let runner = AgentRunner {
            provider: Arc::new(MockCodingProvider {
                step: AtomicUsize::new(0),
            }),
            model: "mock-model".into(),
            executor: ToolExecutor::new(ws.path(), SandboxMode::Host, 64 * 1024, 10),
            approval_mode: ApprovalMode::Ask,
            max_turns: 4,
            system_prompt: AgentRunner::default_system_prompt(ws.path()),
        };

        let (tx, mut rx) = mpsc::channel(64);
        let hook = Arc::new(PolicyApprovalHook { allow_all: true });

        let final_text = runner
            .run_turn(&store, "sess-test", "Create hello.txt", hook, tx)
            .await
            .unwrap();

        assert_eq!(final_text, "Created hello.txt successfully.");
        assert_eq!(
            std::fs::read_to_string(ws.path().join("hello.txt")).unwrap(),
            "hi from v2\n"
        );

        let mut saw_approval = false;
        let mut saw_thought = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentEvent::ApprovalRequired { .. } => saw_approval = true,
                AgentEvent::ThoughtDelta { .. } => saw_thought = true,
                _ => {}
            }
        }
        assert!(saw_approval);
        assert!(saw_thought);
        assert!(store.load("sess-test").unwrap().len() >= 4);
    }

    #[test]
    fn expand_at_mentions_attaches_workspace_file() {
        let ws = tempdir().unwrap();
        std::fs::write(ws.path().join("README.md"), "# Hello").unwrap();
        let expanded = expand_at_mentions(ws.path(), "Please inspect @README.md now", 4096);
        assert!(expanded.contains("<attached_file path=\"README.md\">"));
        assert!(expanded.contains("# Hello"));
    }
}
