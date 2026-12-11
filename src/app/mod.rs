//! Desktop GUI (桌面介面) — egui chat + backend settings + live agent steps.

pub mod theme;

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

use crate::agent::automation::{run_forge_parallel, AutomationStore, ForgeTask, ForgeWorkerResult};
use crate::agent::canvas::{self, CanvasBlock, LinuxDesktopCapabilities, WebPageSnapshot};
use crate::agent::history;
use crate::agent::knowledge::{self, KnowledgeCard, SecurityFinding};
use crate::agent::runner::{
    approximate_tokens, expand_file_mentions_detailed, trim_to_budget, Agent, AgentEvent, AgentMode,
};
use crate::agent::sandbox::{detect_available_envs, ExecutionEnv, ToolDecision};
use crate::agent::tasks::TaskStore;
use crate::agent::tools::ToolExecutor;
use crate::agent::workspace::{self, GitReview};
use crate::config::{AppConfig, Backend};
use crate::harness::{
    Fiber, HarnessKernel, ModelBackendSeam, OutputCapMiddleware, PolicyMiddleware,
    SecretRedactionMiddleware, ToolPipeline,
};
use crate::provider::gguf::{self, GgufLauncher};
use crate::provider::hf::{
    detect_safetensors_runner, DownloadProgress, HfDownloader, SafetensorsRepoResult,
};
use crate::provider::ollama::OllamaClient;
use crate::provider::openai::OpenAiCompatClient;
use crate::provider::{LlmProvider, Message, Role};

/// System prompt describing the agent's capabilities and tool protocol.
pub const SYSTEM_PROMPT: &str = "You are ai-studio-agent, an autonomous Linux desktop coding agent. \
You help with software tasks inside the user's workspace using tools (list_dir, read_file, write_file, edit_file, execute). \
IMPORTANT: Complete the entire requested task end-to-end — do NOT stop halfway or only describe what you plan to do. \
Read the relevant files, apply all required edits, run verification commands/tests when appropriate, and only reply with your final summary after the work is complete. \
If native tool calling is unavailable on your model, emit a fenced ```json block with {\"name\": \"<tool>\", \"arguments\": {...}} to invoke a tool.";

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

/// Which tab is active in the right-hand workbench drawer (v0.6–v0.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Files,
    Git,
    Knowledge,
    Forge,
    Canvas,
    Monitor,
    Settings,
}

enum WorkspaceUiEvent {
    FilesLoaded(Vec<String>),
    FilePreview {
        path: String,
        content: String,
    },
    GitLoaded {
        review: Result<GitReview, String>,
        snapshots: Vec<String>,
    },
    KnowledgeLoaded {
        memory: String,
        cards: Vec<KnowledgeCard>,
    },
    WikiGenerated(String),
    SecurityScanned(Vec<SecurityFinding>),
    ForgeDone(Vec<ForgeWorkerResult>),
    WebFetched(Result<WebPageSnapshot, String>),
    WorkspaceDirPicked(PathBuf),
    GgufFilePicked(PathBuf),
    ActionResult(String),
}

enum GgufUiEvent {
    Started { base_url: String },
    Stopped,
    Failed(String),
}

enum HfUiEvent {
    Progress(DownloadProgress),
    Done { path: PathBuf, skipped: bool },
    SafetensorsDone(SafetensorsRepoResult),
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

    // UI chrome & v0.5/v0.6 task/mode/drawer state.
    right_drawer: Option<RightTab>,
    show_tasks: bool,
    theme_applied: bool,
    active_mode: AgentMode,
    data_dir: PathBuf,
    tasks_path: PathBuf,
    task_store: TaskStore,
    active_task_id: Option<String>,
    /// Task currently executing in the background (allows viewing other tasks while busy).
    running_task_id: Option<String>,
    /// Search/filter query for the left session sidebar (Qwen Code desktop style).
    task_filter: String,

    // v0.6 File Viewer + Git Review + Snapshots state.
    workspace_files: Vec<String>,
    file_filter: String,
    selected_file: Option<String>,
    selected_file_content: String,
    git_review: Option<Result<GitReview, String>>,
    git_snapshots: Vec<String>,
    commit_msg: String,
    snapshot_label: String,
    workspace_rx: Option<tokio::sync::mpsc::Receiver<WorkspaceUiEvent>>,

    // v0.7 Knowledge, Repo Wiki, Persistent Memory, Security Scan & Help.
    project_memory: String,
    new_memory_note: String,
    knowledge_cards: Vec<KnowledgeCard>,
    card_query: String,
    new_card_title: String,
    new_card_body: String,
    import_rel_path: String,
    repo_wiki_preview: String,
    security_findings: Option<Vec<SecurityFinding>>,
    show_help: bool,

    // v0.8 Linux sandbox, Automations & Forge parallel workers.
    automations_path: PathBuf,
    automation_store: AutomationStore,
    new_auto_name: String,
    new_auto_prompt: String,
    forge_prompts_text: String,
    forge_running: bool,
    forge_results: Vec<ForgeWorkerResult>,
    available_envs: Vec<ExecutionEnv>,

    // v0.9 Canvas, Slides, Static Site Export, Self-Hosted Web Fetch & Linux Computer Use.
    canvas_source: String,
    canvas_slides_mode: bool,
    canvas_slide_idx: usize,
    web_url_input: String,
    web_fetching: bool,
    web_snapshot: Option<WebPageSnapshot>,
    desktop_caps: LinuxDesktopCapabilities,

    // v1.0 Cordis-inspired Harness Kernel (fibers, tool catalog, event bus, backend seam).
    harness: HarnessKernel,
    backend_seam: ModelBackendSeam,
    _core_fibers: Vec<Fiber>,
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
        let data_dir = history_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let hf_cache_dir = data_dir.join("hf-cache");
        let tasks_path = data_dir.join("tasks.json");
        let task_store = TaskStore::load(&tasks_path).unwrap_or_default();
        let automations_path = data_dir.join("automations.json");
        let automation_store = AutomationStore::load(&automations_path).unwrap_or_default();
        let available_envs = detect_available_envs();
        let desktop_caps = LinuxDesktopCapabilities::detect();
        let harness = HarnessKernel::new();
        let backend_seam = ModelBackendSeam::from_config(&cfg);
        let mut core_tools_fiber = harness.mount_fiber("core.tools");
        for spec in ToolExecutor::specs() {
            core_tools_fiber.register_tool(spec);
        }
        let mut core_backend_fiber = harness.mount_fiber("core.backend");
        core_backend_fiber.register_service(backend_seam.clone());
        let core_policy_fiber = harness.mount_fiber("core.policy");
        let core_persistence_fiber = harness.mount_fiber("core.persistence");
        harness.emit(
            "lifecycle.ready",
            serde_json::json!({"model": cfg.model, "env": cfg.execution_env.label()}),
        );
        let core_fibers = vec![
            core_tools_fiber,
            core_backend_fiber,
            core_policy_fiber,
            core_persistence_fiber,
        ];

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
            right_drawer: None,
            show_tasks: true,
            theme_applied: false,
            active_mode: AgentMode::Agent,
            data_dir,
            tasks_path,
            task_store,
            active_task_id: None,
            running_task_id: None,
            task_filter: String::new(),
            workspace_files: Vec::new(),
            file_filter: String::new(),
            selected_file: None,
            selected_file_content: String::new(),
            git_review: None,
            git_snapshots: Vec::new(),
            commit_msg: String::new(),
            snapshot_label: String::new(),
            workspace_rx: None,
            project_memory: String::new(),
            new_memory_note: String::new(),
            knowledge_cards: Vec::new(),
            card_query: String::new(),
            new_card_title: String::new(),
            new_card_body: String::new(),
            import_rel_path: String::new(),
            repo_wiki_preview: String::new(),
            security_findings: None,
            show_help: false,
            automations_path,
            automation_store,
            new_auto_name: String::new(),
            new_auto_prompt: String::new(),
            forge_prompts_text: String::new(),
            forge_running: false,
            forge_results: Vec::new(),
            available_envs,
            canvas_source: "# Slide 1: Overview\n- Local-first Linux coding agent\n\n---\n\n# Slide 2: Architecture\n```rust\nfn main() {}\n```\n".into(),
            canvas_slides_mode: false,
            canvas_slide_idx: 0,
            web_url_input: String::new(),
            web_fetching: false,
            web_snapshot: None,
            desktop_caps,
            harness,
            backend_seam,
            _core_fibers: core_fibers,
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
        // Auto-title an active untitled task from its first user prompt (v0.5).
        if let Some(tid) = self.active_task_id.clone() {
            if self
                .task_store
                .tasks
                .iter()
                .any(|t| t.id == tid && t.title == "Untitled task")
            {
                let short: String = text.chars().take(48).collect();
                self.task_store.rename_task(&tid, short);
                let _ = self.task_store.save(&self.tasks_path);
            }
        }
        self.chat.push(ChatLine::User(text.clone()));
        self.transcript.push(Message::user(text.clone()));
        self.run_counter += 1;

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.pending = Some(rx);
        self.busy = true;

        let provider = self.provider.clone();
        let (executor, live_pipeline) = self.build_executor_and_pipeline();
        let model = self.cfg.model.clone();
        let active_mode = self.active_mode;
        let system_prompt = format!("{SYSTEM_PROMPT}{}", active_mode.system_hint());
        let mut prior_messages = vec![Message::system(system_prompt)];
        // Exclude the just-pushed user message so we can expand @file mentions
        // on it inside the async task without blocking the UI thread.
        let prior_len = self.transcript.len().saturating_sub(1);
        prior_messages.extend(self.transcript[..prior_len].iter().cloned());
        let input_len = prior_messages.len();
        let max_steps = self.cfg.max_steps;
        let max_context_tokens = self.cfg.max_context_tokens;
        let run_id = self.run_counter;
        let history_path = self.history_path.clone();
        let workspace_root_for_mem = self.cfg.workspace_root.clone();
        let global_mem_path = self.cfg_path.parent().map(|d| d.join("global-memory.md"));
        self.running_task_id = self.active_task_id.clone();
        if let Some(tid) = self.active_task_id.clone() {
            if self
                .task_store
                .set_status(&tid, crate::agent::tasks::TaskStatus::Running)
            {
                let _ = self.task_store.save(&self.tasks_path);
            }
        }

