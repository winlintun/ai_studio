//! Desktop GUI (桌面介面) — egui chat + backend settings + live agent steps.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

use crate::agent::history;
use crate::agent::runner::{Agent, AgentEvent};
use crate::agent::tools::ToolExecutor;
use crate::config::{AppConfig, Backend};
use crate::provider::ollama::OllamaClient;
use crate::provider::openai::OpenAiCompatClient;
use crate::provider::{LlmProvider, Message, Role};

/// System prompt describing the agent's capabilities and tool protocol.
pub const SYSTEM_PROMPT: &str = "You are ai-studio-agent, a Linux desktop coding agent. \
You help with software tasks inside the user's workspace. \
You have tools available (read_file, write_file, edit_file, list_dir, execute) \
that operate on the workspace root. Use tool calls for anything that needs \
real files or commands; answer directly for questions. Keep answers concise. \
After finishing the requested work, reply with a short summary.";

/// Build a provider client from the config backend.
pub fn build_provider(cfg: &AppConfig) -> Arc<dyn LlmProvider> {
    match &cfg.backend {
        Backend::Ollama { base_url } => Arc::new(OllamaClient::new(base_url.clone())),
        Backend::OpenAiCompat { base_url, api_key } => {
            Arc::new(OpenAiCompatClient::new(base_url.clone(), api_key.clone()))
        }
    }
}

/// One visible chat line.
enum ChatLine {
    User(String),
    Assistant(String),
    Tool {
        /// Pre-rendered header (P-5: no per-frame formatting).
        header: String,
        result: String,
    },
    Status(String),
}

/// The egui application.
pub struct AgentApp {
    cfg: AppConfig,
    cfg_path: PathBuf,
    history_path: PathBuf,
    rt: tokio::runtime::Handle,
    provider: Arc<dyn LlmProvider>,
    transcript: Vec<Message>,
    chat: Vec<ChatLine>,
    input: String,
    busy: bool,
    pending: Option<tokio::sync::mpsc::Receiver<AgentEvent>>,
    run_counter: u64,
    /// Server settings the currently-running server task was started with
    /// (S-8: warn when Apply changes them).
    running_server: (bool, String, Option<String>),

    // Editable settings state.
    edit_model: String,
    edit_base_url: String,
    edit_api_key: String,
    edit_server_api_key: String,
    edit_root: String,
    backend_is_compat: bool,
}

impl AgentApp {
    pub fn new(
        rt: tokio::runtime::Handle,
        cfg: AppConfig,
        cfg_path: PathBuf,
        history_path: PathBuf,
    ) -> Self {
        let backend_is_compat = matches!(cfg.backend, Backend::OpenAiCompat { .. });
        let (edit_base_url, edit_api_key) = match &cfg.backend {
            Backend::Ollama { base_url } => (base_url.clone(), String::new()),
            Backend::OpenAiCompat { base_url, api_key } => {
                (base_url.clone(), api_key.clone().unwrap_or_default())
            }
        };
        // Restore history (Round 1 2.2 + Round 2 2.4/3.3 + Round 3 B-10/P-4):
        // tail read (no full-file parse), whole-run boundary, transcript
        // continuation, collision-free run ids.
        let mut stored = history::load_tail(&history_path, 200).unwrap_or_default();
        // B-10: never start mid-turn — drop leading orphan lines up to the
        // first complete user turn.
        if let Some(first_user) = stored.iter().position(|m| m.role == "user") {
            stored.drain(0..first_user);
        }
        let chat = Self::history_chat_lines(&stored);
        let transcript = history::transcript_from_stored(&stored);
        let run_counter = history::max_run_id(&stored);
        let running_server = (
            cfg.server_enabled,
            cfg.server_bind.clone(),
            cfg.server_api_key.clone(),
        );
        Self {
            provider: build_provider(&cfg),
            transcript,
            chat,
            input: String::new(),
            busy: false,
            pending: None,
            run_counter,
            running_server,
            edit_model: cfg.model.clone(),
            edit_base_url,
            edit_api_key,
            edit_server_api_key: cfg.server_api_key.clone().unwrap_or_default(),
            edit_root: cfg.workspace_root.to_string_lossy().into_owned(),
            backend_is_compat,
            cfg,
            cfg_path,
            history_path,
            rt,
        }
    }

