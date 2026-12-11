//! Interactive terminal REPL (qwen-code style).
//!
//! The model runs on an abortable tokio task; this thread renders streaming
//! Markdown, tool cards, and the spinner, answers permission requests with an
//! arrow-key menu, and owns the line editor in raw mode.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::agent::knowledge;
use crate::agent::runner::{
    approximate_tokens, expand_file_mentions_detailed, Agent, AgentEvent, AgentMode,
    ApprovalOutcome,
};
use crate::agent::sandbox::{ApprovalMode, ToolDecision};
use crate::agent::skills::SkillRegistry;
use crate::agent::tools::ToolExecutor;
use crate::agent::workspace;
use crate::app::build_provider;
use crate::config::{AppConfig, Backend};
use crate::provider::hf::{DownloadProgress, HfDownloader};
use crate::provider::{LlmProvider, Message};

use super::approval::{
    get_mode, pending_confirmation, set_mode, shared_mode, CliEvent, InteractiveApproval,
    PolicyApproval, SharedApprovalMode,
};
use super::args::CliArgs;
use super::backend::{self, GgufRuntime};
use super::commands::{self, InputLine, SlashCommand};
use super::editor::{self, HistoryFile, InputView, ReadOutcome};
use super::menu::{self, ApprovalAction};
use super::render::{self, Banner, Markdown, Spinner};
use super::session::{self, Session, SessionStore};
use super::term;
use super::ui::{self, Style};

const INIT_PROMPT: &str = "Prepare this repository for agent-assisted development. \
Read AGENTS.md first if it exists, then README.md, Cargo.toml, and the src/ tree. \
If AGENTS.md is missing, create it with concise build/test/lint commands, a short architecture map, and the repository's safety rules. \
If AGENTS.md already exists, do NOT delete or rewrite existing guidance — only append clearly missing sections. \
Finish with a short summary of what you changed.";

struct State {
    cfg: AppConfig,
    cfg_path: PathBuf,
    provider: Arc<dyn LlmProvider>,
    mode: AgentMode,
    approval_mode: SharedApprovalMode,
    history: Vec<Message>,
    session: Session,
    sessions: SessionStore,
    run_counter: u64,
    skills: SkillRegistry,
    pending_attachments: Vec<(String, String)>,
    no_stream: bool,
    gguf: GgufRuntime,
    data_dir: PathBuf,
    style: Style,
    interactive: bool,
}

impl State {
    fn executor(&self) -> ToolExecutor {
        ToolExecutor::from_config(&self.cfg)
    }

    fn system_prompt(&self) -> String {
        super::system_prompt(&self.cfg_path, &self.cfg, self.mode)
    }

    fn prompt_prefix(&self) -> String {
        let mode = if self.mode == AgentMode::Agent {
            String::new()
        } else {
            self.mode.label().to_lowercase()
        };
        editor::prompt_label(
            self.style,
            &mode,
            get_mode(&self.approval_mode) == ApprovalMode::Yolo,
        )
    }