        self.streaming_idx = None;
        let handle = self.rt.spawn(async move {
            // v2.0 M3: expand built-in or workspace slash skills (`/review`, `/bugfix`, ...).
            let mut skill_reg = crate::agent::skills::SkillRegistry::with_builtins();
            let _ = skill_reg.load_workspace_skills(&workspace_root_for_mem);
            let effective_prompt =
                if let Some((skill_name, expanded)) = skill_reg.expand_slash_command(&text) {
                    let _ = tx
                        .send(AgentEvent::Notice(format!("⚡ Skill /{skill_name} active")))
                        .await;
                    expanded
                } else {
                    text
                };
            let (expanded_user, attached, missing) =
                expand_file_mentions_detailed(&effective_prompt, &executor).await;
            if !attached.is_empty() {
                let _ = tx
                    .send(AgentEvent::Notice(format!(
                        "📎 Attached: {}",
                        attached.join(", ")
                    )))
                    .await;
            }
            if !missing.is_empty() {
                let _ = tx
                    .send(AgentEvent::Notice(format!(
                        "⚠ Could not attach @{} (not found inside workspace root)",
                        missing.join(", @")
                    )))
                    .await;
            }
            let (global_mem, mem) = tokio::task::spawn_blocking(move || {
                let g = global_mem_path
                    .as_deref()
                    .map(knowledge::load_global_memory)
                    .unwrap_or_default();
                let p = knowledge::load_project_memory(&workspace_root_for_mem);
                (g, p)
            })
            .await
            .unwrap_or_default();
            let mut messages = prior_messages;
            if !global_mem.trim().is_empty() {
                if let Some(sys) = messages.first_mut() {
                    sys.content.push_str("\n\nGlobal Memory:\n");
                    sys.content.push_str(global_mem.trim());
                }
            }
            if !mem.trim().is_empty() {
                if let Some(sys) = messages.first_mut() {
                    sys.content.push_str("\n\nProject Memory:\n");
                    sys.content.push_str(mem.trim());
                }
            }
            messages.push(Message::user(expanded_user));
            let mut agent = Agent::new(provider, executor).with_pipeline(live_pipeline);
            // Honor the configured step, context, and mode settings.
            agent.max_steps = max_steps;
            agent.max_context_tokens = max_context_tokens;
            agent.mode = active_mode;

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
            "New chat started (history file preserved)".into(),
        )];
    }

    fn create_new_task(&mut self) {
        let entry = self
            .task_store
            .create_task("Untitled task", self.active_mode);
        self.task_store
            .set_workspace(&entry.id, self.cfg.workspace_root.clone());
        let _ = self.task_store.save(&self.tasks_path);
        self.history_path = self.task_store.history_path_for(&self.data_dir, &entry.id);
        self.active_task_id = Some(entry.id);
        self.transcript.clear();
        self.streaming_idx = None;
        self.run_counter = 0;
        self.chat = vec![ChatLine::Status(format!(
            "Created task in {} mode (workspace: {})",
            self.active_mode.label(),
            self.cfg.workspace_root.display()
        ))];
        self.refresh_workspace_files();
        self.refresh_git_review();
        self.refresh_knowledge();
    }

    fn switch_task(&mut self, task_id: &str) {
        let Some(entry) = self
            .task_store
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .cloned()
        else {
            return;
        };
        self.active_mode = entry.mode;
        self.active_task_id = Some(entry.id.clone());
        self.history_path = self.task_store.history_path_for(&self.data_dir, &entry.id);
        // Dynamically load the task's workspace directory if present and valid.
        if let Some(ws) = entry.workspace_root {
            if ws.is_dir() && ws != self.cfg.workspace_root {
                self.set_workspace_root(ws);
            }
        }
        let mut stored = history::load_tail(&self.history_path, self.cfg.history_tail_lines.max(1))
            .unwrap_or_default();
        if let Some(first_user) = stored.iter().position(|m| m.role == "user") {
            stored.drain(0..first_user);
        }
        self.chat = Self::history_chat_lines(&stored);
        if self.busy && self.running_task_id.as_deref() != Some(entry.id.as_str()) {
            self.chat.push(ChatLine::Status(
                "⏳ Another task is running in the background — click it in Tasks to watch live output."
                    .into(),
            ));
        }
        self.transcript = history::transcript_from_stored(&stored);
        self.run_counter = history::max_run_id(&stored);
        self.streaming_idx = None;
    }

    /// Dynamically switch the active workspace root, persist it on the active task
    /// and config, and immediately reload Files, Git, and Wiki.
    fn set_workspace_root(&mut self, path: PathBuf) {
        match path.canonicalize() {
            Ok(canon) if canon.is_dir() => {
                self.cfg.workspace_root = canon.clone();
                self.edit_root = canon.display().to_string();
                if let Some(tid) = self.active_task_id.clone() {
                    self.task_store.set_workspace(&tid, canon.clone());
                    let _ = self.task_store.save(&self.tasks_path);
                }
                let _ = self.cfg.save(&self.cfg_path);
                self.selected_file = None;
                self.selected_file_content.clear();
                self.chat.push(ChatLine::Status(format!(
                    "Workspace changed to {}",
                    canon.display()
                )));
                self.refresh_workspace_files();
                self.refresh_git_review();
                self.refresh_knowledge();
            }
            Ok(p) => {
                self.chat.push(ChatLine::Status(format!(
                    "⚠ Not a directory: {}",
                    p.display()
                )));
            }
            Err(e) => {
                self.chat.push(ChatLine::Status(format!(
                    "⚠ Invalid workspace directory {}: {e}",
                    path.display()
                )));
            }
        }
    }

    /// Launch a native Linux file/folder chooser (`zenity` or `kdialog`) in the background.
    fn browse_linux_path(&mut self, directory: bool) {
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        self.workspace_rx = Some(rx);
        self.rt.spawn(async move {
            let picked = tokio::task::spawn_blocking(move || pick_linux_path_blocking(directory))
                .await
                .ok()
                .flatten();
            if let Some(path) = picked {
                let ev = if directory {
                    WorkspaceUiEvent::WorkspaceDirPicked(path)
                } else {
                    WorkspaceUiEvent::GgufFilePicked(path)
                };
                let _ = tx.send(ev).await;
            }
        });
    }

    fn compact_context(&mut self) {
        if self.busy || self.transcript.is_empty() {
            return;
        }
        let before = approximate_tokens(&self.transcript);
        let target = (before / 2).max(256);
        self.transcript = trim_to_budget(&self.transcript, target);
        let after = approximate_tokens(&self.transcript);
        self.chat.push(ChatLine::Status(format!(
            "Compacted context: ~{before} -> ~{after} est. tokens"
        )));
    }

    fn drain_events(&mut self) {
        let viewing_running = self.active_task_id == self.running_task_id;
        if let Some(rx) = &mut self.pending {
            loop {
                match rx.try_recv() {
                    Ok(AgentEvent::Token(delta)) => {
                        if viewing_running {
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
                    }
                    Ok(AgentEvent::StepStarted {
                        step, tool_name, ..
                    }) => {
                        if viewing_running {
                            self.streaming_idx = None;
                            self.chat
                                .push(ChatLine::Status(format!("▶ step {step}: {tool_name} …")));
                        }
                    }
                    Ok(AgentEvent::StepDone {
                        step,
                        tool_name,
                        arguments,
                        result,
                    }) => {
                        if viewing_running {
                            let args_str = serde_json::to_string_pretty(&arguments).ok();
                            self.chat.push(ChatLine::Tool {
                                // P-5: header built once, not per frame.
                                header: format!("🔧 {tool_name} (step {step})"),
                                arguments: args_str,
                                result,
                            });
                        }
                    }
                    Ok(AgentEvent::Finished {
                        final_text,
                        messages,
                    }) => {
                        if viewing_running {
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
                        } else {
                            self.chat
                                .push(ChatLine::Status("✓ Background task finished.".into()));
                        }
                        self.abort_handle = None;
                        self.busy = false;
                        if let Some(tid) = self.running_task_id.take() {
                            if self
                                .task_store
                                .set_status(&tid, crate::agent::tasks::TaskStatus::Done)
                            {
                                let _ = self.task_store.save(&self.tasks_path);
                            }
                        }
                        // v2.0 M3: Auto-Memory — distill RULE:/LESSON:/DECISION: notes in background.
                        if let Some(ChatLine::Assistant(last_reply)) = self.chat.last() {
                            let reply_clone = last_reply.clone();
                            let root_clone = self.cfg.workspace_root.clone();
                            self.rt.spawn(async move {
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _ = knowledge::extract_and_save_auto_memory(
                                        &root_clone,
                                        &reply_clone,
                                    );
                                })
                                .await;
                            });
                        }
                    }
                    Ok(AgentEvent::Notice(text)) => {
                        if viewing_running {
                            self.chat.push(ChatLine::Status(text));
                        }
                    }
                    Ok(AgentEvent::Failed { error }) => {
                        if viewing_running {
                            // B-6: roll back the failed turn's user message so a
                            // retry does not duplicate it.
                            if self.transcript.last().is_some_and(|m| m.role == Role::User) {
                                self.transcript.pop();
                            }
                            self.chat.push(ChatLine::Status(format!("✖ {error}")));
                        } else {
                            self.chat.push(ChatLine::Status(format!(
                                "✖ Background task failed: {error}"
                            )));
                        }
                        self.streaming_idx = None;
                        self.abort_handle = None;
                        self.busy = false;
                        if let Some(tid) = self.running_task_id.take() {
                            if self
                                .task_store
                                .set_status(&tid, crate::agent::tasks::TaskStatus::Failed)
                            {
                                let _ = self.task_store.save(&self.tasks_path);
                            }
                        }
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
                        if path_str.ends_with(".gguf") {
                            self.edit_gguf_model_path = path_str.clone();
                        }
                        let msg = if skipped {
                            format!("ℹ HF model already cached (skipped): {path_str}")
                        } else if path_str.ends_with(".gguf") {
                            format!(
                                "✅ HF GGUF downloaded: {path_str} (path filled in GGUF settings)"
                            )
                        } else {
                            format!("✅ HF file downloaded: {path_str}")
                        };
                        self.chat.push(ChatLine::Status(msg));
                        hf_done = true;
                    }
                    Ok(HfUiEvent::SafetensorsDone(res)) => {
                        self.hf_downloading = false;
                        let dir_str = res.repo_dir.to_string_lossy().into_owned();
                        let runner_hint = match detect_safetensors_runner() {
                            Some("vllm") => {
                                format!("Serve with: vllm serve {dir_str} --port 8000 (then pick OpenAI-compat)")
                            }
                            Some(bin) => {
                                format!("Detected {bin} on PATH — serve {dir_str} as OpenAI-compat")
                            }
                            None => {
                                format!("Install vllm/sglang to serve {dir_str} on OpenAI-compat")
                            }
                        };
                        self.chat.push(ChatLine::Status(format!(
                            "✅ Safetensors repo ready ({} downloaded, {} cached, {} shard(s)) at {dir_str}. {runner_hint}",
                            res.files_downloaded,
                            res.files_skipped,
                            res.weight_files.len(),
                        )));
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

        // Drain v0.6 workspace/git events.
        let mut ws_done = false;
        let mut picked_ws_dir: Option<PathBuf> = None;
        if let Some(rx) = &mut self.workspace_rx {
            loop {
                match rx.try_recv() {
                    Ok(WorkspaceUiEvent::FilesLoaded(files)) => {
                        self.workspace_files = files;
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::FilePreview { path, content }) => {
                        self.selected_file = Some(path);
                        self.selected_file_content = content;
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::GitLoaded { review, snapshots }) => {
                        self.git_review = Some(review);
                        self.git_snapshots = snapshots;
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::KnowledgeLoaded { memory, cards }) => {
                        self.project_memory = memory;
                        self.knowledge_cards = cards;
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::WikiGenerated(wiki)) => {
                        self.repo_wiki_preview = wiki;
                        self.chat.push(ChatLine::Status(
                            "Repo Wiki generated at .ai-studio/repo-wiki.md".into(),
                        ));
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::SecurityScanned(findings)) => {
                        self.security_findings = Some(findings);
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::ForgeDone(results)) => {
                        self.forge_running = false;
                        self.forge_results = results;
                        self.chat.push(ChatLine::Status(format!(
                            "Forge finished {} worker(s)",
                            self.forge_results.len()
                        )));
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::WebFetched(res)) => {
                        self.web_fetching = false;
                        match res {
                            Ok(snap) => {
                                self.web_snapshot = Some(snap);
                            }
                            Err(e) => {
                                self.chat
                                    .push(ChatLine::Status(format!("Web fetch failed: {e}")));
                            }
                        }
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::WorkspaceDirPicked(path)) => {
                        picked_ws_dir = Some(path);
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::GgufFilePicked(path)) => {
                        self.edit_gguf_model_path = path.display().to_string();
                        ws_done = true;
                    }
                    Ok(WorkspaceUiEvent::ActionResult(msg)) => {
                        self.chat.push(ChatLine::Status(msg));
                        ws_done = true;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        ws_done = true;
                        break;
                    }
                }
            }
        }
        if ws_done {
            self.workspace_rx = None;
        }
        if let Some(path) = picked_ws_dir {
            self.set_workspace_root(path);
        }
    }

    fn refresh_workspace_files(&mut self) {
        let root = self.cfg.workspace_root.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        self.workspace_rx = Some(rx);
        self.rt.spawn(async move {
            let files = tokio::task::spawn_blocking(move || {
                workspace::list_workspace_files(&root, 500).unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            let _ = tx.send(WorkspaceUiEvent::FilesLoaded(files)).await;
        });
    }

    /// Single factory for `ToolExecutor` + `ToolPipeline` shared by chat and Forge (R5-S3).
    fn build_executor_and_pipeline(&self) -> (ToolExecutor, Arc<ToolPipeline>) {
        let executor = ToolExecutor::from_config(&self.cfg);
        let mut pipeline = ToolPipeline::new(self.harness.events());
        pipeline.add_middleware(Arc::new(PolicyMiddleware::new(
            self.cfg.tool_policy.clone(),
        )));
        pipeline.add_middleware(Arc::new(SecretRedactionMiddleware));
        pipeline.add_middleware(Arc::new(OutputCapMiddleware::new(
            self.cfg.max_output_bytes.max(1024),
        )));
        (executor, Arc::new(pipeline))
    }

    fn preview_workspace_file(&mut self, rel_path: String) {
        let root = self.cfg.workspace_root.clone();
        let cap = self.cfg.max_output_bytes.max(1024);
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        self.workspace_rx = Some(rx);
        self.rt.spawn(async move {
            let mut exe = ToolExecutor::new(root);
            exe.max_output_bytes = cap;
            let content = match exe
                .execute("read_file", &serde_json::json!({"path": rel_path}))
                .await
            {
                Ok(c) => c,
                Err(e) => format!("[could not read file: {e}]"),
            };
            let _ = tx
                .send(WorkspaceUiEvent::FilePreview {
                    path: rel_path,
                    content,
                })
                .await;
        });
    }

    fn refresh_git_review(&mut self) {
        let root = self.cfg.workspace_root.clone();
        let cap = self.cfg.max_output_bytes.max(1024);
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        self.workspace_rx = Some(rx);
        self.rt.spawn(async move {
            let (review, snapshots) = tokio::task::spawn_blocking(move || {
                let r = workspace::inspect_git(&root, cap);
                let s = workspace::list_snapshots(&root).unwrap_or_default();
                (r, s)
            })
            .await
            .unwrap_or_else(|e| (Err(format!("git task failed: {e}")), Vec::new()));
            let _ = tx
                .send(WorkspaceUiEvent::GitLoaded { review, snapshots })
                .await;
        });
    }

    fn refresh_knowledge(&mut self) {
        let root = self.cfg.workspace_root.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        self.workspace_rx = Some(rx);
        self.rt.spawn(async move {
            let (memory, cards) = tokio::task::spawn_blocking(move || {
                let m = knowledge::load_project_memory(&root);
                let c = knowledge::list_cards(&root).unwrap_or_default();
                (m, c)
            })
            .await
            .unwrap_or_else(|_| (String::new(), Vec::new()));
            let _ = tx
                .send(WorkspaceUiEvent::KnowledgeLoaded { memory, cards })
                .await;
        });
    }

    fn toggle_right_tab(&mut self, tab: RightTab) {
        if self.right_drawer == Some(tab) {
            self.right_drawer = None;
            return;
        }
        self.right_drawer = Some(tab);
        match tab {
            RightTab::Files => self.refresh_workspace_files(),
            RightTab::Git => self.refresh_git_review(),
            RightTab::Knowledge => self.refresh_knowledge(),
            RightTab::Forge | RightTab::Canvas | RightTab::Monitor | RightTab::Settings => {}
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
        if repo.is_empty() {
            self.chat.push(ChatLine::Status(
                "⚠ enter HF repo id (e.g. Qwen/... or google/gemma-...)".into(),
            ));
            return;
        }
        if file.is_empty() {
            self.start_hf_safetensors_download();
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

    fn start_hf_safetensors_download(&mut self) {
        if self.hf_downloading {
            return;
        }
        let repo = self.hf_repo.trim().to_string();
        if repo.is_empty() {
            self.chat.push(ChatLine::Status(
                "⚠ enter HF repo id (e.g. google/gemma-4-26B-A4B-it)".into(),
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
        self.chat.push(ChatLine::Status(format!(
            "⬇ downloading Safetensors repo {repo} (weights + config + tokenizer) …"
        )));

        self.rt.spawn(async move {
            let dl = HfDownloader::new(cache_dir);
            let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel::<DownloadProgress>(64);
            let fwd_tx = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(p) = prog_rx.recv().await {
                    let _ = fwd_tx.send(HfUiEvent::Progress(p)).await;
                }
            });
            let res = dl.download_safetensors_repo(&repo, prog_tx).await;
            let _ = fwd.await;
            match res {
                Ok(summary) => {
                    let _ = tx.send(HfUiEvent::SafetensorsDone(summary)).await;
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

        self.backend_seam.swap_from_config(&self.cfg);
        self.provider = self.backend_seam.provider();
        self.harness.emit(
            "backend.swapped",
            serde_json::json!({"kind": self.backend_seam.descriptor().kind, "model": self.cfg.model}),
        );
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
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let tasks_btn = if self.show_tasks {
                egui::Button::new(
                    egui::RichText::new("Tasks")
                        .size(12.5)
                        .color(egui::Color32::WHITE),
                )
                .fill(theme::ACCENT)
            } else {
                egui::Button::new(
                    egui::RichText::new("Tasks")
                        .size(12.5)
                        .color(theme::TEXT_PRIMARY),
                )
                .fill(theme::BG_ELEVATED)
            };
            if ui.add(tasks_btn).clicked() {
                self.show_tasks = !self.show_tasks;
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("ai-studio-agent")
                    .strong()
                    .size(15.5)
                    .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(6.0);

            // Active backend & model pill.
            let (dot_color, state_label) = if self.busy {
                (theme::ACCENT, "working")
            } else {
                (theme::SUCCESS, "ready")
            };
            theme::badge_frame(theme::BG_ELEVATED, theme::BORDER_SUBTLE).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(egui::RichText::new("●").size(10.0).color(dot_color));
                    ui.label(
                        egui::RichText::new(format!(
                            "{} / {}",
                            self.provider.name(),
                            self.cfg.model
                        ))
                        .size(12.5)
                        .color(theme::TEXT_PRIMARY),
                    );
                    ui.label(
                        egui::RichText::new(state_label)
                            .size(11.5)
                            .color(theme::TEXT_MUTED),
                    );
                });
            });

            if let Some(gs) = &self.gguf_status {
                theme::badge_frame(theme::BG_TOOL, theme::BORDER_SUBTLE).show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(gs.as_str())
                            .size(11.5)
                            .color(theme::TEXT_MUTED),
                    );
                });
            }
            if self.gguf_running
                && ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Stop GGUF")
                                .size(12.0)
                                .color(theme::DANGER),
                        )
                        .fill(theme::BG_ELEVATED),
                    )
                    .clicked()
            {
                self.stop_gguf_async();
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let help_btn = if self.show_help {
                    egui::Button::new(
                        egui::RichText::new("?")
                            .size(12.5)
                            .color(egui::Color32::WHITE),
                    )
                    .fill(theme::ACCENT)
                } else {
                    egui::Button::new(
                        egui::RichText::new("?")
                            .size(12.5)
                            .color(theme::TEXT_PRIMARY),
                    )
                    .fill(theme::BG_ELEVATED)
                };
                if ui.add(help_btn).on_hover_text("Help & shortcuts").clicked() {
                    self.show_help = !self.show_help;
                }
                for (tab, label) in [
                    (RightTab::Settings, "Settings"),
                    (RightTab::Monitor, "Monitor"),
                    (RightTab::Canvas, "Canvas"),
                    (RightTab::Forge, "Forge"),
                    (RightTab::Knowledge, "Wiki"),
                    (RightTab::Git, "Git"),
                    (RightTab::Files, "Files"),
                ] {
                    let active = self.right_drawer == Some(tab);
                    let btn = if active {
                        egui::Button::new(
                            egui::RichText::new(label)
                                .size(12.5)
                                .color(egui::Color32::WHITE),
                        )
                        .fill(theme::ACCENT)
                    } else {
                        egui::Button::new(
                            egui::RichText::new(label)
                                .size(12.5)
                                .color(theme::TEXT_PRIMARY),
                        )
                        .fill(theme::BG_ELEVATED)
                    };
                    if ui.add(btn).clicked() {
                        self.toggle_right_tab(tab);
                    }
                }
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(
                            egui::RichText::new("New chat")
                                .size(12.5)
                                .color(theme::TEXT_PRIMARY),
                        )
                        .fill(theme::BG_ELEVATED),
                    )
                    .on_hover_text("Start a fresh conversation (history.jsonl stays untouched)")
                    .clicked()
                {
                    self.new_chat();
                }
                if ui
                    .add_enabled(
                        !self.busy && !self.transcript.is_empty(),
                        egui::Button::new(
                            egui::RichText::new("Compact")
                                .size(12.5)
                                .color(theme::TEXT_PRIMARY),
                        )
                        .fill(theme::BG_ELEVATED),
                    )
                    .on_hover_text("Compact live context to save tokens (v0.5 context-compaction)")
                    .clicked()
                {
                    self.compact_context();
                }
            });
        });

        if let Some(p) = self.hf_progress {
            if self.hf_downloading {
                ui.add_space(6.0);
                let frac = p
                    .total
                    .filter(|&t| t > 0)
                    .map(|t| (p.downloaded as f32 / t as f32).clamp(0.0, 1.0))
                    .unwrap_or(0.0);
                let label = match p.total {
                    Some(t) => format!(
                        "Downloading GGUF: {:.1} / {:.1} MB",
                        p.downloaded as f64 / 1_048_576.0,
                        t as f64 / 1_048_576.0
                    ),
                    None => format!(
                        "Downloading GGUF: {:.1} MB",
                        p.downloaded as f64 / 1_048_576.0
                    ),
                };
                ui.add(egui::ProgressBar::new(frac).fill(theme::ACCENT).text(label));
            }
        }
        ui.add_space(2.0);
    }

    fn task_sidebar(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            // Active workspace switcher card (Qwen Code desktop style).
            let ws_name = self
                .cfg
                .workspace_root
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("workspace")
                .to_string();
            egui::Frame::new()
                .fill(theme::BG_SURFACE)
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("📁 {ws_name}"))
                                .strong()
                                .size(12.5)
                                .color(theme::TEXT_PRIMARY),
                        )
                        .on_hover_text(self.cfg.workspace_root.display().to_string());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Switch…").clicked() {
                                self.browse_linux_path(true);
                            }
                        });
                    });
                });
            ui.add_space(6.0);

            if ui
                .add(
                    egui::Button::new(
                        egui::RichText::new("+ New task")
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(theme::ACCENT)
                    .min_size(egui::vec2(ui.available_width(), 30.0)),
                )
                .clicked()
            {
                self.create_new_task();
            }
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.task_filter)
                    .hint_text("Search sessions…")
                    .desired_width(ui.available_width()),
            );
            ui.add_space(4.0);
            let counts = self.task_store.kanban_counts();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "RUN {} · DONE {} · TODO {}",
                        counts.running, counts.done, counts.todo
                    ))
                    .size(10.5)
                    .color(theme::TEXT_MUTED),
                );
            });
            ui.separator();

            let query = self.task_filter.trim().to_lowercase();
            let mut clicked_id: Option<String> = None;
            egui::ScrollArea::vertical()
                .auto_shrink([false; 2])
                .show(ui, |ui| {
                    if self.task_store.tasks.is_empty() {
                        ui.label(
                            egui::RichText::new(
                                "No saved tasks yet. Click + New task to organize work.",
                            )
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                        );
                    }
                    for task in self.task_store.tasks.iter().rev() {
                        if !query.is_empty() && !task.title.to_lowercase().contains(&query) {
                            continue;
                        }
                        let is_active = self.active_task_id.as_deref() == Some(task.id.as_str());
                        let bg = if is_active {
                            theme::BG_USER
                        } else {
                            theme::BG_SURFACE
                        };
                        let border = if is_active {
                            theme::BORDER_USER
                        } else {
                            theme::BORDER_SUBTLE
                        };
                        egui::Frame::new()
                            .fill(bg)
                            .stroke(egui::Stroke::new(1.0, border))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let resp = ui
                                    .vertical(|ui| {
                                        ui.label(
                                            egui::RichText::new(task.title.as_str())
                                                .size(12.5)
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(task.mode.label())
                                                    .size(11.0)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                            let badge_color = match task.status {
                                                crate::agent::tasks::TaskStatus::Running => {
                                                    theme::ACCENT
                                                }
                                                crate::agent::tasks::TaskStatus::Done => {
                                                    theme::SUCCESS
                                                }
                                                crate::agent::tasks::TaskStatus::Failed => {
                                                    theme::DANGER
                                                }
                                                crate::agent::tasks::TaskStatus::WaitingApproval => {
                                                    theme::WARNING
                                                }
                                                crate::agent::tasks::TaskStatus::Todo => {
                                                    theme::TEXT_MUTED
                                                }
                                            };
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "[{}]",
                                                    task.status.label()
                                                ))
                                                .size(10.5)
                                                .color(badge_color),
                                            );
                                        });
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.clicked() {
                                    clicked_id = Some(task.id.clone());
                                }
                            });
                        ui.add_space(5.0);
                    }
                });
            if let Some(id) = clicked_id {
                self.switch_task(&id);
            }
        });
    }

    fn right_workbench_drawer(&mut self, ui: &mut egui::Ui, tab: RightTab) {
        ui.horizontal(|ui| {
            let title = match tab {
                RightTab::Files => "Workspace files",
                RightTab::Git => "Review & commit",
                RightTab::Knowledge => "Knowledge & security",
                RightTab::Forge => "Forge & automations",
                RightTab::Canvas => "Canvas, web & desktop",
                RightTab::Monitor => "Task monitor",
                RightTab::Settings => "Settings",
            };
            ui.label(
                egui::RichText::new(title)
                    .strong()
                    .size(15.5)
                    .color(theme::TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Close").clicked() {
                    self.right_drawer = None;
                }
            });
        });
        ui.separator();

        match tab {
            RightTab::Files => self.files_tab(ui),
            RightTab::Git => self.git_tab(ui),
            RightTab::Knowledge => self.knowledge_tab(ui),
            RightTab::Forge => self.forge_tab(ui),
            RightTab::Canvas => self.canvas_tab(ui),
            RightTab::Monitor => self.monitor_tab(ui),
            RightTab::Settings => self.settings_drawer(ui),
        }
    }

    fn render_canvas_blocks(ui: &mut egui::Ui, blocks: &[CanvasBlock]) {
        for b in blocks {
            match b {
                CanvasBlock::Heading { level, text } => {
                    let size = match level {
                        1 => 16.0,
                        2 => 14.0,
                        _ => 12.5,
                    };
                    ui.label(
                        egui::RichText::new(text.as_str())
                            .strong()
                            .size(size)
                            .color(theme::TEXT_PRIMARY),
                    );
                }
                CanvasBlock::Bullet(text) => {
                    ui.label(
                        egui::RichText::new(format!("• {text}"))
                            .size(12.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                }
                CanvasBlock::CodeBlock { lang, code } => {
                    egui::Frame::new()
                        .fill(theme::BG_TOOL)
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            if !lang.is_empty() {
                                ui.label(
                                    egui::RichText::new(lang.as_str())
                                        .size(10.0)
                                        .color(theme::TEXT_MUTED),
                                );
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(code.as_str())
                                        .monospace()
                                        .size(11.5)
                                        .color(theme::TEXT_PRIMARY),
                                )
                                .wrap(),
                            );
                        });
                }
                CanvasBlock::Paragraph(text) => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(text.as_str())
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                }
            }
            ui.add_space(3.0);
        }
    }

    fn canvas_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("canvas-scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                // 1. Output Canvas / Slides / Static Site Export
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Output canvas & presentations")
                            .strong()
                            .size(13.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Export HTML site").clicked() {
                            let root = self.cfg.workspace_root.clone();
                            let md = self.canvas_source.clone();
                            let (tx, rx) = tokio::sync::mpsc::channel(2);
                            self.workspace_rx = Some(rx);
                            self.rt.spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    canvas::save_static_site(&root, "AI Studio Site", &md)
                                })
                                .await;
                                let msg = match res {
                                    Ok(Ok(path)) => format!("Site exported to {}", path.display()),
                                    Ok(Err(e)) => format!("Site export failed: {e}"),
                                    Err(e) => format!("Site export task failed: {e}"),
                                };
                                let _ = tx.send(WorkspaceUiEvent::ActionResult(msg)).await;
                            });
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.canvas_slides_mode, false, "Document");
                    ui.selectable_value(&mut self.canvas_slides_mode, true, "Slides");
                });
                ui.add_space(4.0);
                egui::CollapsingHeader::new("Edit Markdown source")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.canvas_source)
                                .desired_rows(5)
                                .desired_width(ui.available_width()),
                        );
                    });
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(theme::BG_ELEVATED)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.canvas_slides_mode {
                            let slides = canvas::parse_slides(&self.canvas_source);
                            if slides.is_empty() {
                                ui.label("Add slides separated by ---");
                            } else {
                                let max_idx = slides.len() - 1;
                                if self.canvas_slide_idx > max_idx {
                                    self.canvas_slide_idx = max_idx;
                                }
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            self.canvas_slide_idx > 0,
                                            egui::Button::new("Prev").small(),
                                        )
                                        .clicked()
                                    {
                                        self.canvas_slide_idx -= 1;
                                    }
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "Slide {} / {}",
                                            self.canvas_slide_idx + 1,
                                            slides.len()
                                        ))
                                        .size(11.5)
                                        .color(theme::TEXT_MUTED),
                                    );
                                    if ui
                                        .add_enabled(
                                            self.canvas_slide_idx < max_idx,
                                            egui::Button::new("Next").small(),
                                        )
                                        .clicked()
                                    {
                                        self.canvas_slide_idx += 1;
                                    }
                                });
                                ui.separator();
                                Self::render_canvas_blocks(
                                    ui,
                                    &slides[self.canvas_slide_idx].blocks,
                                );
                            }
                        } else {
                            let blocks = canvas::parse_markdown_blocks(&self.canvas_source);
                            Self::render_canvas_blocks(ui, &blocks);
                        }
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Self-Hosted Web Fetch (Hirara-style, zero API key)
                ui.label(
                    egui::RichText::new("Self-hosted web fetch (no API key)")
                        .strong()
                        .size(13.0)
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.web_url_input)
                            .hint_text("https://docs.rs/...")
                            .desired_width((ui.available_width() - 68.0).max(110.0)),
                    );
                    if ui
                        .add_enabled(
                            !self.web_fetching && !self.web_url_input.trim().is_empty(),
                            egui::Button::new(if self.web_fetching { "…" } else { "Fetch" }),
                        )
                        .clicked()
                    {
                        self.web_fetching = true;
                        let url = self.web_url_input.trim().to_string();
                        let cap = self.cfg.max_output_bytes.max(4096);
                        let (tx, rx) = tokio::sync::mpsc::channel(2);
                        self.workspace_rx = Some(rx);
                        self.rt.spawn(async move {
                            let res = canvas::fetch_webpage_text(&url, cap).await;
                            let _ = tx.send(WorkspaceUiEvent::WebFetched(res)).await;
                        });
                    }
                });
                if let Some(snap) = self.web_snapshot.clone() {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::BG_TOOL)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(
                                        snap.title.as_deref().unwrap_or(&snap.url),
                                    )
                                    .strong()
                                    .size(12.0)
                                    .color(theme::TEXT_PRIMARY),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("+ Attach").clicked() {
                                            let snippet: String =
                                                snap.text.chars().take(2000).collect();
                                            if !self.input.is_empty() && !self.input.ends_with('\n')
                                            {
                                                self.input.push('\n');
                                            }
                                            self.input.push_str(&format!(
                                                "[Web: {}]\n{}",
                                                snap.url, snippet
                                            ));
                                        }
                                    },
                                );
                            });
                            let preview: String = snap.text.chars().take(260).collect();
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(preview)
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        });
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 3. Linux Computer-Use Capabilities (explicit user approval)
                ui.label(
                    egui::RichText::new("Linux computer-use (guarded)")
                        .strong()
                        .size(13.0)
                        .color(theme::TEXT_PRIMARY),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "Session: {} · grim={} scrot={} xdotool={} ydotool={} chromium={} firefox={}",
                        self.desktop_caps.session,
                        self.desktop_caps.has_grim,
                        self.desktop_caps.has_scrot,
                        self.desktop_caps.has_xdotool,
                        self.desktop_caps.has_ydotool,
                        self.desktop_caps.has_chromium,
                        self.desktop_caps.has_firefox,
                    ))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                if ui.button("Capture screenshot (explicit)").clicked() {
                    let root = self.cfg.workspace_root.clone();
                    let caps = self.desktop_caps.clone();
                    let (tx, rx) = tokio::sync::mpsc::channel(2);
                    self.workspace_rx = Some(rx);
                    self.rt.spawn(async move {
                        let msg = tokio::task::spawn_blocking(move || {
                            let dir = root.join(".ai-studio");
                            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                            let out = dir.join("screenshot.png");
                            let (prog, args) = canvas::build_screenshot_command(&caps, &out)?;
                            let status = std::process::Command::new(&prog)
                                .args(&args)
                                .status()
                                .map_err(|e| format!("{prog} failed: {e}"))?;
                            if status.success() {
                                Ok(format!("Screenshot saved to {}", out.display()))
                            } else {
                                Err(format!("{prog} exited with {status}"))
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("screenshot task failed: {e}")))
                        .unwrap_or_else(|e| format!("Screenshot error: {e}"));
                        let _ = tx.send(WorkspaceUiEvent::ActionResult(msg)).await;
                    });
                }
            });
    }

    fn forge_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("forge-scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                // 1. Forge parallel multi-worker runner
                ui.label(
                    egui::RichText::new("Forge — parallel workers")
                        .strong()
                        .size(13.0)
                        .color(theme::TEXT_PRIMARY),
                );
                ui.label(
                    egui::RichText::new(
                        "Enter one independent task per line. Workers run in parallel (up to 3 concurrent).",
                    )
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::multiline(&mut self.forge_prompts_text)
                        .hint_text("Audit src/config.rs\nSummarize tests/server.rs")
                        .desired_rows(4)
                        .desired_width(ui.available_width()),
                );
                ui.add_space(4.0);
                if ui
                    .add_enabled(
                        !self.forge_running && !self.forge_prompts_text.trim().is_empty(),
                        egui::Button::new(if self.forge_running {
                            "Running workers…"
                        } else {
                            "Run Forge"
                        }),
                    )
                    .clicked()
                {
                    let tasks: Vec<ForgeTask> = self
                        .forge_prompts_text
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .enumerate()
                        .map(|(i, line)| ForgeTask {
                            title: format!("Worker {}", i + 1),
                            prompt: line.to_string(),
                        })
                        .collect();
                    if !tasks.is_empty() {
                        self.forge_running = true;
                        let provider = self.provider.clone();
                        let (executor, pipeline) = self.build_executor_and_pipeline();
                        let model = self.cfg.model.clone();
                        let mode = self.active_mode;
                        let max_steps = self.cfg.max_steps;
                        let max_ctx = self.cfg.max_context_tokens;
                        let (tx, rx) = tokio::sync::mpsc::channel(2);
                        self.workspace_rx = Some(rx);
                        self.rt.spawn(async move {
                            let res = run_forge_parallel(
                                provider,
                                executor,
                                Some(pipeline),
                                model,
                                mode,
                                max_steps,
                                max_ctx,
                                tasks,
                                3,
                            )
                            .await;
                            let _ = tx.send(WorkspaceUiEvent::ForgeDone(res)).await;
                        });
                    }
                }
                for r in &self.forge_results {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::BG_ELEVATED)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            let badge = if r.ok { "OK" } else { "ERR" };
                            let color = if r.ok { theme::SUCCESS } else { theme::DANGER };
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(r.title.as_str())
                                        .strong()
                                        .size(12.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.label(egui::RichText::new(badge).size(11.0).color(color));
                            });
                            let preview: String = r.output.chars().take(240).collect();
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(preview)
                                        .size(11.5)
                                        .color(theme::TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        });
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Saved local automations
                ui.label(
                    egui::RichText::new("Local automations")
                        .strong()
                        .size(13.0)
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_auto_name)
                        .hint_text("Automation name (e.g. Security check)")
                        .desired_width(ui.available_width()),
                );
                ui.add_space(3.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_auto_prompt)
                        .hint_text("Prompt to run when triggered…")
                        .desired_width(ui.available_width()),
                );
                ui.add_space(3.0);
                if ui.button("Add automation").clicked()
                    && !self.new_auto_name.trim().is_empty()
                    && !self.new_auto_prompt.trim().is_empty()
                {
                    let name = self.new_auto_name.trim().to_string();
                    let prompt = self.new_auto_prompt.trim().to_string();
                    self.new_auto_name.clear();
                    self.new_auto_prompt.clear();
                    self.automation_store.add_rule(name, prompt, 60);
                    let _ = self.automation_store.save(&self.automations_path);
                }

                let mut trigger_prompt: Option<String> = None;
                let mut toggle_id: Option<String> = None;
                let mut remove_id: Option<String> = None;
                for rule in &self.automation_store.rules {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::BG_ELEVATED)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(rule.name.as_str())
                                        .strong()
                                        .size(12.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Del").clicked() {
                                            remove_id = Some(rule.id.clone());
                                        }
                                        let lbl = if rule.enabled { "On" } else { "Off" };
                                        if ui.small_button(lbl).clicked() {
                                            toggle_id = Some(rule.id.clone());
                                        }
                                        if ui
                                            .add_enabled(!self.busy, egui::Button::new("Run").small())
                                            .clicked()
                                        {
                                            trigger_prompt = Some(rule.prompt.clone());
                                        }
                                    },
                                );
                            });
                            ui.label(
                                egui::RichText::new(rule.prompt.as_str())
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                            );
                        });
                }
                if let Some(id) = toggle_id {
                    self.automation_store.toggle_rule(&id);
                    let _ = self.automation_store.save(&self.automations_path);
                }
                if let Some(id) = remove_id {
                    self.automation_store.remove_rule(&id);
                    let _ = self.automation_store.save(&self.automations_path);
                }
                if let Some(prompt) = trigger_prompt {
                    self.input = prompt;
                    self.send();
                }
            });
    }

    fn knowledge_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("knowledge-scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                // 1. Persistent Project Memory (.ai-studio/memory.md)
                ui.label(
                    egui::RichText::new("Project memory (.ai-studio/memory.md)")
                        .strong()
                        .size(13.0)
                        .color(theme::TEXT_PRIMARY),
                );
                ui.label(
                    egui::RichText::new(
                        "Secret-redacted notes automatically injected into the system prompt.",
                    )
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_memory_note)
                            .hint_text("Remember project convention or fact…")
                            .desired_width((ui.available_width() - 86.0).max(110.0)),
                    );
                    if ui.button("Save note").clicked() && !self.new_memory_note.trim().is_empty() {
                        let root = self.cfg.workspace_root.clone();
                        let note = self.new_memory_note.trim().to_string();
                        self.new_memory_note.clear();
                        let (tx, rx) = tokio::sync::mpsc::channel(2);
                        self.workspace_rx = Some(rx);
                        self.rt.spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                knowledge::append_project_memory(&root, &note)?;
                                let memory = knowledge::load_project_memory(&root);
                                let cards = knowledge::list_cards(&root).unwrap_or_default();
                                Ok::<_, std::io::Error>((memory, cards))
                            })
                            .await;
                            match res {
                                Ok(Ok((memory, cards))) => {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::KnowledgeLoaded { memory, cards })
                                        .await;
                                }
                                Ok(Err(e)) => {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::ActionResult(format!(
                                            "Memory save failed: {e}"
                                        )))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::ActionResult(format!(
                                            "Memory task failed: {e}"
                                        )))
                                        .await;
                                }
                            }
                        });
                    }
                });
                if !self.project_memory.trim().is_empty() {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::BG_TOOL)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(self.project_memory.as_str())
                                        .monospace()
                                        .size(11.5)
                                        .color(theme::TEXT_PRIMARY),
                                )
                                .wrap(),
                            );
                        });
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. Repo Wiki (.ai-studio/repo-wiki.md)
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Repo Wiki")
                            .strong()
                            .size(13.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Generate Repo Wiki").clicked() {
                            let root = self.cfg.workspace_root.clone();
                            let (tx, rx) = tokio::sync::mpsc::channel(2);
                            self.workspace_rx = Some(rx);
                            self.rt.spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    knowledge::save_repo_wiki(&root).map(|(_, w)| w)
                                })
                                .await;
                                match res {
                                    Ok(Ok(wiki)) => {
                                        let _ =
                                            tx.send(WorkspaceUiEvent::WikiGenerated(wiki)).await;
                                    }
                                    Ok(Err(e)) => {
                                        let _ = tx
                                            .send(WorkspaceUiEvent::ActionResult(format!(
                                                "Repo Wiki failed: {e}"
                                            )))
                                            .await;
                                    }
                                    Err(e) => {
                                        let _ = tx
                                            .send(WorkspaceUiEvent::ActionResult(format!(
                                                "Repo Wiki task failed: {e}"
                                            )))
                                            .await;
                                    }
                                }
                            });
                        }
                    });
                });
                if !self.repo_wiki_preview.is_empty() {
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("wiki-preview")
                        .max_height(140.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(self.repo_wiki_preview.as_str())
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        });
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 3. Knowledge Cards & Workspace Import
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Knowledge cards")
                            .strong()
                            .size(13.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Refresh").clicked() {
                            self.refresh_knowledge();
                        }
                    });
                });
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.card_query)
                        .hint_text("Search cards…")
                        .desired_width(ui.available_width()),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.import_rel_path)
                            .hint_text("Import file e.g. docs/CHARTER.md")
                            .desired_width((ui.available_width() - 68.0).max(110.0)),
                    );
                    if ui.button("Import").clicked() && !self.import_rel_path.trim().is_empty() {
                        let root = self.cfg.workspace_root.clone();
                        let rel = self.import_rel_path.trim().to_string();
                        self.import_rel_path.clear();
                        let (tx, rx) = tokio::sync::mpsc::channel(2);
                        self.workspace_rx = Some(rx);
                        self.rt.spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                knowledge::import_markdown_file(&root, &rel)?;
                                let memory = knowledge::load_project_memory(&root);
                                let cards = knowledge::list_cards(&root).unwrap_or_default();
                                Ok::<_, String>((memory, cards))
                            })
                            .await;
                            match res {
                                Ok(Ok((memory, cards))) => {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::KnowledgeLoaded { memory, cards })
                                        .await;
                                }
                                Ok(Err(e)) => {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::ActionResult(format!(
                                            "Import failed: {e}"
                                        )))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::ActionResult(format!(
                                            "Import task failed: {e}"
                                        )))
                                        .await;
                                }
                            }
                        });
                    }
                });
                ui.add_space(4.0);
                egui::CollapsingHeader::new("New card")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_card_title)
                                .hint_text("Card title")
                                .desired_width(ui.available_width()),
                        );
                        ui.add_space(3.0);
                        ui.add(
                            egui::TextEdit::multiline(&mut self.new_card_body)
                                .hint_text("Card notes / Markdown…")
                                .desired_rows(3)
                                .desired_width(ui.available_width()),
                        );
                        ui.add_space(3.0);
                        if ui.button("Save card").clicked()
                            && !self.new_card_title.trim().is_empty()
                        {
                            let root = self.cfg.workspace_root.clone();
                            let title = self.new_card_title.trim().to_string();
                            let body = self.new_card_body.trim().to_string();
                            self.new_card_title.clear();
                            self.new_card_body.clear();
                            let card = KnowledgeCard {
                                id: title.clone(),
                                title,
                                tags: vec!["note".into()],
                                body,
                            };
                            let (tx, rx) = tokio::sync::mpsc::channel(2);
                            self.workspace_rx = Some(rx);
                            self.rt.spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    knowledge::save_card(&root, &card)?;
                                    let memory = knowledge::load_project_memory(&root);
                                    let cards = knowledge::list_cards(&root).unwrap_or_default();
                                    Ok::<_, std::io::Error>((memory, cards))
                                })
                                .await;
                                if let Ok(Ok((memory, cards))) = res {
                                    let _ = tx
                                        .send(WorkspaceUiEvent::KnowledgeLoaded { memory, cards })
                                        .await;
                                }
                            });
                        }
                    });

                let q = self.card_query.trim().to_lowercase();
                let mut attach_body: Option<String> = None;
                for card in &self.knowledge_cards {
                    if !q.is_empty()
                        && !card.title.to_lowercase().contains(&q)
                        && !card.body.to_lowercase().contains(&q)
                        && !card.tags.iter().any(|t| t.to_lowercase().contains(&q))
                    {
                        continue;
                    }
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(theme::BG_ELEVATED)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(card.title.as_str())
                                        .strong()
                                        .size(12.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("+ Attach").clicked() {
                                            attach_body = Some(format!(
                                                "[Knowledge: {}]\n{}",
                                                card.title, card.body
                                            ));
                                        }
                                    },
                                );
                            });
                            let preview: String = card.body.chars().take(120).collect();
                            ui.label(
                                egui::RichText::new(preview)
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                            );
                        });
                }
                if let Some(snippet) = attach_body {
                    if !self.input.is_empty() && !self.input.ends_with('\n') {
                        self.input.push('\n');
                    }
                    self.input.push_str(&snippet);
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 4. Static Code Security Scan (code-security / better-harness)
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Code security scan")
                            .strong()
                            .size(13.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Run scan").clicked() {
                            let root = self.cfg.workspace_root.clone();
                            let (tx, rx) = tokio::sync::mpsc::channel(2);
                            self.workspace_rx = Some(rx);
                            self.rt.spawn(async move {
                                let findings = tokio::task::spawn_blocking(move || {
                                    knowledge::scan_workspace_security(&root).unwrap_or_default()
                                })
                                .await
                                .unwrap_or_default();
                                let _ = tx.send(WorkspaceUiEvent::SecurityScanned(findings)).await;
                            });
                        }
                    });
                });
                if let Some(findings) = &self.security_findings {
                    ui.add_space(4.0);
                    if findings.is_empty() {
                        ui.label(
                            egui::RichText::new("No hardcoded secrets or unsafe blocks detected.")
                                .size(11.5)
                                .color(theme::SUCCESS),
                        );
                    } else {
                        for f in findings.iter().take(40) {
                            ui.label(
                                egui::RichText::new(format!(
                                    "⚠ {}:{} — {}",
                                    f.file, f.line, f.rule
                                ))
                                .monospace()
                                .size(11.0)
                                .color(theme::DANGER),
                            );
                        }
                    }
                }
            });
    }

    fn files_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("Workspace directory")
                .size(11.0)
                .color(theme::TEXT_MUTED),
        );
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.edit_root)
                    .hint_text("/path/to/workspace")
                    .desired_width((ui.available_width() - 126.0).max(80.0)),
            );
            if ui.button("Load").clicked() {
                let p = PathBuf::from(self.edit_root.trim());
                self.set_workspace_root(p);
            }
            if ui.button("Browse…").clicked() {
                self.browse_linux_path(true);
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.file_filter)
                    .hint_text("Filter files…")
                    .desired_width((ui.available_width() - 74.0).max(100.0)),
            );
            if ui.button("Refresh").clicked() {
                self.refresh_workspace_files();
            }
        });
        ui.add_space(6.0);

        let filter = self.file_filter.trim().to_lowercase();
        let mut to_open: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("files-list")
            .max_height(240.0)
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                for path in &self.workspace_files {
                    if !filter.is_empty() && !path.to_lowercase().contains(&filter) {
                        continue;
                    }
                    let selected = self.selected_file.as_deref() == Some(path.as_str());
                    if ui.selectable_label(selected, path.as_str()).clicked() {
                        to_open = Some(path.clone());
                    }
                }
            });
        if let Some(p) = to_open {
            self.preview_workspace_file(p);
        }

        if let Some(sel) = self.selected_file.clone() {
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(sel.as_str())
                        .strong()
                        .size(12.0)
                        .color(theme::ACCENT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("+ Attach @file").clicked() {
                        if !self.input.is_empty() && !self.input.ends_with(' ') {
                            self.input.push(' ');
                        }
                        self.input.push('@');
                        self.input.push_str(&sel);
                    }
                });
            });
            egui::ScrollArea::both()
                .id_salt("file-preview")
                .auto_shrink([false; 2])
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(self.selected_file_content.as_str())
                                .monospace()
                                .size(12.0),
                        )
                        .selectable(true),
                    );
                });
        }
    }

    fn git_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                self.refresh_git_review();
            }
            if let Some(Ok(r)) = &self.git_review {
                theme::badge_frame(theme::BG_ELEVATED, theme::BORDER_SUBTLE).show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("branch: {}", r.branch))
                            .size(11.5)
                            .color(theme::ACCENT),
                    );
                });
            }
        });
        ui.add_space(6.0);

        match &self.git_review {
            None => {
                ui.label(
                    egui::RichText::new("Loading git status…")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            }
            Some(Err(e)) => {
                ui.label(
                    egui::RichText::new(format!("Git unavailable: {e}"))
                        .size(12.0)
                        .color(theme::WARNING),
                );
            }
            Some(Ok(review)) => {
                ui.label(
                    egui::RichText::new(format!("Changed files ({})", review.status_lines.len()))
                        .strong()
                        .size(12.5),
                );
                if review.status_lines.is_empty() {
                    ui.label(
                        egui::RichText::new("Working tree clean")
                            .size(12.0)
                            .color(theme::SUCCESS),
                    );
                } else {
                    theme::tool_card().show(ui, |ui| {
                        for line in &review.status_lines {
                            ui.label(egui::RichText::new(line.as_str()).monospace().size(11.5));
                        }
                    });
                }

                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("Local commit (never pushes)")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.commit_msg)
                        .hint_text("feat: describe your change")
                        .desired_width(f32::INFINITY),
                );
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Commit locally").color(egui::Color32::WHITE),
                        )
                        .fill(theme::ACCENT),
                    )
                    .clicked()
                {
                    let root = self.cfg.workspace_root.clone();
                    let msg = self.commit_msg.clone();
                    self.commit_msg.clear();
                    let (tx, rx) = tokio::sync::mpsc::channel(2);
                    self.workspace_rx = Some(rx);
                    self.rt.spawn(async move {
                        let out = tokio::task::spawn_blocking(move || {
                            workspace::git_commit_all(&root, &msg)
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                        let status = match out {
                            Ok(s) => format!(
                                "✅ Committed locally: {}",
                                s.lines().next().unwrap_or("ok")
                            ),
                            Err(e) => format!("✖ Commit failed: {e}"),
                        };
                        let _ = tx.send(WorkspaceUiEvent::ActionResult(status)).await;
                    });
                }

                ui.add_space(6.0);
                ui.separator();
                ui.label(
                    egui::RichText::new("App snapshots (local checkpoints)")
                        .strong()
                        .size(12.5)
                        .color(theme::ACCENT),
                );
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.snapshot_label)
                            .hint_text("checkpoint label")
                            .desired_width((ui.available_width() - 150.0).max(90.0)),
                    );
                    if ui.button("Save").clicked() {
                        let root = self.cfg.workspace_root.clone();
                        let label = self.snapshot_label.clone();
                        self.snapshot_label.clear();
                        let (tx, rx) = tokio::sync::mpsc::channel(2);
                        self.workspace_rx = Some(rx);
                        self.rt.spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                workspace::create_snapshot(&root, &label)
                            })
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()));
                            let msg = match res {
                                Ok(s) => format!("✅ Snapshot saved: {}", s.trim()),
                                Err(e) => format!("✖ Snapshot failed: {e}"),
                            };
                            let _ = tx.send(WorkspaceUiEvent::ActionResult(msg)).await;
                        });
                    }
                    if ui.button("Restore").clicked() {
                        let root = self.cfg.workspace_root.clone();
                        let (tx, rx) = tokio::sync::mpsc::channel(2);
                        self.workspace_rx = Some(rx);
                        self.rt.spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                workspace::restore_latest_snapshot(&root)
                            })
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()));
                            let msg = match res {
                                Ok(_) => "✅ Restored latest snapshot".into(),
                                Err(e) => format!("✖ Restore failed: {e}"),
                            };
                            let _ = tx.send(WorkspaceUiEvent::ActionResult(msg)).await;
                        });
                    }
                });
                if !self.git_snapshots.is_empty() {
                    for s in self.git_snapshots.iter().take(5) {
                        ui.label(
                            egui::RichText::new(s.as_str())
                                .monospace()
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                        );
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.label(egui::RichText::new("Diff").strong().size(12.5));
                egui::ScrollArea::both()
                    .id_salt("git-diff")
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        let diff = if review.diff_text.is_empty() {
                            "(no unstaged diff)"
                        } else {
                            review.diff_text.as_str()
                        };
                        ui.add(
                            egui::Label::new(egui::RichText::new(diff).monospace().size(11.5))
                                .selectable(true),
                        );
                    });
            }
        }
    }

    fn monitor_tab(&mut self, ui: &mut egui::Ui) {
        let est_tokens = approximate_tokens(&self.transcript);
        let budget = self.cfg.max_context_tokens;

        theme::tool_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new("Active session")
                    .strong()
                    .size(13.0)
                    .color(theme::ACCENT),
            );
            ui.label(format!("Mode: {}", self.active_mode.label()));
            ui.label(format!(
                "Agent state: {}",
                if self.busy { "running" } else { "idle" }
            ));
            ui.label(format!("Turns in memory: {}", self.transcript.len()));
            ui.label(format!("Estimated context: ~{est_tokens} tokens"));
            if budget > 0 {
                let frac = (est_tokens as f32 / budget as f32).clamp(0.0, 1.0);
                ui.add(
                    egui::ProgressBar::new(frac)
                        .fill(if frac > 0.85 {
                            theme::WARNING
                        } else {
                            theme::ACCENT
                        })
                        .text(format!("{est_tokens} / {budget} tokens")),
                );
            }
        });

        ui.add_space(8.0);
        theme::tool_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new("Runtime services")
                    .strong()
                    .size(13.0)
                    .color(theme::ACCENT),
            );
            ui.label(format!("Backend: {}", self.provider.name()));
            ui.label(format!("Model: {}", self.cfg.model));
            ui.label(format!(
                "GGUF child: {}",
                if self.gguf_running {
                    "running"
                } else {
                    "stopped"
                }
            ));
            ui.label(format!(
                "LAN server: {}",
                if self.cfg.server_enabled {
                    &self.cfg.server_bind
                } else {
                    "disabled"
                }
            ));
            ui.label(format!(
                "HF download: {}",
                if self.hf_downloading {
                    "in progress"
                } else {
                    "idle"
                }
            ));
        });

        ui.add_space(8.0);
        let snap = self.harness.snapshot();
        let desc = self.backend_seam.descriptor();
        theme::tool_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new("Harness kernel (v1.0)")
                    .strong()
                    .size(13.0)
                    .color(theme::ACCENT),
            );
            ui.label(format!("Backend seam: {} ({})", desc.kind, desc.endpoint));
            ui.label(format!("Active fibers: {}", snap.active_fibers.join(", ")));
            ui.label(format!(
                "Tool catalog ({}): {}",
                snap.registered_tools.len(),
                snap.registered_tools.join(", ")
            ));
            ui.label(format!("Execution env: {}", self.cfg.execution_env.label()));
            if !snap.recent_events.is_empty() {
                ui.label(
                    egui::RichText::new(format!(
                        "Recent events: {}",
                        snap.recent_events.join(" → ")
                    ))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );
            }
            if self.run_counter > 1
                && ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new("Branch session from previous turn").small(),
                    )
                    .clicked()
            {
                let target_run = self.run_counter.saturating_sub(1);
                let entry = self
                    .task_store
                    .create_task(format!("Branch @ run {target_run}"), self.active_mode);
                let dst = self.task_store.history_path_for(&self.data_dir, &entry.id);
                if history::branch_history_until(&self.history_path, &dst, target_run).is_ok() {
                    let _ = self.task_store.save(&self.tasks_path);
                    self.switch_task(&entry.id);
                    self.harness.emit(
                        "session.branched",
                        serde_json::json!({"up_to_run_id": target_run}),
                    );
                }
            }
        });
    }

    fn settings_drawer(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;

                // Section 1: Model & Backend
                ui.label(
                    egui::RichText::new("Model & backend")
                        .strong()
                        .size(13.5)
                        .color(theme::ACCENT),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.backend_kind, BackendKind::Ollama, "Ollama");
                    ui.selectable_value(
                        &mut self.backend_kind,
                        BackendKind::OpenAiCompat,
                        "OpenAI-compat",
                    );
                    ui.selectable_value(&mut self.backend_kind, BackendKind::Gguf, "GGUF local");
                });

                match self.backend_kind {
                    BackendKind::Ollama => {
                        ui.label(
                            egui::RichText::new("Base URL")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_base_url)
                                .desired_width(f32::INFINITY),
                        );
                    }
                    BackendKind::OpenAiCompat => {
                        ui.label(
                            egui::RichText::new("Base URL")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_base_url)
                                .desired_width(f32::INFINITY),
                        );
                        ui.label(
                            egui::RichText::new("API key (optional)")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_api_key)
                                .password(true)
                                .desired_width(f32::INFINITY),
                        );
                    }
                    BackendKind::Gguf => {
                        ui.label(
                            egui::RichText::new("GGUF file path")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.edit_gguf_model_path)
                                    .desired_width((ui.available_width() - 78.0).max(100.0)),
                            );
                            if ui.button("Browse…").clicked() {
                                self.browse_linux_path(false);
                            }
                        });
                        ui.label(
                            egui::RichText::new("Server binary (blank = auto-detect)")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_gguf_binary)
                                .hint_text("lu-llama-server / llama-server")
                                .desired_width(f32::INFINITY),
                        );
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("Port")
                                    .size(12.0)
                                    .color(theme::TEXT_MUTED),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut self.edit_gguf_port)
                                    .desired_width(80.0),
                            );
                        });
                        ui.label(
                            egui::RichText::new("Extra CLI args")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.edit_gguf_extra_args)
                                .hint_text("-c 4096 -ngl 35")
                                .desired_width(f32::INFINITY),
                        );
                    }
                }

                ui.label(
                    egui::RichText::new("Model")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                if !self.available_models.is_empty() {
                    let selected = if self.edit_model.is_empty() {
                        "Select model…"
                    } else {
                        self.edit_model.as_str()
                    };
                    egui::ComboBox::from_id_salt("model-picker")
                        .width(ui.available_width() - 4.0)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for m in &self.available_models {
                                ui.selectable_value(&mut self.edit_model, m.clone(), m);
                            }
                        });
                }
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.edit_model)
                            .desired_width((ui.available_width() - 74.0).max(100.0)),
                    );
                    if ui
                        .add_enabled(!self.models_loading, egui::Button::new("Refresh"))
                        .clicked()
                    {
                        self.refresh_models();
                    }
                });

                ui.add_space(6.0);
                ui.separator();

                // Section 2: Workspace & Safety
                ui.label(
                    egui::RichText::new("Workspace & safety")
                        .strong()
                        .size(13.5)
                        .color(theme::ACCENT),
                );
                ui.label(
                    egui::RichText::new("Workspace root")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.edit_root).desired_width(f32::INFINITY),
                );
                ui.checkbox(
                    &mut self.cfg.block_destructive,
                    "Block destructive shell commands",
                );
                ui.label(
                    egui::RichText::new("Command allow-list (comma-separated)")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.edit_allowlist)
                        .hint_text("e.g. cargo, git, ls (blank = any)")
                        .desired_width(f32::INFINITY),
                );
                ui.label(
                    egui::RichText::new("Context token budget (0 = unlimited)")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.edit_max_context_tokens)
                        .desired_width(120.0),
                );

                ui.add_space(6.0);
                ui.separator();

                // Section 2.5: Linux Execution Environment & Tool Policy (v0.8)
                ui.label(
                    egui::RichText::new("Execution sandbox & tool policy (Linux)")
                        .strong()
                        .size(13.5)
                        .color(theme::ACCENT),
                );
                ui.horizontal_wrapped(|ui| {
                    for env in [
                        ExecutionEnv::Host,
                        ExecutionEnv::Bubblewrap,
                        ExecutionEnv::Docker,
                    ] {
                        let installed = self.available_envs.contains(&env);
                        let label = if installed {
                            env.label().to_string()
                        } else {
                            format!("{} (not found)", env.label())
                        };
                        ui.selectable_value(&mut self.cfg.execution_env, env, label);
                    }
                });
                if self.cfg.execution_env == ExecutionEnv::Docker {
                    ui.label(
                        egui::RichText::new("Docker image")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cfg.docker_image)
                            .desired_width(f32::INFINITY),
                    );
                }
                let mut allow_write = self.cfg.tool_policy.write_file == ToolDecision::Allow;
                if ui.checkbox(&mut allow_write, "Allow write_file").changed() {
                    self.cfg.tool_policy.write_file = if allow_write {
                        ToolDecision::Allow
                    } else {
                        ToolDecision::Deny
                    };
                }
                let mut allow_edit = self.cfg.tool_policy.edit_file == ToolDecision::Allow;
                if ui.checkbox(&mut allow_edit, "Allow edit_file").changed() {
                    self.cfg.tool_policy.edit_file = if allow_edit {
                        ToolDecision::Allow
                    } else {
                        ToolDecision::Deny
                    };
                }
                let mut allow_exec = self.cfg.tool_policy.execute == ToolDecision::Allow;
                if ui.checkbox(&mut allow_exec, "Allow execute").changed() {
                    self.cfg.tool_policy.execute = if allow_exec {
                        ToolDecision::Allow
                    } else {
                        ToolDecision::Deny
                    };
                }
                ui.checkbox(
                    &mut self.cfg.tool_policy.deny_network_commands,
                    "Block network commands (curl/wget/ssh/nc)",
                );

                ui.add_space(6.0);
                ui.separator();

                // Section 3: LAN Server
                ui.label(
                    egui::RichText::new("LAN server mode")
                        .strong()
                        .size(13.5)
                        .color(theme::ACCENT),
                );
                ui.checkbox(&mut self.cfg.server_enabled, "Share model on LAN");
                if self.cfg.server_enabled {
                    ui.label(
                        egui::RichText::new("Bind address")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cfg.server_bind)
                            .desired_width(f32::INFINITY),
                    );
                    ui.label(
                        egui::RichText::new("Server API key")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.edit_server_api_key)
                            .password(true)
                            .desired_width(f32::INFINITY),
                    );
                    ui.label(
                        egui::RichText::new("Server changes take effect on next launch.")
                            .size(11.5)
                            .color(theme::TEXT_MUTED),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Save & apply")
                                    .strong()
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(theme::ACCENT),
                        )
                        .clicked()
                    {
                        self.apply_settings();
                    }
                    if self.gguf_running && ui.button("Stop GGUF").clicked() {
                        self.stop_gguf_async();
                    }
                });

                ui.add_space(8.0);
                ui.separator();

                // Section 4: HuggingFace Model Download (GGUF & Safetensors)
                ui.label(
                    egui::RichText::new("Download from HuggingFace (GGUF / Safetensors)")
                        .strong()
                        .size(13.5)
                        .color(theme::ACCENT),
                );
                ui.label(
                    egui::RichText::new("Repo ID")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.hf_repo)
                        .hint_text("Qwen/...-GGUF or google/gemma-4-26B-A4B-it")
                        .desired_width(f32::INFINITY),
                );
                ui.label(
                    egui::RichText::new("Filename (optional for Safetensors repos)")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.hf_file)
                        .hint_text(
                            "model.gguf or model.safetensors (blank = full Safetensors repo)",
                        )
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.hf_downloading, egui::Button::new("Download file"))
                        .clicked()
                    {
                        self.start_hf_download();
                    }
                    if ui
                        .add_enabled(
                            !self.hf_downloading,
                            egui::Button::new("Download Safetensors repo"),
                        )
                        .clicked()
                    {
                        self.start_hf_safetensors_download();
                    }
                });
                ui.label(
                    egui::RichText::new(format!(
                        "Cache: {} (uses HF_TOKEN if set)",
                        self.hf_cache_dir.display()
                    ))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );
            });
    }

    fn chat_view(&mut self, ui: &mut egui::Ui) {
        let mut quick_prompt: Option<&str> = None;
        let has_conversation = self
            .chat
            .iter()
            .any(|l| matches!(l, ChatLine::User(_) | ChatLine::Assistant(_)));

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let avail = ui.available_width();
                let col_width = avail.min(780.0);
                let side_pad = ((avail - col_width) * 0.5).max(8.0);

                ui.horizontal(|ui| {
                    ui.add_space(side_pad);
                    ui.vertical(|ui| {
                        ui.set_width(col_width);
                        ui.add_space(12.0);

                        if !has_conversation {
                            theme::assistant_card().show(ui, |ui| {
                                ui.set_width(col_width - 30.0);
                                ui.label(
                                    egui::RichText::new("Ready to work in your workspace")
                                        .strong()
                                        .size(17.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Workspace: {}   ·   Model: {}",
                                        self.cfg.workspace_root.display(),
                                        self.cfg.model
                                    ))
                                    .size(12.5)
                                    .color(theme::TEXT_MUTED),
                                );
                                ui.add_space(10.0);
                                ui.horizontal_wrapped(|ui| {
                                    for suggestion in [
                                        "Inspect project structure",
                                        "Run cargo test",
                                        "Summarize recent changes",
                                    ] {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new(suggestion)
                                                        .size(12.5)
                                                        .color(theme::TEXT_PRIMARY),
                                                )
                                                .fill(theme::BG_ELEVATED),
                                            )
                                            .clicked()
                                        {
                                            quick_prompt = Some(suggestion);
                                        }
                                    }
                                });
                            });
                            ui.add_space(10.0);
                        }

                        for line in &self.chat {
                            match line {
                                ChatLine::User(text) => {
                                    theme::user_card().show(ui, |ui| {
                                        ui.set_width(col_width - 30.0);
                                        ui.label(
                                            egui::RichText::new("You")
                                                .strong()
                                                .size(12.0)
                                                .color(theme::ACCENT_HOVER),
                                        );
                                        ui.add_space(2.0);
                                        ui.add(
                                            egui::Label::new(text.as_str()).wrap().selectable(true),
                                        );
                                    });
                                    ui.add_space(8.0);
                                }
                                ChatLine::Assistant(text) => {
                                    theme::assistant_card().show(ui, |ui| {
                                        ui.set_width(col_width - 30.0);
                                        ui.label(
                                            egui::RichText::new("Agent")
                                                .strong()
                                                .size(12.0)
                                                .color(theme::SUCCESS),
                                        );
                                        ui.add_space(2.0);
                                        render_assistant_markdown(ui, text.as_str());
                                    });
                                    ui.add_space(8.0);
                                }
                                ChatLine::Tool {
                                    header,
                                    arguments,
                                    result,
                                } => {
                                    theme::tool_card().show(ui, |ui| {
                                        ui.set_width(col_width - 26.0);
                                        egui::CollapsingHeader::new(
                                            egui::RichText::new(header.as_str())
                                                .size(12.5)
                                                .color(theme::TEXT_MUTED),
                                        )
                                        .default_open(result.len() < 400)
                                        .show(ui, |ui| {
                                            if let Some(args) = arguments {
                                                ui.label(
                                                    egui::RichText::new("Arguments")
                                                        .size(11.5)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(args.as_str())
                                                            .monospace()
                                                            .color(theme::TEXT_PRIMARY),
                                                    )
                                                    .wrap()
                                                    .selectable(true),
                                                );
                                                ui.separator();
                                            }
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(result.as_str())
                                                        .monospace()
                                                        .color(theme::TEXT_PRIMARY),
                                                )
                                                .wrap()
                                                .selectable(true),
                                            );
                                        });
                                    });
                                    ui.add_space(6.0);
                                }
                                ChatLine::Status(text) => {
                                    let color = if text.starts_with('✖') || text.starts_with('⚠')
                                    {
                                        theme::DANGER
                                    } else if text.starts_with('✅') || text.starts_with('🟢') {
                                        theme::SUCCESS
                                    } else {
                                        theme::TEXT_MUTED
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(text.as_str())
                                                .size(12.0)
                                                .color(color),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(4.0);
                                }
                            }
                        }

                        if self.busy && self.streaming_idx.is_none() {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    egui::RichText::new("Thinking…")
                                        .size(13.0)
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                        }
                        ui.add_space(16.0);
                    });
                });
            });

        if let Some(prompt) = quick_prompt {
            if !self.busy {
                self.input = prompt.to_string();
                self.send();
            }
        }
    }

    fn input_bar(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_width();
        let col_width = avail.min(780.0);
        let side_pad = ((avail - col_width) * 0.5).max(8.0);

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(side_pad);
            ui.vertical(|ui| {
                ui.set_width(col_width);
                theme::composer_card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let hint = if self.busy {
                            "Agent is working…"
                        } else {
                            "Ask ai-studio-agent to read, edit, or run commands…"
                        };
                        let plain_enter =
                            ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                        let output = egui::TextEdit::multiline(&mut self.input)
                            .frame(egui::Frame::NONE)
                            .hint_text(hint)
                            .desired_rows(2)
                            .desired_width((col_width - 110.0).max(120.0))
                            .show(ui);
                        let mut submit = false;
                        if self.busy {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Stop")
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(theme::DANGER),
                                )
                                .clicked()
                            {
                                self.cancel_run();
                            }
                        } else {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Send")
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(theme::ACCENT),
                                )
                                .clicked()
                            {
                                submit = true;
                            }
                            if output.response.has_focus() && plain_enter {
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
                });
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (mode, tip) in [
                        (AgentMode::Ask, "Read-only Q&A (read_file, list_dir)"),
                        (AgentMode::Plan, "Read-only planning before editing"),
                        (AgentMode::Agent, "Autonomous coding with workspace tools"),
                        (
                            AgentMode::Goal,
                            "Goal-driven: implement and verify with tests",
                        ),
                    ] {
                        let active = self.active_mode == mode;
                        let btn = if active {
                            egui::Button::new(
                                egui::RichText::new(mode.label())
                                    .size(11.5)
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(theme::ACCENT)
                        } else {
                            egui::Button::new(
                                egui::RichText::new(mode.label())
                                    .size(11.5)
                                    .color(theme::TEXT_MUTED),
                            )
                            .fill(theme::BG_ELEVATED)
                        };
                        if ui.add_enabled(!self.busy, btn).on_hover_text(tip).clicked() {
                            self.active_mode = mode;
                        }
                    }
                    ui.separator();
                    let approval_label = format!("🛡 {}", self.cfg.approval_mode.label());
                    if ui
                        .add_enabled(
                            !self.busy,
                            egui::Button::new(
                                egui::RichText::new(approval_label)
                                    .size(11.0)
                                    .color(theme::TEXT_PRIMARY),
                            )
                            .fill(theme::BG_ELEVATED),
                        )
                        .on_hover_text(
                            "Click to cycle tool approval posture (Plan / Ask / Auto-Edit / YOLO)",
                        )
                        .clicked()
                    {
                        use crate::agent::sandbox::ApprovalMode;
                        self.cfg.approval_mode = match self.cfg.approval_mode {
                            ApprovalMode::Plan => ApprovalMode::AskPerTool,
                            ApprovalMode::AskPerTool => ApprovalMode::AutoEdit,
                            ApprovalMode::AutoEdit => ApprovalMode::Yolo,
                            ApprovalMode::Yolo => ApprovalMode::Plan,
                        };
                        let _ = self.cfg.save(&self.cfg_path);
                    }
                    ui.separator();
                    for skill_cmd in ["/review", "/bugfix", "/test", "/plan"] {
                        if ui
                            .add_enabled(
                                !self.busy,
                                egui::Button::new(
                                    egui::RichText::new(skill_cmd)
                                        .size(11.0)
                                        .color(theme::ACCENT_HOVER),
                                )
                                .fill(theme::BG_SURFACE),
                            )
                            .on_hover_text(format!("Insert built-in {skill_cmd} skill"))
                            .clicked()
                        {
                            self.input = format!("{skill_cmd} ");
                        }
                    }
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "Enter send · Shift+Enter newline · @path attach · /skill",
                        )
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                    );
                });
            });
        });
        ui.add_space(6.0);
    }
}