    /// Map stored history lines onto display lines (Round 1 2.2).
    fn history_chat_lines(stored: &[history::StoredMessage]) -> Vec<ChatLine> {
        let mut lines = vec![ChatLine::Status(
            "ai-studio-agent ready — pick a backend in ⚙ Settings and start chatting.".into(),
        )];
        if !stored.is_empty() {
            lines.push(ChatLine::Status(format!(
                "restored {} history line(s) — prior turns stay in LLM context",
                stored.len()
            )));
        }
        for msg in stored {
            let line = match msg.role.as_str() {
                "user" => ChatLine::User(msg.content.clone()),
                "assistant" => ChatLine::Assistant(msg.content.clone()),
                "assistant-tool-call" => ChatLine::Tool {
                    header: format!(
                        "🔧 {} (restored call)",
                        msg.tool_name.clone().unwrap_or_else(|| "tool-call".into())
                    ),
                    result: msg.content.clone(),
                },
                "tool" => ChatLine::Tool {
                    header: format!(
                        "🔧 {} (restored result)",
                        msg.tool_name
                            .clone()
                            .unwrap_or_else(|| "tool-result".into())
                    ),
                    result: msg.content.clone(),
                },
                _ => ChatLine::Status(msg.content.clone()),
            };
            lines.push(line);
        }
        lines
    }

