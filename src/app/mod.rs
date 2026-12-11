//! Desktop GUI (桌面介面) — egui chat + backend settings + live agent steps.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

use crate::agent::history;
use crate::agent::runner::{Agent, AgentEvent};
use crate::agent::tools::ToolExecutor;
use crate::config::{AppConfig, Backend};
use crate::provider::gguf::{self, GgufLauncher};
use crate::provider::hf::{DownloadProgress, HfDownloader};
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

/// Build a provider client from the config backend (honoring configured timeouts).
pub fn build_provider(cfg: &AppConfig) -> Arc<dyn LlmProvider> {
    let connect = std::time::Duration::from_secs(cfg.http_connect_timeout_secs.max(1));
    let timeout = std::time::Duration::from_secs(cfg.http_timeout_secs.max(1));
    match &cfg.backend {
        Backend::Ollama { base_url } => Arc::new(OllamaClient::with_timeouts(
            base_url.clone(),
            connect,
            timeout,
        )),
        Backend::OpenAiCompat { base_url, api_key } => Arc::new(OpenAiCompatClient::with_timeouts(
            base_url.clone(),
            api_key.clone(),
            connect,
            timeout,
        )),
        Backend::Gguf { port, .. } => Arc::new(OpenAiCompatClient::with_timeouts(
            format!("http://127.0.0.1:{port}"),
            None,
            connect,
            timeout,
        )),
    }
}

/// Which backend radio tab is selected in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    Ollama,
    OpenAiCompat,
    Gguf,
}

enum GgufUiEvent {
    Started { base_url: String },
    Stopped,
    Failed(String),
}

enum HfUiEvent {
    Progress(DownloadProgress),
    Done { path: PathBuf, skipped: bool },
    Failed(String),
}

/// One visible chat line.
enum ChatLine {
    User(String),
    Assistant(String),
    Tool {
        /// Pre-rendered header (P-5: no per-frame formatting).
        header: String,
        /// Optional formatted JSON arguments shown in the inspector (v0.3).
        arguments: Option<String>,
        result: String,
    },
    Status(String),
}

/// The egui application.
pub struct AgentApp {
    cfg: AppConfig,
    cfg_path: PathBuf,
    history_path: PathBuf,
    hf_cache_dir: PathBuf,
    rt: tokio::runtime::Handle,
    provider: Arc<dyn LlmProvider>,
    transcript: Vec<Message>,
    chat: Vec<ChatLine>,
    input: String,
    busy: bool,
    pending: Option<tokio::sync::mpsc::Receiver<AgentEvent>>,
    /// Abort handle for cancelling an in-flight agent run (v0.3 item 5).
    abort_handle: Option<tokio::task::AbortHandle>,
    /// Index in `chat` of the currently-streaming assistant bubble (v0.3 item 4).
    streaming_idx: Option<usize>,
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
    edit_allowlist: String,
    edit_max_context_tokens: String,
    backend_kind: BackendKind,

    // GGUF backend state (v0.2 item 1).
    edit_gguf_model_path: String,
    edit_gguf_binary: String,
    edit_gguf_port: String,
    edit_gguf_extra_args: String,
    gguf_launcher: Arc<tokio::sync::Mutex<Option<GgufLauncher>>>,
    gguf_running: bool,
    gguf_status: Option<String>,
    gguf_rx: Option<tokio::sync::mpsc::Receiver<GgufUiEvent>>,

    // HuggingFace download state (v0.2 item 2).
    hf_repo: String,
    hf_file: String,
    hf_downloading: bool,
    hf_progress: Option<DownloadProgress>,
    hf_rx: Option<tokio::sync::mpsc::Receiver<HfUiEvent>>,

    // Model picker state (v0.2 item 3).
    available_models: Vec<String>,
    models_loading: bool,
    models_rx: Option<tokio::sync::mpsc::Receiver<Result<Vec<String>, String>>>,
}