impl Drop for AgentApp {
    fn drop(&mut self) {
        self.stop_gguf_sync();
    }
}

impl eframe::App for AgentApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            theme::apply(ui.ctx());
            ui.ctx().set_zoom_factor(self.cfg.ui_zoom.clamp(0.75, 1.75));
            self.theme_applied = true;
        }
        // Qwen-style keyboard window zoom: Ctrl+= / Ctrl+- / Ctrl+0 (persisted).
        let zoom_delta = ui.input(|i| {
            if !i.modifiers.command {
                return None;
            }
            if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
                Some(0.1_f32)
            } else if i.key_pressed(egui::Key::Minus) {
                Some(-0.1_f32)
            } else if i.key_pressed(egui::Key::Num0) {
                Some(0.0_f32)
            } else {
                None
            }
        });
        if let Some(delta) = zoom_delta {
            self.cfg.ui_zoom = if delta == 0.0 {
                1.0
            } else {
                (self.cfg.ui_zoom + delta).clamp(0.75, 1.75)
            };
            ui.ctx().set_zoom_factor(self.cfg.ui_zoom);
            let _ = self.cfg.save(&self.cfg_path);
        }
        self.drain_events();
        if self.streaming_idx.is_some() {
            // 60 FPS only while live tokens are actively streaming for silky smoothness.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
        } else if self.busy
            || self.hf_downloading
            || self.gguf_rx.is_some()
            || self.models_rx.is_some()
            || self.workspace_rx.is_some()
        {
            // 20 FPS while waiting on tools/downloads so local inference keeps CPU/GPU.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }

        let bar_frame = egui::Frame::new()
            .fill(theme::BG_SURFACE)
            .inner_margin(egui::Margin::symmetric(14, 8))
            .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE));

        egui::Panel::top("top")
            .frame(bar_frame)
            .show(ui, |ui| self.top_bar(ui));

        if self.show_tasks {
            let left_frame = egui::Frame::new()
                .fill(theme::BG_SURFACE)
                .inner_margin(egui::Margin::same(12))
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE));
            egui::Panel::left("tasks")
                .resizable(true)
                .default_size(220.0)
                .size_range(180.0..=320.0)
                .frame(left_frame)
                .show(ui, |ui| self.task_sidebar(ui));
        }

        if let Some(tab) = self.right_drawer {
            let drawer_frame = egui::Frame::new()
                .fill(theme::BG_SURFACE)
                .inner_margin(egui::Margin::same(14))
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE));
            egui::Panel::right("workbench-right")
                .resizable(true)
                .default_size(360.0)
                .size_range(280.0..=560.0)
                .frame(drawer_frame)
                .show(ui, |ui| self.right_workbench_drawer(ui, tab));
        }

        let bottom_frame = egui::Frame::new()
            .fill(theme::BG_CANVAS)
            .inner_margin(egui::Margin::symmetric(8, 4));
        egui::Panel::bottom("input")
            .frame(bottom_frame)
            .show(ui, |ui| self.input_bar(ui));

        let canvas_frame = egui::Frame::new().fill(theme::BG_CANVAS);
        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ui, |ui| self.chat_view(ui));

        if self.show_help {
            let mut open = self.show_help;
            egui::Window::new("Help & shortcuts")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(420.0)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        egui::RichText::new("Modes")
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.label("• Ask: read-only Q&A (read_file, list_dir)");
                    ui.label("• Plan: read-only step-by-step planning before coding");
                    ui.label("• Agent: autonomous editing & commands in workspace");
                    ui.label("• Goal: goal-driven implementation + test verification");
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Composer & Context")
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.label("• Enter: send message  |  Shift+Enter: new line");
                    ui.label("• @relative/path: attach workspace file inline");
                    ui.label("• Compact: trim live context to save tokens (history untouched)");
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Workbench Drawer")
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.label("• Files: browse, preview & attach @file");
                    ui.label("• Git: review diff, local commit (never auto-pushes), snapshots");
                    ui.label("• Wiki: project memory, Repo Wiki, knowledge cards & security scan");
                    ui.label("• Monitor: live context token budget & task stats");
                });
            self.show_help = open;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop_gguf_sync();
    }
}