    fn send(&mut self) {
        if self.busy || self.input.trim().is_empty() {
            return;
        }
        let text = self.input.trim().to_string();
        self.input.clear();
        self.chat.push(ChatLine::User(text.clone()));
        self.transcript.push(Message::user(text));
        self.run_counter += 1;

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.pending = Some(rx);
        self.busy = true;

        let provider = self.provider.clone();
        let executor = ToolExecutor::new(self.cfg.workspace_root.clone());
        let model = self.cfg.model.clone();
        let mut messages = vec![Message::system(SYSTEM_PROMPT)];
        messages.extend(self.transcript.clone());
        // App convention (Round 2 audit 2.1): the JUST-ADDED user message sits
        // at the end of the input, so exclude it from `input_len` — the tail
        // then persists `user + assistant + tool` lines of THIS turn.
        let input_len = messages.len() - 1;
        let max_steps = self.cfg.max_steps;
        let run_id = self.run_counter;
        let history_path = self.history_path.clone();

        self.rt.spawn(async move {
            let mut agent = Agent::new(provider, executor);
            // Honor the configured step budget (error.md 2.5).
            agent.max_steps = max_steps;

            // B-3/B-12/B-14: the runner gets an inner channel; this bridge
            // forwards live events, HOLDS `Finished` until after the history
            // is persisted (no interleaved writes, no lost warnings), and
            // surfaces panics instead of silently disconnecting.
            let (inner_tx, mut inner_rx) = tokio::sync::mpsc::channel::<AgentEvent>(64);
            let run = tokio::spawn(async move {
                let outcome = agent.run_with_events(&model, &messages, &inner_tx).await;
                drop(inner_tx);
                outcome
            });

            let mut finished: Option<AgentEvent> = None;
            while let Some(ev) = inner_rx.recv().await {
                if matches!(ev, AgentEvent::Finished { .. }) {
                    finished = Some(ev);
                    break;
                }
                let _ = tx.send(ev).await;
            }

            match run.await {
                Ok(Ok(outcome)) => {
                    // Persist ONLY the new messages of this turn; blocking
                    // file I/O goes through spawn_blocking (Round 3 P-6).
                    let lines = history::from_outcome_tail(run_id, input_len, &outcome.messages);
                    let path = history_path.clone();
                    let persisted =
                        tokio::task::spawn_blocking(move || history::append_batch(&path, &lines))
                            .await;
                    match persisted {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            // B-3: persistence failures are visible, not silent.
                            let _ = tx
                                .send(AgentEvent::Notice(format!("⚠ history not saved: {e}")))
                                .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(AgentEvent::Notice(format!("⚠ history save panicked: {e}")))
                                .await;
                        }
                    }
                    if let Some(ev) = finished {
                        let _ = tx.send(ev).await;
                    }
                }
                Ok(Err(e)) => {
                    let _ = tx
                        .send(AgentEvent::Failed {
                            error: e.to_string(),
                        })
                        .await;
                }
                Err(join_err) => {
                    // B-12: a panicked agent task must reach the user.
                    let _ = tx
                        .send(AgentEvent::Failed {
                            error: format!("agent task panicked: {join_err}"),
                        })
                        .await;
                }
            }
        });
    }

    fn drain_events(&mut self) {
        let Some(rx) = &mut self.pending else { return };
        loop {
            match rx.try_recv() {
                Ok(AgentEvent::StepStarted {
                    step, tool_name, ..
                }) => {
                    self.chat
                        .push(ChatLine::Status(format!("▶ step {step}: {tool_name} …")));
                }
                Ok(AgentEvent::StepDone {
                    step,
                    tool_name,
                    result,
                }) => {
                    self.chat.push(ChatLine::Tool {
                        // P-5: header built once, not per frame.
                        header: format!("🔧 {tool_name} (step {step})"),
                        result,
                    });
                }
                Ok(AgentEvent::Finished {
                    final_text,
                    messages,
                }) => {
                    // Keep the conversation (minus the system prompt) for the next turn.
                    self.transcript = messages
                        .into_iter()
                        .filter(|m| m.role != Role::System)
                        .collect();
                    self.chat.push(ChatLine::Assistant(final_text));
                    self.busy = false;
                }
                Ok(AgentEvent::Notice(text)) => {
                    self.chat.push(ChatLine::Status(text));
                }
                Ok(AgentEvent::Failed { error }) => {
                    // B-6: roll back the failed turn's user message so a
                    // retry does not duplicate it.
                    if self.transcript.last().is_some_and(|m| m.role == Role::User) {
                        self.transcript.pop();
                    }
                    self.chat.push(ChatLine::Status(format!("✖ {error}")));
                    self.busy = false;
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    self.busy = false;
                    break;
                }
            }
        }
        if !self.busy {
            self.pending = None;
        }
    }

    fn apply_settings(&mut self) {
        // B-11: the workspace root must be a real directory — refuse to
        // apply otherwise (every tool call would fail).
        let new_root = PathBuf::from(self.edit_root.trim());
        match new_root.canonicalize() {
            Ok(p) if p.is_dir() => {
                self.cfg.workspace_root = p;
            }
            _ => {
                self.chat.push(ChatLine::Status(format!(
                    "⚠ invalid workspace root: {} — settings NOT applied",
                    self.edit_root.trim()
                )));
                return;
            }
        }

        // S-8: remember the running server settings to warn on change.
        let server_changed = self.running_server
            != (
                self.cfg.server_enabled,
                self.cfg.server_bind.clone(),
                self.cfg.server_api_key.clone(),
            );

        self.cfg.model = self.edit_model.trim().to_string();
        if self.backend_is_compat {
            let key = self.edit_api_key.trim();
            self.cfg.backend = Backend::OpenAiCompat {
                base_url: self.edit_base_url.trim().to_string(),
                api_key: (!key.is_empty()).then(|| key.to_string()),
            };
        } else {
            self.cfg.backend = Backend::Ollama {
                base_url: self.edit_base_url.trim().to_string(),
            };
        }
        // Blank server keys count as disabled — never persist `Some("")`
        // (error.md 2.3).
        let server_key = self.edit_server_api_key.trim();
        self.cfg.server_api_key = (!server_key.is_empty()).then(|| server_key.to_string());

        self.provider = build_provider(&self.cfg);

        // S-3: warn before exposing the model beyond loopback without a key.
        if self.cfg.server_enabled
            && !crate::server::bind_allowed(
                &self.cfg.server_bind,
                self.cfg.server_api_key.as_deref(),
            )
        {
            self.chat.push(ChatLine::Status(
                "⚠ server bind is non-loopback with NO API key — it will NOT start. Set a key or bind 127.0.0.1.".into(),
            ));
        }
        // S-8: server changes only take effect after restart.
        if server_changed {
            self.chat.push(ChatLine::Status(
                "ℹ server mode settings changed — restart the app to apply.".into(),
            ));
        }

        // Surface config-save failures instead of discarding them (error.md 2.8).
        match self.cfg.save(&self.cfg_path) {
            Ok(()) => self.chat.push(ChatLine::Status(format!(
                "⚙ backend: {} — settings saved",
                self.provider.name()
            ))),
            Err(e) => self.chat.push(ChatLine::Status(format!(
                "⚠ backend: {} — settings applied but NOT saved: {e}",
                self.provider.name()
            ))),
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("⚙ Settings (設定)")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Backend:");
                    ui.selectable_value(&mut self.backend_is_compat, false, "Ollama");
                    ui.selectable_value(&mut self.backend_is_compat, true, "OpenAI-compat (server/LAN)");
                });
                egui::Grid::new("settings-grid").num_columns(2).show(ui, |ui| {
                    ui.label("Base URL:");
                    ui.text_edit_singleline(&mut self.edit_base_url);
                    ui.end_row();
                    if self.backend_is_compat {
                        ui.label("API key (optional):");
                        // S-4: masked input for secrets.
                        egui::TextEdit::singleline(&mut self.edit_api_key)
                            .password(true)
                            .show(ui);
                        ui.end_row();
                    }
                    ui.label("Model:");
                    ui.text_edit_singleline(&mut self.edit_model);
                    ui.end_row();
                    ui.label("Workspace root (沙盒根目錄):");
                    ui.text_edit_singleline(&mut self.edit_root);
                    ui.end_row();
                    ui.label("Server mode:");
                    ui.checkbox(&mut self.cfg.server_enabled, "share model on LAN");
                    ui.end_row();
                    if self.cfg.server_enabled {
                        ui.label("Server bind:");
                        ui.text_edit_singleline(&mut self.cfg.server_bind);
                        ui.end_row();
                        ui.label("Server API key:");
                        egui::TextEdit::singleline(&mut self.edit_server_api_key)
                            .password(true)
                            .show(ui);
                        ui.end_row();
                    }
                });
                if ui.button("Apply (套用)").clicked() {
                    self.apply_settings();
                }
                ui.small(
                    "Server mode starts on next launch. Client mode: set Base URL to another machine, e.g. http://192.168.1.20:8080",
                );
            });
        ui.horizontal(|ui| {
            let status = if self.busy {
                "⏳ agent working…"
            } else {
                "idle"
            };
            ui.label(format!(
                "backend: {} | model: {} | {status}",
                self.provider.name(),
                self.cfg.model
            ));
        });
    }

    fn chat_view(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.chat {
                    match line {
                        ChatLine::User(text) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong("🧑 You:");
                                // Borrow, don't clone — this runs every frame
                                // (Round 2 audit 3.2).
                                ui.label(text.as_str());
                            });
                        }
                        ChatLine::Assistant(text) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong("🤖 Agent:");
                                ui.label(text.as_str());
                            });
                        }
                        ChatLine::Tool { header, result } => {
                            egui::CollapsingHeader::new(header.as_str())
                                .default_open(result.len() < 400)
                                .show(ui, |ui| {
                                    ui.label(egui::RichText::new(result.as_str()).monospace());
                                });
                        }
                        ChatLine::Status(text) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.small(text.as_str());
                            });
                        }
                    }
                }
            });
    }

    fn input_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let hint = if self.busy {
                "agent is working…"
            } else {
                "describe a coding task…"
            };
            let output = egui::TextEdit::singleline(&mut self.input)
                .hint_text(hint)
                .desired_width(ui.available_width() - 80.0)
                .show(ui);
            let submit_clicked = ui.button("Send ➤").clicked();
            let enter_pressed =
                output.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (submit_clicked || enter_pressed) && !self.busy {
                self.send();
                ui.ctx().memory_mut(|m| m.request_focus(output.response.id));
            }
        });
    }
}

impl eframe::App for AgentApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        if self.busy {
            // Throttled repaint instead of a 100% busy loop (Round 2 3.1):
            // 20 fps is plenty for streaming tool events while local LLM
            // inference keeps the CPU.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("input").show(ui, |ui| self.input_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| self.chat_view(ui));
    }
}