    fn hint_left(&self) -> &'static str {
        "? for shortcuts · Tab complete · / commands · @ files · ! shell"
    }

    fn status_text(&self) -> String {
        let tokens = approximate_tokens(&self.history);
        let ctx = match render::context_percent(tokens, self.cfg.max_context_tokens) {
            Some(pct) => format!("ctx {pct}%"),
            None => format!("~{} tok", render::human_tokens(tokens)),
        };
        format!(
            "{} · {} · {}",
            self.cfg.model,
            get_mode(&self.approval_mode).label(),
            ctx
        )
    }

    fn print_banner(&self) {
        let approval = get_mode(&self.approval_mode);
        let workspace = self.cfg.workspace_root.display().to_string();
        let label = backend::provider_label(&self.cfg);
        let info = Banner {
            version: env!("CARGO_PKG_VERSION"),
            model: &self.cfg.model,
            backend: &label,
            workspace: &workspace,
            mode: self.mode.label(),
            approval: approval.label(),
            session: &self.session.id,
            skill_count: self.skills.list().len(),
        };
        render::print_banner(self.style, &info);
    }

    fn run_prompt(&mut self, rt: &Handle, input: &mut InputView, prompt: String) {
        let mut text = prompt;
        if !self.pending_attachments.is_empty() {
            for (path, content) in std::mem::take(&mut self.pending_attachments) {
                text.push_str(&format!("\n\n--- {path} ---\n{content}"));
            }
        }
        let executor = self.executor();
        let (expanded, attached, missing) =
            rt.block_on(expand_file_mentions_detailed(&text, &executor));
        for path in &attached {
            render::info(self.style, &format!("attached {path}"));
        }
        for path in &missing {
            render::notice(
                self.style,
                &format!("could not attach @{path} (outside workspace?)"),
            );
        }

        let mut messages = vec![Message::system(self.system_prompt())];
        messages.extend(self.history.iter().cloned());
        let input_len = messages.len();
        messages.push(Message::user(expanded));

        let run_id = self.run_counter + 1;
        let started = Instant::now();
        let (tx, mut rx) = mpsc::channel::<CliEvent>(64);
        let (agent_tx, mut agent_rx) = mpsc::channel::<AgentEvent>(256);

        let hook: Arc<dyn crate::agent::runner::ToolApprovalHook> = if self.interactive {
            Arc::new(InteractiveApproval::new(
                self.approval_mode.clone(),
                tx.clone(),
            ))
        } else {
            Arc::new(PolicyApproval::new(get_mode(&self.approval_mode)))
        };
        let provider = self.provider.clone();
        let model = self.cfg.model.clone();
        let mode = self.mode;
        let max_steps = self.cfg.max_steps;
        let max_context_tokens = self.cfg.max_context_tokens;
        let executor = self.executor();
        let pipeline = super::build_pipeline(&self.cfg);
        let stream = !self.no_stream;

        let mut agent = Agent::new(provider, executor)
            .with_pipeline(pipeline)
            .with_approval(hook);
        agent.max_steps = max_steps;
        agent.max_context_tokens = max_context_tokens;
        agent.mode = mode;

        let task = rt.spawn(async move {
            if stream {
                agent.run_streaming(&model, &messages, &agent_tx).await
            } else {
                agent.run_with_events(&model, &messages, &agent_tx).await
            }
        });

        let mut md = Markdown::new(self.style);
        let mut spinner = Spinner::new(self.style);
        let mut any_token = false;
        let mut steps = 0usize;
        let mut token_chars = 0usize;
        let mut interrupted = false;
        let mut finished = false;

        if self.interactive {
            spinner.tick();
        }
        loop {
            let approval = rx.try_recv().ok();
            let agent_event = agent_rx.try_recv().ok();
            if approval.is_none() && agent_event.is_none() {
                // The task closes its sender when it finishes; waiting on the
                // approval channel alone would hang on a failed run.
                if agent_rx.is_closed() {
                    break;
                }
                if self.interactive {
                    if let Ok(Some(crossterm::event::Event::Key(key))) =
                        term::poll_event(Duration::from_millis(50))
                    {
                        let ctrl = key
                            .modifiers
                            .contains(crossterm::event::KeyModifiers::CONTROL);
                        let hit = matches!(key.code, crossterm::event::KeyCode::Esc)
                            || (ctrl && matches!(key.code, crossterm::event::KeyCode::Char('c')));
                        if hit {
                            interrupted = true;
                            break;
                        }
                    }
                    spinner.tick();
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
                continue;
            }
            spinner.clear();

            if let Some(CliEvent::Approval(request)) = approval {
                md.finish();
                md = Markdown::new(self.style);
                let outcome = self.ask_approval(&request.tool_name, &request.arguments, input);
                let _ = request.reply.send(outcome);
            }
            let Some(event) = agent_event else {
                continue;
            };
            match event {
                AgentEvent::Token(delta) => {
                    any_token = true;
                    let chars = delta.chars().count();
                    token_chars += chars;
                    spinner.add_tokens(chars.div_ceil(4));
                    md.push(&delta);
                }
                AgentEvent::StepStarted {
                    step,
                    tool_name,
                    arguments,
                } => {
                    md.finish();
                    md = Markdown::new(self.style);
                    steps = steps.max(step);
                    render::tool_start(self.style, step, &tool_name, &arguments);
                }
                AgentEvent::StepDone { result, .. } => {
                    render::tool_result(self.style, &result);
                }
                AgentEvent::Notice(text) => {
                    render::notice(self.style, &text);
                }
                AgentEvent::Finished { final_text, .. } => {
                    md.finish();
                    if !any_token && !final_text.trim().is_empty() {
                        let mut fallback = Markdown::new(self.style);
                        fallback.push(&final_text);
                        fallback.finish();
                    }
                    finished = true;
                    break;
                }
                AgentEvent::Failed { error } => {
                    md.finish();
                    render::error(self.style, &error);
                    break;
                }
            }
        }
        spinner.clear();
        md.finish();

        if interrupted {
            task.abort();
            let _ = rt.block_on(task);
            render::notice(
                self.style,
                "interrupted — partial output above was not saved to the session",
            );
            return;
        }

        let outcome = match rt.block_on(task) {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(e)) => {
                render::error(self.style, &e.to_string());
                return;
            }
            Err(join) => {
                if join.is_cancelled() {
                    render::notice(self.style, "run cancelled");
                } else {
                    render::error(self.style, &format!("agent task panicked: {join}"));
                }
                return;
            }
        };

        if let Err(e) =
            self.sessions
                .append_turn(&self.session, run_id, input_len, &outcome.messages)
        {
            render::notice(self.style, &format!("session not saved: {e}"));
        }
        self.history = outcome.messages.iter().skip(1).cloned().collect();
        self.run_counter = run_id;

        if finished {
            let tokens = token_chars.div_ceil(4);
            render::turn_summary(self.style, started.elapsed(), tokens, steps.max(1));
        }
        term::println("");
    }

    /// Show the qwen-style permission box and return the decision.
    fn ask_approval(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        input: &mut InputView,
    ) -> ApprovalOutcome {
        if !self.interactive {
            return ApprovalOutcome::deny(format!(
                "`{tool_name}` needs confirmation, but this session is not attached to a terminal"
            ));
        }
        term::println("");
        let action = match menu::select_approval(self.style, tool_name, arguments) {
            Ok(action) => action,
            Err(e) => {
                render::error(self.style, &format!("approval UI failed: {e}"));
                return ApprovalOutcome::deny("approval UI failed");
            }
        };
        let card = ui::tool_card_label(tool_name, arguments);
        match action {
            ApprovalAction::AllowOnce => {
                render::success(self.style, &format!("allowed {card}"));
                ApprovalOutcome::allow()
            }
            ApprovalAction::AllowAlways => {
                set_mode(&self.approval_mode, ApprovalMode::Yolo);
                self.cfg.approval_mode = ApprovalMode::Yolo;
                render::success(
                    self.style,
                    &format!("allowed {card} · approval is now YOLO for this session"),
                );
                ApprovalOutcome::allow()
            }
            ApprovalAction::Deny => {
                render::error(self.style, &format!("denied {card}"));
                ApprovalOutcome::deny("user denied the tool call")
            }
            ApprovalAction::DenyWithReason => {
                let prompt = format!("  {} ", self.style.warn("feedback"));
                let status = self.status_text();
                let reason =
                    match input.read_line(&prompt, "enter to deny without feedback", &status, true)
                    {
                        Ok(ReadOutcome::Line(text)) if !text.trim().is_empty() => {
                            text.trim().to_string()
                        }
                        _ => String::new(),
                    };
                if reason.is_empty() {
                    render::error(self.style, &format!("denied {card}"));
                    ApprovalOutcome::deny("user denied the tool call")
                } else {
                    render::error(self.style, &format!("denied {card} · feedback sent"));
                    ApprovalOutcome::deny(format!("user denied the tool call and said: {reason}"))
                }
            }
        }
    }

    fn confirm_direct(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        input: &mut InputView,
    ) -> bool {
        match pending_confirmation(get_mode(&self.approval_mode), tool_name, arguments) {
            Some(outcome) => {
                if !outcome.allowed {
                    render::error(
                        self.style,
                        &outcome.reason.unwrap_or_else(|| "denied".into()),
                    );
                }
                outcome.allowed
            }
            None => self.ask_approval(tool_name, arguments, input).allowed,
        }
    }

    fn run_shell(&mut self, rt: &Handle, command: String, input: &mut InputView) {
        if self.mode.is_read_only() {
            render::error(
                self.style,
                &format!("shell is disabled in {} mode", self.mode.label()),
            );
            return;
        }
        let args = json!({ "command": command });
        if !self.confirm_direct("execute", &args, input) {
            return;
        }
        let executor = self.executor();
        match rt.block_on(executor.execute("execute", &args)) {
            Ok(out) => render::tool_result(self.style, &out),
            Err(e) => render::error(self.style, &e.to_string()),
        }
    }

    fn handle_command(
        &mut self,
        rt: &Handle,
        command: SlashCommand,
        input: &mut InputView,
    ) -> bool {
        match command {
            SlashCommand::Help => print_help(self.style),
            SlashCommand::Quit => return false,
            SlashCommand::Clear => {
                self.history.clear();
                render::info(self.style, "context cleared (session file is unchanged)");
            }
            SlashCommand::New => {
                self.session = self.sessions.create();
                self.history.clear();
                self.run_counter = 0;
                render::success(self.style, &format!("new session {}", self.session.id));
            }
            SlashCommand::Status => self.print_status(),
            SlashCommand::Model(None) => {
                term::println(&self.cfg.model);
                term::println(
                    &self
                        .style
                        .dim("use /model <name> to switch · /models to list"),
                );
            }
            SlashCommand::Model(Some(name)) => {
                self.cfg.model = name.clone();
                render::success(self.style, &format!("model → {name}"));
            }
            SlashCommand::Models => match rt.block_on(self.provider.list_models()) {
                Ok(models) if models.is_empty() => {
                    render::notice(self.style, "backend reported no models")
                }
                Ok(models) => {
                    term::println("");
                    for model in models {
                        if model == self.cfg.model {
                            term::println(&format!(
                                "  {} {}",
                                self.style.accent("●"),
                                self.style.bold(&model)
                            ));
                        } else {
                            term::println(&format!("    {}", self.style.dim(&model)));
                        }
                    }
                    term::println("");
                }
                Err(e) => render::error(self.style, &e.to_string()),
            },
            SlashCommand::Backend(None) => {
                term::println(&backend::provider_label(&self.cfg));
                term::println(
                    &self.style.dim(
                        "switch: /backend ollama [url] · /backend openai <base-url> [key] · /backend gguf <model.gguf> [port]",
                    ),
                );
            }
            SlashCommand::Backend(Some(spec)) => match self.parse_backend_spec(&spec) {
                Ok(backend) => self.set_backend(rt, backend),
                Err(e) => render::error(self.style, &e),
            },
            SlashCommand::Mode(None) => {
                term::println(self.mode.label());
            }
            SlashCommand::Mode(Some(value)) => match super::args::parse_agent_mode(&value) {
                Ok(mode) => {
                    self.mode = mode;
                    render::success(self.style, &format!("mode → {}", mode.label()));
                }
                Err(e) => render::error(self.style, &e),
            },
            SlashCommand::Approval(None) => {
                term::println(get_mode(&self.approval_mode).label());
            }
            SlashCommand::Approval(Some(value)) => match super::args::parse_approval(&value) {
                Ok(mode) => {
                    set_mode(&self.approval_mode, mode);
                    self.cfg.approval_mode = mode;
                    render::success(self.style, &format!("approval → {}", mode.label()));
                }
                Err(e) => render::error(self.style, &e),
            },
            SlashCommand::Tools => self.print_tools(),
            SlashCommand::Cwd(None) => {
                term::println(&self.cfg.workspace_root.display().to_string())
            }
            SlashCommand::Cwd(Some(path)) => self.change_workspace(path, input),
            SlashCommand::Attach(paths) => self.attach_paths(rt, paths),
            SlashCommand::Detach => {
                self.pending_attachments.clear();
                render::info(self.style, "pending attachments cleared");
            }
            SlashCommand::Sessions => self.list_sessions(),
            SlashCommand::Resume(id) => match self.resume(id) {
                Ok(()) => render::success(
                    self.style,
                    &format!(
                        "resumed {} ({} messages)",
                        self.session.id,
                        self.history.len()
                    ),
                ),
                Err(e) => render::error(self.style, &e),
            },
            SlashCommand::Export(path) => self.export(path),
            SlashCommand::History(n) => self.print_history(n),
            SlashCommand::Memory(parts) => self.handle_memory(parts),
            SlashCommand::Compact => self.print_context(),
            SlashCommand::Stats => self.print_stats(),
            SlashCommand::Init => self.run_prompt(rt, input, INIT_PROMPT.to_string()),
            SlashCommand::Skills => self.print_skills(),
            SlashCommand::Gguf(parts) => self.handle_gguf(rt, parts),
            SlashCommand::Hf(parts) => self.handle_hf(rt, parts),
            SlashCommand::Git(parts) => {
                let args = if parts.is_empty() {
                    "status --short".to_string()
                } else {
                    parts.join(" ")
                };
                self.run_shell(rt, format!("git --no-pager {args}"), input);
            }
            SlashCommand::Diff => self.print_git_review(),
            SlashCommand::Commit(message) => {
                if message.trim().is_empty() {
                    render::notice(self.style, "usage: /commit <message>  (local commit only)");
                } else {
                    match workspace::git_commit_all(&self.cfg.workspace_root, &message) {
                        Ok(out) => render::success(self.style, out.trim()),
                        Err(e) => render::error(self.style, &e.to_string()),
                    }
                }
            }
            SlashCommand::Save => match self.cfg.save(&self.cfg_path) {
                Ok(()) => {
                    render::success(self.style, &format!("saved {}", self.cfg_path.display()))
                }
                Err(e) => render::error(self.style, &e.to_string()),
            },
            SlashCommand::Unknown { name, .. } => {
                render::error(self.style, &format!("unknown command /{name} — try /help"));
            }
        }
        true
    }

    fn print_status(&self) {
        let s = self.style;
        let rows = [
            ("workspace", self.cfg.workspace_root.display().to_string()),
            ("backend", backend::provider_label(&self.cfg)),
            ("provider", self.provider.name().to_string()),
            ("model", self.cfg.model.clone()),
            ("mode", self.mode.label().to_string()),
            (
                "approval",
                get_mode(&self.approval_mode).label().to_string(),
            ),
            (
                "session",
                format!("{} ({})", self.session.id, self.session.path.display()),
            ),
        ];
        term::println("");
        for (label, value) in rows {
            term::println(&format!(
                "  {}  {}",
                s.muted(format!("{label:<9}")),
                s.bold(&value)
            ));
        }
        let tokens = approximate_tokens(&self.history);
        let budget = if self.cfg.max_context_tokens == 0 {
            "unlimited".to_string()
        } else {
            self.cfg.max_context_tokens.to_string()
        };
        term::println(&format!(
            "  {}  ~{} tokens across {} messages (budget {})",
            s.muted(format!("{:<9}", "context")),
            tokens,
            self.history.len(),
            budget
        ));
        term::println("");
    }

    fn print_stats(&self) {
        let tokens = approximate_tokens(&self.history);
        term::println("");
        term::println(&format!(
            "  {} {} messages · ~{} tokens · {} turns this session",
            self.style.accent("◆"),
            self.history.len(),
            render::human_tokens(tokens),
            self.run_counter
        ));
        if let Some(pct) = render::context_percent(tokens, self.cfg.max_context_tokens) {
            term::println(&format!(
                "  {} {}",
                self.style.muted("context remaining"),
                self.style.success(format!("{pct}%"))
            ));
        }
        term::println("");
    }

    fn print_tools(&self) {
        let s = self.style;
        term::println("");
        for spec in ToolExecutor::specs() {
            let decision = match spec.name.as_str() {
                "read_file" => self.cfg.tool_policy.read_file,
                "write_file" => self.cfg.tool_policy.write_file,
                "edit_file" => self.cfg.tool_policy.edit_file,
                "list_dir" => self.cfg.tool_policy.list_dir,
                "execute" => self.cfg.tool_policy.execute,
                _ => ToolDecision::Allow,
            };
            let mark = if decision == ToolDecision::Allow {
                s.success("allow")
            } else {
                s.error("deny ")
            };
            term::println(&format!("  {mark} {}", s.bold(&spec.name)));
            term::println(&format!("        {}", s.dim(&spec.description)));
        }
        term::println(&format!(
            "  {}",
            s.dim(format!(
                "approval: {} · sandbox: {:?}",
                get_mode(&self.approval_mode).label(),
                self.cfg.execution_env
            ))
        ));
        term::println("");
    }

    fn change_workspace(&mut self, path: String, input: &mut InputView) {
        let raw = PathBuf::from(&path);
        let candidate = if raw.is_absolute() {
            raw
        } else {
            self.cfg.workspace_root.join(raw)
        };
        match candidate.canonicalize() {
            Ok(dir) if dir.is_dir() => {
                self.cfg.workspace_root = dir.clone();
                let _ = self.skills.load_workspace_skills(&dir);
                input.refresh_files(&dir);
                render::success(self.style, &format!("workspace → {}", dir.display()));
            }
            Ok(_) => render::error(self.style, &format!("{path} is not a directory")),
            Err(e) => render::error(self.style, &format!("{path}: {e}")),
        }
    }

    fn attach_paths(&mut self, rt: &Handle, paths: Vec<String>) {
        if paths.is_empty() {
            if self.pending_attachments.is_empty() {
                render::info(self.style, "no pending attachments");
            } else {
                for (path, _) in &self.pending_attachments {
                    term::println(&format!("  {path}"));
                }
            }
            return;
        }
        let executor = self.executor();
        for path in paths {
            match rt.block_on(executor.execute("read_file", &json!({"path": path}))) {
                Ok(content) => {
                    render::info(self.style, &format!("attached {path}"));
                    self.pending_attachments.push((path, content));
                }
                Err(e) => render::error(self.style, &format!("could not attach {path}: {e}")),
            }
        }
    }

    fn list_sessions(&self) {
        let sessions = self.sessions.list();
        if sessions.is_empty() {
            render::info(self.style, "no saved sessions yet");
            return;
        }
        term::println("");
        for info in sessions.iter().take(25) {
            let current = info.id == self.session.id;
            let marker = if current {
                self.style.accent("●")
            } else {
                self.style.dim("○")
            };
            let name = if current {
                self.style.bold(&info.id)
            } else {
                info.id.clone()
            };
            term::println(&format!(
                "  {marker} {name}  {}",
                self.style.muted(age_label(info.modified))
            ));
        }
        term::println(&format!(
            "  {}",
            self.style.dim(self.sessions.dir().display().to_string())
        ));
        term::println("");
    }

    fn resume(&mut self, id: Option<String>) -> Result<(), String> {
        let session = match id {
            Some(id) => self.sessions.open(&id)?,
            None => self.sessions.open_latest()?,
        };
        let messages = self.sessions.load_messages(&session)?;
        self.run_counter = self.sessions.run_counter(&session);
        self.history = messages;
        self.session = session;
        Ok(())
    }

    fn export(&self, path: Option<String>) {
        let dst = path.map(PathBuf::from).unwrap_or_else(|| {
            self.cfg
                .workspace_root
                .join(format!("{}.md", self.session.id))
        });
        match self.sessions.export_markdown(&self.session, &dst) {
            Ok(path) => render::success(self.style, &format!("exported {}", path.display())),
            Err(e) => render::error(self.style, &e.to_string()),
        }
    }

    fn print_history(&self, n: usize) {
        let tail = self.sessions.tail(&self.session, n);
        if tail.is_empty() {
            render::info(self.style, "session is empty");
            return;
        }
        term::println("");
        for line in tail {
            term::println(&format!(
                "  {}",
                self.style.dim(session::preview(&line, 160))
            ));
        }
        term::println("");
    }

    fn handle_memory(&mut self, parts: Vec<String>) {
        match parts.first().map(|s| s.as_str()) {
            None => self.print_memory(),
            Some("add") => {
                let note = parts[1..].join(" ");
                if note.trim().is_empty() {
                    render::notice(self.style, "usage: /memory add <text>");
                    return;
                }
                match knowledge::append_project_memory(&self.cfg.workspace_root, &note) {
                    Ok(()) => render::success(
                        self.style,
                        "appended to project memory (.ai-studio/memory.md)",
                    ),
                    Err(e) => render::error(self.style, &e.to_string()),
                }
            }
            Some(other) => render::notice(
                self.style,
                &format!(
                    "unknown /memory subcommand `{other}` (use /memory or /memory add <text>)"
                ),
            ),
        }
    }

    fn print_memory(&self) {
        let global = self
            .cfg_path
            .parent()
            .map(|dir| knowledge::load_global_memory(&dir.join("global-memory.md")))
            .unwrap_or_default();
        let project = knowledge::load_project_memory(&self.cfg.workspace_root);
        term::println("");
        term::println(&format!("  {}", self.style.bold("Global Memory")));
        if global.trim().is_empty() {
            term::println(&format!("    {}", self.style.dim("(empty)")));
        } else {
            for line in global.lines().take(40) {
                term::println(&format!("    {line}"));
            }
        }
        term::println(&format!("  {}", self.style.bold("Project Memory")));
        if project.trim().is_empty() {
            term::println(&format!("    {}", self.style.dim("(empty)")));
        } else {
            for line in project.lines().take(40) {
                term::println(&format!("    {line}"));
            }
        }
        term::println("");
    }

    fn print_context(&self) {
        let tokens = approximate_tokens(&self.history);
        let budget = self.cfg.max_context_tokens;
        term::println(&format!(
            "  ~{} tokens · {} messages · budget {}",
            render::human_tokens(tokens),
            self.history.len(),
            if budget == 0 {
                "unlimited".to_string()
            } else {
                budget.to_string()
            }
        ));
        if budget > 0 && tokens > budget {
            render::notice(
                self.style,
                "older tool output will be trimmed automatically",
            );
        }
    }

    fn print_skills(&self) {
        term::println("");
        for skill in self.skills.list() {
            let origin = if skill.built_in {
                "built-in"
            } else {
                "workspace"
            };
            term::println(&format!(
                "  {} {}  {}",
                self.style.accent2(format!("/{}", skill.name)),
                self.style.muted(format!("[{origin}]")),
                self.style.dim(skill.description.clone())
            ));
        }
        term::println("");
    }

    fn print_git_review(&self) {
        match workspace::inspect_git(&self.cfg.workspace_root, self.cfg.max_output_bytes) {
            Ok(review) => {
                term::println("");
                term::println(&format!(
                    "  {} {}",
                    self.style.muted("branch"),
                    self.style.bold(review.branch)
                ));
                if review.status_lines.is_empty() {
                    render::info(self.style, "working tree clean");
                } else {
                    for line in review.status_lines.iter().take(40) {
                        term::println(&format!("    {}", diff_colored(self.style, line)));
                    }
                }
                if !review.diff_text.trim().is_empty() {
                    term::println("");
                    for line in review.diff_text.lines().take(200) {
                        term::println(&format!("  {}", diff_colored(self.style, line)));
                    }
                }
                term::println("");
            }
            Err(e) => render::error(self.style, &e.to_string()),
        }
    }

    fn parse_backend_spec(&self, spec: &str) -> Result<Backend, String> {
        let parts: Vec<&str> = spec.split_whitespace().collect();
        let kind = parts
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match kind.as_str() {
            "ollama" | "local" => Ok(Backend::Ollama {
                base_url: parts
                    .get(1)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| super::args::DEFAULT_OLLAMA_URL.into()),
            }),
            "openai" | "openai-compat" | "openai_compat" | "api" => {
                let base_url = parts
                    .get(1)
                    .ok_or_else(|| "usage: /backend openai <base-url> [api-key]".to_string())?;
                Ok(Backend::OpenAiCompat {
                    base_url: base_url.to_string(),
                    api_key: parts.get(2).map(|s| s.to_string()),
                })
            }
            "gguf" | "llama" | "llama.cpp" => {
                let path = parts
                    .get(1)
                    .ok_or_else(|| "usage: /backend gguf <model.gguf> [port]".to_string())?;
                let port = match parts.get(2) {
                    Some(value) => value
                        .parse::<u16>()
                        .map_err(|_| format!("invalid port `{value}`"))?,
                    None => match &self.cfg.backend {
                        Backend::Gguf { port, .. } => *port,
                        _ => super::args::DEFAULT_GGUF_PORT,
                    },
                };
                let binary = match &self.cfg.backend {
                    Backend::Gguf { binary, .. } => binary.clone(),
                    _ => None,
                };
                Ok(Backend::Gguf {
                    model_path: PathBuf::from(path),
                    binary,
                    port,
                    extra_args: Vec::new(),
                })
            }
            other => Err(format!(
                "unknown backend `{other}` (use ollama|openai|gguf)"
            )),
        }
    }

    fn set_backend(&mut self, rt: &Handle, backend: Backend) {
        let previous = self.cfg.backend.clone();
        self.cfg.backend = backend;
        self.gguf.stop(rt);
        match GgufRuntime::start_if_needed(rt, &self.cfg) {
            Ok(runtime) => {
                self.gguf = runtime;
                self.provider = build_provider(&self.cfg);
                render::success(
                    self.style,
                    &format!("backend → {}", backend::provider_label(&self.cfg)),
                );
            }
            Err(e) => {
                render::error(self.style, &format!("backend switch failed: {e}"));
                self.cfg.backend = previous;
                self.gguf = GgufRuntime::start_if_needed(rt, &self.cfg)
                    .unwrap_or_else(|_| GgufRuntime::none());
                self.provider = build_provider(&self.cfg);
            }
        }
    }

    fn handle_gguf(&mut self, rt: &Handle, parts: Vec<String>) {
        let sub = parts
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match sub.as_str() {
            "status" => {
                term::println(&backend::provider_label(&self.cfg));
                term::println(&self.style.dim(format!(
                    "managed child: {} · backend: {:?}",
                    if self.gguf.owns_child() { "yes" } else { "no" },
                    self.cfg.backend
                )));
            }
            "stop" => {
                self.gguf.stop(rt);
                render::success(self.style, "llama-server stopped");
            }
            "start" | "" => {
                let path = match parts.get(1) {
                    Some(p) => PathBuf::from(p),
                    None => match &self.cfg.backend {
                        Backend::Gguf { model_path, .. } => model_path.clone(),
                        _ => {
                            render::notice(self.style, "usage: /gguf start <model.gguf> [port]");
                            return;
                        }
                    },
                };
                let port = match parts.get(2) {
                    Some(value) => match value.parse::<u16>() {
                        Ok(p) => p,
                        Err(_) => {
                            render::error(self.style, &format!("invalid port `{value}`"));
                            return;
                        }
                    },
                    None => match &self.cfg.backend {
                        Backend::Gguf { port, .. } => *port,
                        _ => super::args::DEFAULT_GGUF_PORT,
                    },
                };
                let binary = match &self.cfg.backend {
                    Backend::Gguf { binary, .. } => binary.clone(),
                    _ => None,
                };
                self.set_backend(
                    rt,
                    Backend::Gguf {
                        model_path: path,
                        binary,
                        port,
                        extra_args: Vec::new(),
                    },
                );
            }
            other => render::notice(
                self.style,
                &format!("unknown /gguf subcommand `{other}` (start|stop|status)"),
            ),
        }
    }

    fn handle_hf(&mut self, rt: &Handle, parts: Vec<String>) {
        if parts.is_empty() {
            render::notice(
                self.style,
                "usage: /hf list <repo> · /hf download <repo> [file]",
            );
            return;
        }
        let cache = self.data_dir.join("hf-cache");
        match parts[0].to_ascii_lowercase().as_str() {
            "list" | "ls" => {
                let Some(repo) = parts.get(1) else {
                    render::notice(self.style, "usage: /hf list <repo>");
                    return;
                };
                let dl = HfDownloader::new(&cache);
                match rt.block_on(dl.list_repo_files(repo)) {
                    Ok(files) => {
                        term::println("");
                        for file in files {
                            term::println(&format!("  {file}"));
                        }
                        term::println("");
                    }
                    Err(e) => render::error(self.style, &e.to_string()),
                }
            }
            "download" | "pull" => {
                let Some(repo) = parts.get(1).cloned() else {
                    render::notice(self.style, "usage: /hf download <repo> [file]");
                    return;
                };
                let dl = HfDownloader::new(&cache);
                let explicit = parts.get(2).cloned();
                let file = match explicit {
                    Some(file) => file,
                    None => {
                        let files = match rt.block_on(dl.list_repo_files(&repo)) {
                            Ok(files) => files,
                            Err(e) => {
                                render::error(self.style, &e.to_string());
                                return;
                            }
                        };
                        let gguf = files
                            .iter()
                            .find(|f| {
                                f.ends_with(".gguf") && f.to_ascii_lowercase().contains("q4_k_m")
                            })
                            .or_else(|| files.iter().find(|f| f.ends_with(".gguf")));
                        match gguf {
                            Some(name) => name.clone(),
                            None if files.iter().any(|f| f.ends_with(".safetensors")) => {
                                self.download_safetensors(rt, dl, &repo);
                                return;
                            }
                            None => {
                                render::error(
                                    self.style,
                                    "no .gguf or .safetensors weights in this repo",
                                );
                                return;
                            }
                        }
                    }
                };
                self.download_gguf(rt, dl, &repo, &file);
            }
            other => render::notice(
                self.style,
                &format!("unknown /hf subcommand `{other}` (list|download)"),
            ),
        }
    }

    fn download_gguf(&self, rt: &Handle, dl: HfDownloader, repo: &str, file: &str) {
        let (tx, mut rx) = mpsc::channel::<DownloadProgress>(32);
        let repo_owned = repo.to_string();
        let file_owned = file.to_string();
        let handle =
            rt.spawn(async move { dl.download_if_missing(&repo_owned, &file_owned, tx).await });
        print_progress(&mut rx);
        match rt.block_on(handle) {
            Ok(Ok((path, skipped))) => render::success(
                self.style,
                &format!(
                    "{} {}",
                    if skipped { "cached" } else { "downloaded" },
                    path.display()
                ),
            ),
            Ok(Err(e)) => render::error(self.style, &e.to_string()),
            Err(e) => render::error(self.style, &e.to_string()),
        }
    }

    fn download_safetensors(&self, rt: &Handle, dl: HfDownloader, repo: &str) {
        let (tx, mut rx) = mpsc::channel::<DownloadProgress>(32);
        let repo_owned = repo.to_string();
        let handle = rt.spawn(async move { dl.download_safetensors_repo(&repo_owned, tx).await });
        print_progress(&mut rx);
        match rt.block_on(handle) {
            Ok(Ok(result)) => render::success(
                self.style,
                &format!(
                    "{} downloaded, {} skipped into {} ({} weight files)",
                    result.files_downloaded,
                    result.files_skipped,
                    result.repo_dir.display(),
                    result.weight_files.len()
                ),
            ),
            Ok(Err(e)) => render::error(self.style, &e.to_string()),
            Err(e) => render::error(self.style, &e.to_string()),
        }
    }
}