/// Open a native Linux directory or `.gguf` file chooser via `zenity` or `kdialog`.
fn pick_linux_path_blocking(directory: bool) -> Option<PathBuf> {
    let candidates: &[(&str, &[&str])] = if directory {
        &[
            (
                "zenity",
                &[
                    "--file-selection",
                    "--directory",
                    "--title=Select Workspace Directory",
                ],
            ),
            ("kdialog", &["--getexistingdirectory", "."]),
        ]
    } else {
        &[
            (
                "zenity",
                &[
                    "--file-selection",
                    "--title=Select GGUF Model File",
                    "--file-filter=GGUF models (*.gguf) | *.gguf",
                    "--file-filter=All files | *",
                ],
            ),
            ("kdialog", &["--getopenfilename", ".", "*.gguf"]),
        ]
    };

    for (prog, args) in candidates {
        if let Ok(out) = std::process::Command::new(prog).args(*args).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some(PathBuf::from(s));
                }
            }
            // User cancelled the dialog (exit code 1) — don't pop up a second dialog.
            return None;
        }
    }
    None
}

/// Render assistant Markdown with boxed fenced code blocks, one-click Copy button,
/// and colorized `+`/`-` diff lines when the fence language is `diff`.
fn render_assistant_markdown(ui: &mut egui::Ui, text: &str) {
    let mut prose = String::new();
    let mut code = String::new();
    let mut code_lang = String::new();
    let mut in_code = false;

    let flush_prose = |ui: &mut egui::Ui, buf: &mut String| {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            ui.add(egui::Label::new(trimmed).wrap().selectable(true));
            ui.add_space(4.0);
        }
        buf.clear();
    };

    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if in_code {
                let code_text = code.trim_end().to_string();
                let lang_label = if code_lang.is_empty() {
                    "code".to_string()
                } else {
                    code_lang.clone()
                };
                let is_diff = lang_label.eq_ignore_ascii_case("diff");
                theme::tool_card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(lang_label.as_str())
                                .size(11.0)
                                .color(theme::ACCENT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(code_text.clone());
                            }
                        });
                    });
                    ui.separator();
                    if is_diff {
                        for dl in code_text.lines() {
                            let color = if dl.starts_with('+') && !dl.starts_with("+++") {
                                theme::SUCCESS
                            } else if dl.starts_with('-') && !dl.starts_with("---") {
                                theme::DANGER
                            } else if dl.starts_with("@@") {
                                theme::ACCENT_HOVER
                            } else {
                                theme::TEXT_PRIMARY
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(dl).monospace().size(12.2).color(color),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        }
                    } else {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(code_text.as_str())
                                    .monospace()
                                    .size(12.2)
                                    .color(theme::TEXT_PRIMARY),
                            )
                            .wrap()
                            .selectable(true),
                        );
                    }
                });
                ui.add_space(4.0);
                code.clear();
                code_lang.clear();
                in_code = false;
            } else {
                flush_prose(ui, &mut prose);
                code_lang = rest.trim().to_string();
                in_code = true;
            }
            continue;
        }
        if in_code {
            code.push_str(line);
            code.push('\n');
        } else {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    if in_code && !code.trim().is_empty() {
        theme::tool_card().show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(code.trim_end())
                        .monospace()
                        .size(12.2)
                        .color(theme::TEXT_PRIMARY),
                )
                .wrap()
                .selectable(true),
            );
        });
    } else {
        flush_prose(ui, &mut prose);
    }
}