impl AgentApp {
    pub fn new(
        rt: tokio::runtime::Handle,
        cfg: AppConfig,
        cfg_path: PathBuf,
        history_path: PathBuf,
    ) -> Self {
        let backend_kind = match &cfg.backend {
            Backend::Ollama { .. } => BackendKind::Ollama,
            Backend::OpenAiCompat { .. } => BackendKind::OpenAiCompat,
            Backend::Gguf { .. } => BackendKind::Gguf,
        };
        let (edit_base_url, edit_api_key) = match &cfg.backend {
            Backend::Ollama { base_url } => (base_url.clone(), String::new()),
            Backend::OpenAiCompat { base_url, api_key } => {
                (base_url.clone(), api_key.clone().unwrap_or_default())
            }
            Backend::Gguf { port, .. } => (format!("http://127.0.0.1:{port}"), String::new()),
        };
        let (edit_gguf_model_path, edit_gguf_binary, edit_gguf_port, edit_gguf_extra_args) =
            match &cfg.backend {
                Backend::Gguf {
                    model_path,
                    binary,
                    port,
                    extra_args,
                } => (
                    model_path.to_string_lossy().into_owned(),
                    binary.clone().unwrap_or_default(),
                    port.to_string(),
                    extra_args.join(" "),
                ),
                _ => (String::new(), String::new(), "8081".into(), String::new()),
            };
        let hf_cache_dir = history_path
            .parent()
            .map(|p| p.join("hf-cache"))
            .unwrap_or_else(|| PathBuf::from("hf-cache"));

        // Restore history (Round 1 2.2 + Round 2 2.4/3.3 + Round 3 B-10/P-4):
        // tail read (no full-file parse), whole-run boundary, transcript
        // continuation, collision-free run ids.
        let mut stored =
            history::load_tail(&history_path, cfg.history_tail_lines.max(1)).unwrap_or_default();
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
        let mut app = Self {
            provider: build_provider(&cfg),
            transcript,
            chat,
            input: String::new(),
            busy: false,
            pending: None,
            abort_handle: None,
            streaming_idx: None,
            run_counter,
            running_server,
            edit_model: cfg.model.clone(),
            edit_base_url,
            edit_api_key,
            edit_server_api_key: cfg.server_api_key.clone().unwrap_or_default(),
            edit_root: cfg.workspace_root.to_string_lossy().into_owned(),
            edit_allowlist: cfg.command_allowlist.join(", "),
            edit_max_context_tokens: cfg.max_context_tokens.to_string(),
            backend_kind,
            edit_gguf_model_path,
            edit_gguf_binary,
            edit_gguf_port,
            edit_gguf_extra_args,
            gguf_launcher: Arc::new(tokio::sync::Mutex::new(None)),
            gguf_running: false,
            gguf_status: None,
            gguf_rx: None,
            hf_repo: String::new(),
            hf_file: String::new(),
            hf_downloading: false,
            hf_progress: None,
            hf_rx: None,
            available_models: Vec::new(),
            models_loading: false,
            models_rx: None,
            cfg,
            cfg_path,
            history_path,
            hf_cache_dir,
            rt,
        };
        app.refresh_models();
        app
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
                "assistant-tool-call" => {
                    let suffix = msg
                        .step
                        .map(|s| format!("step {s}"))
                        .unwrap_or_else(|| "restored call".into());
                    ChatLine::Tool {
                        header: format!(
                            "🔧 {} ({suffix})",
                            msg.tool_name.clone().unwrap_or_else(|| "tool-call".into())
                        ),
                        arguments: None,
                        result: msg.content.clone(),
                    }
                }
                "tool" => {
                    let suffix = msg
                        .step
                        .map(|s| format!("step {s}"))
                        .unwrap_or_else(|| "restored result".into());
                    ChatLine::Tool {
                        header: format!(
                            "🔧 {} ({suffix})",
                            msg.tool_name
                                .clone()
                                .unwrap_or_else(|| "tool-result".into())
                        ),
                        arguments: None,
                        result: msg.content.clone(),
                    }
                }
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
        let mut executor = ToolExecutor::new(self.cfg.workspace_root.clone());
        executor.max_output_bytes = self.cfg.max_output_bytes.max(1024);
        executor.command_timeout =
            std::time::Duration::from_secs(self.cfg.command_timeout_secs.max(1));
        executor.command_allowlist = self.cfg.command_allowlist.clone();
        executor.block_destructive = self.cfg.block_destructive;
        let model = self.cfg.model.clone();
        let mut messages = vec![Message::system(SYSTEM_PROMPT)];
        messages.extend(self.transcript.clone());
        // App convention (Round 2 audit 2.1): the JUST-ADDED user message sits
        // at the end of the input, so exclude it from `input_len` — the tail
        // then persists `user + assistant + tool` lines of THIS turn.
        let input_len = messages.len() - 1;
        let max_steps = self.cfg.max_steps;
        let max_context_tokens = self.cfg.max_context_tokens;
        let run_id = self.run_counter;
        let history_path = self.history_path.clone();

        self.streaming_idx = None;
        let handle = self.rt.spawn(async move {
            let mut agent = Agent::new(provider, executor);
            // Honor the configured step & context budgets (error.md 2.5, v0.4).
            agent.max_steps = max_steps;
            agent.max_context_tokens = max_context_tokens;

            // B-3/B-12/B-14: the runner gets an inner channel; this bridge
            // forwards live events, HOLDS `Finished` until after the history
            // is persisted (no interleaved writes, no lost warnings), and
            // surfaces panics instead of silently disconnecting.
            let (inner_tx, mut inner_rx) = tokio::sync::mpsc::channel::<AgentEvent>(64);
            let run = tokio::spawn(async move {
                let outcome = agent.run_streaming(&model, &messages, &inner_tx).await;
                drop(inner_tx);
                outcome
            });
            // Ensure cancelling the outer bridge task also aborts the inner
            // agent task (killing any in-flight `execute` child process).
            struct AbortOnDrop(tokio::task::AbortHandle);
            impl Drop for AbortOnDrop {
                fn drop(&mut self) {
                    self.0.abort();
                }
            }
            let _abort_guard = AbortOnDrop(run.abort_handle());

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
        self.abort_handle = Some(handle.abort_handle());
    }

    fn cancel_run(&mut self) {
        if !self.busy {
            return;
        }
        if let Some(handle) = self.abort_handle.take() {
            handle.abort();
        }
        self.pending = None;
        self.streaming_idx = None;
        self.busy = false;
        if self.transcript.last().is_some_and(|m| m.role == Role::User) {
            self.transcript.pop();
        }
        self.chat
            .push(ChatLine::Status("⏹ cancelled by user".into()));
    }

    fn new_chat(&mut self) {
        if self.busy {
            return;
        }
        self.transcript.clear();
        self.streaming_idx = None;
        self.chat = vec![ChatLine::Status(
            "🆕 new chat started (history file preserved)".into(),
        )];
    }

    fn drain_events(&mut self) {
        if let Some(rx) = &mut self.pending {
            loop {
                match rx.try_recv() {
                    Ok(AgentEvent::Token(delta)) => {
                        if let Some(idx) = self.streaming_idx {
                            if let Some(ChatLine::Assistant(buf)) = self.chat.get_mut(idx) {
                                buf.push_str(&delta);
                            } else {
                                self.streaming_idx = Some(self.chat.len());
                                self.chat.push(ChatLine::Assistant(delta));
                            }
                        } else {
                            self.streaming_idx = Some(self.chat.len());
                            self.chat.push(ChatLine::Assistant(delta));
                        }
                    }
                    Ok(AgentEvent::StepStarted {
                        step, tool_name, ..
                    }) => {
                        self.streaming_idx = None;
                        self.chat
                            .push(ChatLine::Status(format!("▶ step {step}: {tool_name} …")));
                    }
                    Ok(AgentEvent::StepDone {
                        step,
                        tool_name,
                        arguments,
                        result,
                    }) => {
                        let args_str = serde_json::to_string_pretty(&arguments).ok();
                        self.chat.push(ChatLine::Tool {
                            // P-5: header built once, not per frame.
                            header: format!("🔧 {tool_name} (step {step})"),
                            arguments: args_str,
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
                        if let Some(idx) = self.streaming_idx.take() {
                            if let Some(ChatLine::Assistant(buf)) = self.chat.get_mut(idx) {
                                *buf = final_text;
                            } else {
                                self.chat.push(ChatLine::Assistant(final_text));
                            }
                        } else {
                            self.chat.push(ChatLine::Assistant(final_text));
                        }
                        self.abort_handle = None;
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
                        self.streaming_idx = None;
                        self.abort_handle = None;
                        self.chat.push(ChatLine::Status(format!("✖ {error}")));
                        self.busy = false;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        self.streaming_idx = None;
                        self.abort_handle = None;
                        self.busy = false;
                        break;
                    }
                }
            }
            if !self.busy {
                self.pending = None;
            }
        }

        // Drain GGUF launcher events (v0.2 item 1).
        let mut gguf_done = false;
        let mut should_refresh_models = false;
        if let Some(rx) = &mut self.gguf_rx {
            loop {
                match rx.try_recv() {
                    Ok(GgufUiEvent::Started { base_url }) => {
                        self.gguf_running = true;
                        self.gguf_status = Some(format!("GGUF running at {base_url}"));
                        self.chat.push(ChatLine::Status(format!(
                            "🟢 GGUF backend ready at {base_url}"
                        )));
                        should_refresh_models = true;
                        gguf_done = true;
                    }
                    Ok(GgufUiEvent::Stopped) => {
                        self.gguf_running = false;
                        self.gguf_status = None;
                        self.chat
                            .push(ChatLine::Status("⏹ GGUF backend stopped".into()));
                        gguf_done = true;
                    }
                    Ok(GgufUiEvent::Failed(err)) => {
                        self.gguf_running = false;
                        self.gguf_status = Some(format!("GGUF error: {err}"));
                        self.chat
                            .push(ChatLine::Status(format!("✖ GGUF launch failed: {err}")));
                        gguf_done = true;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        gguf_done = true;
                        break;
                    }
                }
            }
        }
        if gguf_done {
            self.gguf_rx = None;
        }
        if should_refresh_models {
            self.refresh_models();
        }

        // Drain HuggingFace download events (v0.2 item 2).
        let mut hf_done = false;
        if let Some(rx) = &mut self.hf_rx {
            loop {
                match rx.try_recv() {
                    Ok(HfUiEvent::Progress(p)) => {
                        self.hf_progress = Some(p);
                    }
                    Ok(HfUiEvent::Done { path, skipped }) => {
                        self.hf_downloading = false;
                        let path_str = path.to_string_lossy().into_owned();
                        self.edit_gguf_model_path = path_str.clone();
                        let msg = if skipped {
                            format!("ℹ HF model already cached (skipped): {path_str}")
                        } else {
                            format!(
                                "✅ HF model downloaded: {path_str} (path filled in GGUF settings)"
                            )
                        };
                        self.chat.push(ChatLine::Status(msg));
                        hf_done = true;
                    }
                    Ok(HfUiEvent::Failed(err)) => {
                        self.hf_downloading = false;
                        self.hf_progress = None;
                        self.chat
                            .push(ChatLine::Status(format!("✖ HF download failed: {err}")));
                        hf_done = true;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        self.hf_downloading = false;
                        hf_done = true;
                        break;
                    }
                }
            }
        }
        if hf_done {
            self.hf_rx = None;
        }

        // Drain model picker refresh events (v0.2 item 3).
        let mut models_done = false;
        if let Some(rx) = &mut self.models_rx {
            match rx.try_recv() {
                Ok(Ok(models)) => {
                    self.available_models = models;
                    self.models_loading = false;
                    models_done = true;
                }
                Ok(Err(e)) => {
                    // P-9 (Round 4): surface model-list failures once instead of
                    // silently looking identical to "no models".
                    self.available_models.clear();
                    self.models_loading = false;
                    self.chat.push(ChatLine::Status(format!(
                        "ℹ could not fetch model list (using free-text): {e}"
                    )));
                    models_done = true;
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    self.available_models.clear();
                    self.models_loading = false;
                    models_done = true;
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
            }
        }
        if models_done {
            self.models_rx = None;
        }
    }

    fn refresh_models(&mut self) {
        let provider = self.provider.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.models_rx = Some(rx);
        self.models_loading = true;
        self.rt.spawn(async move {
            let res = provider.list_models().await.map_err(|e| e.to_string());
            let _ = tx.send(res).await;
        });
    }

    fn stop_gguf_async(&mut self) {
        let launcher = self.gguf_launcher.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        self.gguf_rx = Some(rx);
        self.rt.spawn(async move {
            let mut guard = launcher.lock().await;
            if let Some(mut l) = guard.take() {
                l.stop().await;
            }
            let _ = tx.send(GgufUiEvent::Stopped).await;
        });
    }

    fn stop_gguf_sync(&self) {
        // N-5 (Round 4): never block window-close on a 30s readiness wait —
        // bounded lock, and the start task no longer holds the mutex while
        // polling (see start_gguf_launcher).
        let launcher = self.gguf_launcher.clone();
        self.rt.block_on(async {
            match tokio::time::timeout(std::time::Duration::from_secs(2), launcher.lock()).await {
                Ok(mut guard) => {
                    if let Some(mut l) = guard.take() {
                        l.stop().await;
                    }
                }
                Err(_) => {
                    // Startup task still owns the slot; the child process has
                    // kill_on_drop(true), so exit cannot leak it.
                }
            }
        });
    }

    fn start_gguf_launcher(
        &mut self,
        binary: String,
        model_path: PathBuf,
        port: u16,
        extra_args: Vec<String>,
    ) {
        let launcher_slot = self.gguf_launcher.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        self.gguf_rx = Some(rx);
        self.gguf_status = Some(format!("starting GGUF on 127.0.0.1:{port}…"));
        self.chat.push(ChatLine::Status(format!(
            "▶ launching {binary} on http://127.0.0.1:{port} …"
        )));
        self.rt.spawn(async move {
            // Short lock: replace any old launcher, then RELEASE before the
            // long readiness poll (N-5 — a 30s poll must never block exit).
            {
                let mut guard = launcher_slot.lock().await;
                if let Some(mut old) = guard.take() {
                    old.stop().await;
                }
            }
            let mut launcher = GgufLauncher::new(binary, model_path, port);
            launcher.extra_args = extra_args;
            let base_url = launcher.base_url();
            if let Err(e) = launcher.start().await {
                let _ = tx.send(GgufUiEvent::Failed(e.to_string())).await;
                return;
            }
            // N-6 (Round 4): child-aware readiness — a dead child or a
            // foreign service on the port is never reported "ready".
            match launcher
                .wait_until_ready(std::time::Duration::from_secs(30))
                .await
            {
                Ok(()) => {
                    {
                        let mut guard = launcher_slot.lock().await;
                        *guard = Some(launcher);
                    }
                    let _ = tx.send(GgufUiEvent::Started { base_url }).await;
                }
                Err(e) => {
                    launcher.stop().await;
                    let _ = tx.send(GgufUiEvent::Failed(e.to_string())).await;
                }
            }
        });
    }

    fn start_hf_download(&mut self) {
        if self.hf_downloading {
            return;
        }
        let repo = self.hf_repo.trim().to_string();
        let file = self.hf_file.trim().to_string();
        if repo.is_empty() || file.is_empty() {
            self.chat.push(ChatLine::Status(
                "⚠ enter both HF repo id (e.g. Qwen/...) and GGUF filename".into(),
            ));
            return;
        }
        let cache_dir = self.hf_cache_dir.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.hf_rx = Some(rx);
        self.hf_downloading = true;
        self.hf_progress = Some(DownloadProgress {
            downloaded: 0,
            total: None,
        });
        self.chat
            .push(ChatLine::Status(format!("⬇ downloading {repo}/{file} …")));

        self.rt.spawn(async move {
            let dl = HfDownloader::new(cache_dir);
            let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel::<DownloadProgress>(64);
            let fwd_tx = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(p) = prog_rx.recv().await {
                    let _ = fwd_tx.send(HfUiEvent::Progress(p)).await;
                }
            });
            let res = dl.download_if_missing(&repo, &file, prog_tx).await;
            let _ = fwd.await;
            match res {
                Ok((path, skipped)) => {
                    let _ = tx.send(HfUiEvent::Done { path, skipped }).await;
                }
                Err(e) => {
                    let _ = tx.send(HfUiEvent::Failed(e.to_string())).await;
                }
            }
        });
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

        self.cfg.model = self.edit_model.trim().to_string();
        self.cfg.command_allowlist = self
            .edit_allowlist
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Ok(budget) = self.edit_max_context_tokens.trim().parse::<usize>() {
            self.cfg.max_context_tokens = budget;
        }
        let mut gguf_launch_spec: Option<(String, PathBuf, u16, Vec<String>)> = None;

        match self.backend_kind {
            BackendKind::Ollama => {
                self.cfg.backend = Backend::Ollama {
                    base_url: self.edit_base_url.trim().to_string(),
                };
                if self.gguf_running {
                    self.stop_gguf_async();
                }
            }
            BackendKind::OpenAiCompat => {
                let key = self.edit_api_key.trim();
                self.cfg.backend = Backend::OpenAiCompat {
                    base_url: self.edit_base_url.trim().to_string(),
                    api_key: (!key.is_empty()).then(|| key.to_string()),
                };
                if self.gguf_running {
                    self.stop_gguf_async();
                }
            }
            BackendKind::Gguf => {
                let model_path = PathBuf::from(self.edit_gguf_model_path.trim());
                if !model_path.is_file() {
                    self.chat.push(ChatLine::Status(format!(
                        "⚠ GGUF file not found: {} — settings NOT applied",
                        self.edit_gguf_model_path.trim()
                    )));
                    return;
                }
                let Some(port) = self
                    .edit_gguf_port
                    .trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|&p| p > 0)
                else {
                    self.chat.push(ChatLine::Status(format!(
                        "⚠ invalid GGUF port: {} — settings NOT applied",
                        self.edit_gguf_port.trim()
                    )));
                    return;
                };
                let explicit_bin = self.edit_gguf_binary.trim();
                let explicit_opt = (!explicit_bin.is_empty()).then(|| explicit_bin.to_string());
                let Some(resolved_bin) = gguf::detect_binary(explicit_opt.as_deref()) else {
                    self.chat.push(ChatLine::Status(
                        "⚠ no llama.cpp server binary found (lu-llama-server / llama-server). Set an explicit binary path."
                            .into(),
                    ));
                    return;
                };
                let extra_args: Vec<String> = self
                    .edit_gguf_extra_args
                    .split_whitespace()
                    .map(String::from)
                    .collect();
                self.cfg.backend = Backend::Gguf {
                    model_path: model_path.clone(),
                    binary: explicit_opt,
                    port,
                    extra_args: extra_args.clone(),
                };
                gguf_launch_spec = Some((resolved_bin, model_path, port, extra_args));
            }
        }

        // Blank server keys count as disabled — never persist `Some("")`
        // (error.md 2.3).
        let server_key = self.edit_server_api_key.trim();
        self.cfg.server_api_key = (!server_key.is_empty()).then(|| server_key.to_string());

        // S-8 / P-10 (Round 4): compute AFTER applying edited server key so
        // key-only changes also surface the "restart required" notice.
        let server_changed = self.running_server
            != (
                self.cfg.server_enabled,
                self.cfg.server_bind.clone(),
                self.cfg.server_api_key.clone(),
            );

        self.provider = build_provider(&self.cfg);
        if let Some((bin, model_path, port, extra_args)) = gguf_launch_spec {
            self.start_gguf_launcher(bin, model_path, port, extra_args);
        } else {
            self.refresh_models();
        }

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
                    ui.selectable_value(&mut self.backend_kind, BackendKind::Ollama, "Ollama");
                    ui.selectable_value(
                        &mut self.backend_kind,
                        BackendKind::OpenAiCompat,
                        "OpenAI-compat (server/LAN)",
                    );
                    ui.selectable_value(&mut self.backend_kind, BackendKind::Gguf, "GGUF (local)");
                });
                egui::Grid::new("settings-grid").num_columns(2).show(ui, |ui| {
                    match self.backend_kind {
                        BackendKind::Ollama => {
                            ui.label("Base URL:");
                            ui.text_edit_singleline(&mut self.edit_base_url);
                            ui.end_row();
                        }
                        BackendKind::OpenAiCompat => {
                            ui.label("Base URL:");
                            ui.text_edit_singleline(&mut self.edit_base_url);
                            ui.end_row();
                            ui.label("API key (optional):");
                            // S-4: masked input for secrets.
                            egui::TextEdit::singleline(&mut self.edit_api_key)
                                .password(true)
                                .show(ui);
                            ui.end_row();
                        }
                        BackendKind::Gguf => {
                            ui.label("GGUF file path:");
                            ui.text_edit_singleline(&mut self.edit_gguf_model_path);
                            ui.end_row();
                            ui.label("Server binary (optional):");
                            egui::TextEdit::singleline(&mut self.edit_gguf_binary)
                                .hint_text("auto: lu-llama-server → llama-server")
                                .show(ui);
                            ui.end_row();
                            ui.label("Local port:");
                            ui.text_edit_singleline(&mut self.edit_gguf_port);
                            ui.end_row();
                            ui.label("Extra args:");
                            egui::TextEdit::singleline(&mut self.edit_gguf_extra_args)
                                .hint_text("e.g. -c 4096 -ngl 35")
                                .show(ui);
                            ui.end_row();
                        }
                    }

                    ui.label("Model:");
                    ui.horizontal(|ui| {
                        if !self.available_models.is_empty() {
                            let selected = if self.edit_model.is_empty() {
                                "select model…"
                            } else {
                                self.edit_model.as_str()
                            };
                            egui::ComboBox::from_id_salt("model-picker")
                                .selected_text(selected)
                                .show_ui(ui, |ui| {
                                    for m in &self.available_models {
                                        ui.selectable_value(&mut self.edit_model, m.clone(), m);
                                    }
                                });
                        }
                        ui.text_edit_singleline(&mut self.edit_model);
                        if ui
                            .add_enabled(!self.models_loading, egui::Button::new("↻"))
                            .on_hover_text("Refresh models from active backend")
                            .clicked()
                        {
                            self.refresh_models();
                        }
                    });
                    ui.end_row();

                    ui.label("Workspace root (沙盒根目錄):");
                    ui.text_edit_singleline(&mut self.edit_root);
                    ui.end_row();
                    ui.label("Command safety:");
                    ui.checkbox(
                        &mut self.cfg.block_destructive,
                        "block destructive shell commands",
                    );
                    ui.end_row();
                    ui.label("Command allow-list:");
                    egui::TextEdit::singleline(&mut self.edit_allowlist)
                        .hint_text("optional, e.g. cargo, git, ls (blank = any)")
                        .show(ui);
                    ui.end_row();
                    ui.label("Context token budget:");
                    egui::TextEdit::singleline(&mut self.edit_max_context_tokens)
                        .hint_text("8192 (0 = unlimited)")
                        .show(ui);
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
                ui.horizontal(|ui| {
                    if ui.button("Apply (套用)").clicked() {
                        self.apply_settings();
                    }
                    if self.gguf_running && ui.button("⏹ Stop GGUF").clicked() {
                        self.stop_gguf_async();
                    }
                });

                ui.separator();
                egui::CollapsingHeader::new("🤗 HuggingFace GGUF Download (模型下載)")
                    .default_open(false)
                    .show(ui, |ui| {
                        egui::Grid::new("hf-grid").num_columns(2).show(ui, |ui| {
                            ui.label("Repo ID:");
                            egui::TextEdit::singleline(&mut self.hf_repo)
                                .hint_text("e.g. Qwen/Qwen2.5-Coder-7B-Instruct-GGUF")
                                .show(ui);
                            ui.end_row();
                            ui.label("GGUF file:");
                            egui::TextEdit::singleline(&mut self.hf_file)
                                .hint_text("e.g. qwen2.5-coder-7b-instruct-q4_k_m.gguf")
                                .show(ui);
                            ui.end_row();
                        });
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!self.hf_downloading, egui::Button::new("⬇ Download"))
                                .clicked()
                            {
                                self.start_hf_download();
                            }
                            ui.small(format!(
                                "cache: {} (uses HF_TOKEN env if set)",
                                self.hf_cache_dir.display()
                            ));
                        });
                    });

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
            if let Some(gs) = &self.gguf_status {
                ui.separator();
                ui.small(gs.as_str());
            }
            if self.gguf_running && ui.small_button("⏹ Stop GGUF").clicked() {
                self.stop_gguf_async();
            }
            ui.separator();
            if ui
                .add_enabled(!self.busy, egui::Button::new("🆕 New Chat").small())
                .on_hover_text("Clear current chat (history.jsonl stays untouched)")
                .clicked()
            {
                self.new_chat();
            }
        });
        if let Some(p) = self.hf_progress {
            if self.hf_downloading {
                let frac = p
                    .total
                    .filter(|&t| t > 0)
                    .map(|t| (p.downloaded as f32 / t as f32).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                let label = match p.total {
                    Some(t) => format!(
                        "Downloading HF GGUF: {:.1} / {:.1} MB",
                        p.downloaded as f64 / 1_048_576.0,
                        t as f64 / 1_048_576.0
                    ),
                    None => format!(
                        "Downloading HF GGUF: {:.1} MB",
                        p.downloaded as f64 / 1_048_576.0
                    ),
                };
                ui.add(egui::ProgressBar::new(frac).text(label));
            }
        }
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
                        ChatLine::Tool {
                            header,
                            arguments,
                            result,
                        } => {
                            egui::CollapsingHeader::new(header.as_str())
                                .default_open(result.len() < 400)
                                .show(ui, |ui| {
                                    if let Some(args) = arguments {
                                        ui.small("arguments:");
                                        ui.label(egui::RichText::new(args.as_str()).monospace());
                                        ui.separator();
                                    }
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
                "describe a coding task… (Enter to send, Shift+Enter for newline)"
            };
            let plain_enter = ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
            let output = egui::TextEdit::multiline(&mut self.input)
                .hint_text(hint)
                .desired_rows(2)
                .desired_width((ui.available_width() - 96.0).max(120.0))
                .show(ui);
            let mut submit = false;
            if self.busy {
                if ui.button("⏹ Stop").clicked() {
                    self.cancel_run();
                }
            } else {
                if ui.button("Send ➤").clicked() {
                    submit = true;
                }
                if output.response.has_focus() && plain_enter {
                    // Multiline TextEdit inserted a trailing newline on Enter; strip it before sending.
                    if self.input.ends_with('\n') {
                        self.input.pop();
                    }
                    submit = true;
                }
            }
            if submit && !self.busy {
                self.send();
                ui.ctx().memory_mut(|m| m.request_focus(output.response.id));
            }
        });
    }
}

impl Drop for AgentApp {
    fn drop(&mut self) {
        self.stop_gguf_sync();
    }
}

impl eframe::App for AgentApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        if self.busy || self.hf_downloading || self.gguf_rx.is_some() || self.models_rx.is_some() {
            // Throttled repaint instead of a 100% busy loop (Round 2 3.1):
            // 20 fps is plenty for streaming tool/download events while local
            // LLM inference keeps the CPU.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("input").show(ui, |ui| self.input_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| self.chat_view(ui));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_gguf_sync();
    }
}