fn print_help(style: Style) {
    term::println("");
    for line in commands::help_text().lines() {
        if line.is_empty() {
            term::println("");
            continue;
        }
        if !line.starts_with(' ') {
            term::println(&format!("  {}", style.accent2(style.bold(line))));
            continue;
        }
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if trimmed.starts_with('/') || trimmed.starts_with('@') || trimmed.starts_with('!') {
            let (cmd, rest) = match trimmed.find("  ") {
                Some(pos) => (&trimmed[..pos], &trimmed[pos..]),
                None => (trimmed, ""),
            };
            term::println(&format!("{indent}{}{}", style.accent(cmd), style.dim(rest)));
        } else {
            term::println(&style.dim(line));
        }
    }
    term::println("");
}

fn diff_colored(style: Style, line: &str) -> String {
    let trimmed = line.trim_start();
    if trimmed.starts_with('+') && !trimmed.starts_with("+++") {
        style.success(line)
    } else if trimmed.starts_with('-') && !trimmed.starts_with("---") {
        style.error(line)
    } else if trimmed.starts_with("@@") {
        style.accent2(line)
    } else {
        style.dim(line)
    }
}

/// Which prompt the outer loop should consume.
enum InputOutcome {
    Text(String),
    Interrupt,
    Eof,
}

fn read_user_input(state: &State, input: &mut InputView) -> io::Result<InputOutcome> {
    if state.interactive {
        let mut line = match input.read_line(
            &state.prompt_prefix(),
            state.hint_left(),
            &state.status_text(),
            false,
        )? {
            ReadOutcome::Line(line) => line,
            ReadOutcome::Interrupt => return Ok(InputOutcome::Interrupt),
            ReadOutcome::Eof => return Ok(InputOutcome::Eof),
        };
        while line.trim_end().ends_with('\\') {
            let trimmed = line.trim_end();
            line = trimmed[..trimmed.len() - 1].to_string();
            let prompt = format!("  {} ", state.style.dim("…"));
            match input.read_line(
                &prompt,
                "continuation — enter sends",
                &state.status_text(),
                true,
            )? {
                ReadOutcome::Line(next) => {
                    line.push('\n');
                    line.push_str(&next);
                }
                ReadOutcome::Interrupt | ReadOutcome::Eof => break,
            }
        }
        Ok(InputOutcome::Text(line))
    } else {
        let mut out = io::stdout();
        let _ = write!(out, "{}", state.prompt_prefix());
        let _ = out.flush();
        let mut line = String::new();
        let read = io::stdin().lock().read_line(&mut line)?;
        if read == 0 {
            return Ok(InputOutcome::Eof);
        }
        let mut line = line.trim_end_matches(['\n', '\r']).to_string();
        while line.trim_end().ends_with('\\') {
            let trimmed = line.trim_end();
            line = trimmed[..trimmed.len() - 1].to_string();
            let _ = write!(out, "  … ");
            let _ = out.flush();
            let mut next = String::new();
            if io::stdin().lock().read_line(&mut next)? == 0 {
                break;
            }
            line.push('\n');
            line.push_str(next.trim_end_matches(['\n', '\r']));
        }
        Ok(InputOutcome::Text(line))
    }
}

pub fn run(
    rt: Handle,
    cfg: AppConfig,
    cfg_path: PathBuf,
    data_dir: PathBuf,
    sessions_dir: PathBuf,
    args: CliArgs,
) -> i32 {
    let interactive = term::is_interactive();
    let gguf = match GgufRuntime::start_if_needed(&rt, &cfg) {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("ai-studio-agent: {e}");
            return 1;
        }
    };
    let provider = build_provider(&cfg);
    let sessions = SessionStore::new(sessions_dir);
    let mut skills = SkillRegistry::with_builtins();
    let _ = skills.load_workspace_skills(&cfg.workspace_root);
    let approval_mode = shared_mode(args.approval.unwrap_or(cfg.approval_mode));
    let mut state = State {
        session: sessions.create(),
        sessions,
        history: Vec::new(),
        run_counter: 0,
        mode: args.mode.unwrap_or(AgentMode::Agent),
        approval_mode,
        provider,
        cfg,
        cfg_path,
        skills,
        pending_attachments: Vec::new(),
        no_stream: args.no_stream,
        gguf,
        data_dir: data_dir.clone(),
        style: Style::detect(),
        interactive,
    };

    let history_path = state.data_dir.join("cli_history.txt");
    let (mut history_file, history_entries) = HistoryFile::load(&history_path);
    let mut input = InputView::new(state.style, &state.cfg.workspace_root, history_entries);

    // Raw mode is held for the whole interactive session; all output goes
    // through `term`, which uses CRLF line endings while raw.
    let mut raw = if interactive {
        match term::RawMode::enter() {
            Ok(guard) => Some(guard),
            Err(e) => {
                eprintln!("ai-studio-agent: terminal raw mode unavailable: {e}");
                state.gguf.stop(&rt);
                return 1;
            }
        }
    } else {
        None
    };

    if let Some(id) = args.resume.clone() {
        match state.resume(id) {
            Ok(()) => render::success(
                state.style,
                &format!(
                    "resumed {} ({} messages)",
                    state.session.id,
                    state.history.len()
                ),
            ),
            Err(e) => render::error(state.style, &e),
        }
    }

    state.print_banner();

    if let Some(prompt) = args.prompt.clone() {
        if !prompt.trim().is_empty() {
            state.run_prompt(&rt, &mut input, prompt);
        }
    }

    let mut last_interrupt: Option<Instant> = None;
    loop {
        match read_user_input(&state, &mut input) {
            Ok(InputOutcome::Eof) => break,
            Ok(InputOutcome::Interrupt) => {
                let now = Instant::now();
                if last_interrupt
                    .map(|at| now.duration_since(at) < Duration::from_secs(2))
                    .unwrap_or(false)
                {
                    break;
                }
                last_interrupt = Some(now);
                term::println(
                    &state
                        .style
                        .dim("^C — press Ctrl+C again to exit, or Ctrl+D"),
                );
                continue;
            }
            Ok(InputOutcome::Text(raw_line)) => {
                last_interrupt = None;
                let line = raw_line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                input.state.record_history(&line);
                let _ = history_file.sync(input.state.history());
                if line == "?" {
                    print_help(state.style);
                    continue;
                }
                match commands::parse_line(&line) {
                    InputLine::Empty => {}
                    InputLine::Shell(cmd) => state.run_shell(&rt, cmd, &mut input),
                    InputLine::Prompt(text) => state.run_prompt(&rt, &mut input, text),
                    InputLine::Command(SlashCommand::Quit) => break,
                    InputLine::Command(SlashCommand::Unknown { name, args }) => {
                        let invocation = if args.is_empty() {
                            format!("/{name}")
                        } else {
                            format!("/{name} {args}")
                        };
                        if let Some((skill, expanded)) =
                            state.skills.expand_slash_command(&invocation)
                        {
                            render::success(state.style, &format!("skill /{skill}"));
                            state.run_prompt(&rt, &mut input, expanded);
                        } else {
                            render::error(
                                state.style,
                                &format!("unknown command /{name} — try /help"),
                            );
                        }
                    }
                    InputLine::Command(command) => {
                        if !state.handle_command(&rt, command, &mut input) {
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                render::error(state.style, &format!("input error: {e}"));
                break;
            }
        }
    }

    let _ = history_file.sync(input.state.history());
    tighten_permissions(history_file.path());
    if let Some(mut guard) = raw.take() {
        guard.restore();
    }
    term::println(&state.style.dim("session saved · goodbye"));
    state.gguf.stop(&rt);
    0
}

fn print_progress(rx: &mut mpsc::Receiver<DownloadProgress>) {
    let mut last_pct = u64::MAX;
    while let Some(progress) = rx.blocking_recv() {
        let pct = match progress.total {
            Some(total) if total > 0 => progress.downloaded.saturating_mul(100) / total,
            _ => continue,
        };
        if pct != last_pct {
            print!(
                "\r  downloading {:>3}% ({} / {})",
                pct,
                human_bytes(progress.downloaded),
                progress
                    .total
                    .map(human_bytes)
                    .unwrap_or_else(|| "?".into())
            );
            let _ = io::stdout().flush();
            last_pct = pct;
        }
    }
    if last_pct != u64::MAX {
        println!();
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn age_label(modified: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(modified)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn tighten_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}
