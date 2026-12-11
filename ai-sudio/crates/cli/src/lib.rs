pub mod ui;

use ai_studio_core::agent::{AgentRunner, ApprovalHook, PolicyApprovalHook};
use ai_studio_core::config::{AppConfig, ApprovalMode, ProviderKind, SandboxMode};
use ai_studio_core::protocol::{AgentEvent, ApprovalDecision, PendingApproval};
use ai_studio_core::provider::build_provider;
use ai_studio_core::session::SessionStore;
use ai_studio_core::tools::{shell, ToolExecutor};
use ai_studio_server::run_server;
use ai_studio_server::state::AppState;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Repl,
    Prompt {
        prompt: String,
        json: bool,
    },
    Serve {
        host: Option<String>,
        port: Option<u16>,
        api_key: Option<String>,
    },
    Help,
}

#[derive(Debug, Clone)]
pub struct ParsedArgs {
    pub command: CliCommand,
    pub model: Option<String>,
    pub provider: Option<ProviderKind>,
    pub approval_mode: Option<ApprovalMode>,
    pub session_id: Option<String>,
    pub workspace: Option<PathBuf>,
}

pub fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> Result<ParsedArgs, String> {
    let args: Vec<String> = iter.into_iter().collect();
    let mut parsed = ParsedArgs {
        command: CliCommand::Repl,
        model: None,
        provider: None,
        approval_mode: None,
        session_id: None,
        workspace: None,
    };

    let mut prompt: Option<String> = None;
    let mut json = false;
    let mut serve = false;
    let mut host: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut api_key: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" | "help" => {
                parsed.command = CliCommand::Help;
                return Ok(parsed);
            }
            "serve" => {
                serve = true;
            }
            "-p" | "--prompt" => {
                i += 1;
                prompt = Some(args.get(i).ok_or("Missing value for --prompt")?.clone());
            }
            "--json" => {
                json = true;
            }
            "-m" | "--model" => {
                i += 1;
                parsed.model = Some(args.get(i).ok_or("Missing value for --model")?.clone());
            }
            "--provider" => {
                i += 1;
                let val = args.get(i).ok_or("Missing value for --provider")?;
                parsed.provider = Some(match val.to_ascii_lowercase().as_str() {
                    "ollama" => ProviderKind::Ollama,
                    "openai" | "openai_compat" => ProviderKind::OpenAiCompat,
                    "gemini" => ProviderKind::Gemini,
                    "gguf" => ProviderKind::Gguf,
                    other => return Err(format!("Unknown provider: {other}")),
                });
            }
            "--mode" => {
                i += 1;
                let val = args.get(i).ok_or("Missing value for --mode")?;
                parsed.approval_mode = Some(match val.to_ascii_lowercase().as_str() {
                    "plan" => ApprovalMode::Plan,
                    "ask" => ApprovalMode::Ask,
                    "auto_edit" | "auto-edit" => ApprovalMode::AutoEdit,
                    "yolo" => ApprovalMode::Yolo,
                    other => return Err(format!("Unknown approval mode: {other}")),
                });
            }
            "--yolo" => {
                parsed.approval_mode = Some(ApprovalMode::Yolo);
            }
            "--session" => {
                i += 1;
                parsed.session_id = Some(args.get(i).ok_or("Missing value for --session")?.clone());
            }
            "--workspace" | "-C" => {
                i += 1;
                parsed.workspace = Some(PathBuf::from(
                    args.get(i).ok_or("Missing value for --workspace")?,
                ));
            }
            "--host" => {
                i += 1;
                host = Some(args.get(i).ok_or("Missing value for --host")?.clone());
            }
            "--port" => {
                i += 1;
                let p = args.get(i).ok_or("Missing value for --port")?;
                port = Some(p.parse::<u16>().map_err(|_| format!("Invalid port: {p}"))?);
            }
            "--api-key" => {
                i += 1;
                api_key = Some(args.get(i).ok_or("Missing value for --api-key")?.clone());
            }
            other => {
                if other.starts_with('-') {
                    return Err(format!("Unknown flag: {other}"));
                }
                if prompt.is_none() && !serve {
                    prompt = Some(other.to_string());
                }
            }
        }
        i += 1;
    }

    if serve {
        parsed.command = CliCommand::Serve {
            host,
            port,
            api_key,
        };
    } else if let Some(p) = prompt {
        parsed.command = CliCommand::Prompt { prompt: p, json };
    }

    Ok(parsed)
}

pub fn print_usage() {
    println!(
        "AI Studio v2 — Clean-Room Rust Coding Agent\n\n\
         USAGE:\n  \
           ai-studio                          Launch interactive Qwen-style REPL\n  \
           ai-studio -p \"<prompt>\" [--json]   Run one-shot headless coding task\n  \
           ai-studio serve [--host H --port P] Launch Web/Desktop API & LAN OpenAI bridge\n\n\
         OPTIONS:\n  \
           --provider <ollama|openai|gemini|gguf>\n  \
           -m, --model <model>\n  \
           --mode <plan|ask|auto_edit|yolo>\n  \
           --yolo                             Shortcut for --mode yolo\n  \
           -C, --workspace <dir>\n  \
           --session <id>\n  \
           --api-key <token>                  LAN server Bearer token (required for 0.0.0.0)"
    );
}

struct TerminalApprovalHook;

#[async_trait::async_trait]
impl ApprovalHook for TerminalApprovalHook {
    async fn request_approval(&self, pending: PendingApproval) -> ApprovalDecision {
        tokio::task::spawn_blocking(move || ui::prompt_approval_tty(&pending))
            .await
            .unwrap_or(ApprovalDecision::Deny {
                feedback: Some("Approval task interrupted.".into()),
            })
    }
}

pub async fn run_cli(parsed: ParsedArgs) -> Result<(), String> {
    if parsed.command == CliCommand::Help {
        print_usage();
        return Ok(());
    }

    let config_path = AppConfig::default_config_dir().join("config.toml");
    let mut cfg = AppConfig::load_or_default(&config_path).unwrap_or_default();
    cfg.apply_env_overrides();

    if let Some(p) = parsed.provider {
        cfg.provider = p;
    }
    if let Some(m) = parsed.model {
        cfg.model = m;
    }
    if let Some(mode) = parsed.approval_mode {
        cfg.approval_mode = mode;
    }
    if let Some(ws) = parsed.workspace {
        cfg.workspace_dir = ws;
    }

    let sessions_dir = AppConfig::default_data_dir().join("sessions");
    let sessions = SessionStore::new(sessions_dir).map_err(|e| e.to_string())?;

    match parsed.command {
        CliCommand::Help => Ok(()),
        CliCommand::Serve {
            host,
            port,
            api_key,
        } => {
            if let Some(h) = host {
                cfg.lan_server.host = h;
            }
            if let Some(p) = port {
                cfg.lan_server.port = p;
            }
            if let Some(k) = api_key {
                cfg.lan_server.api_key = Some(k);
            }
            let dist = PathBuf::from("frontend/dist");
            let dist_opt = dist.exists().then_some(dist);
            println!(
                "AI Studio v2 Server listening on http://{}:{}",
                cfg.lan_server.host, cfg.lan_server.port
            );
            let state = AppState::new(cfg, config_path, sessions, dist_opt);
            run_server(state).await
        }
        CliCommand::Prompt { prompt, json } => {
            let session_id = parsed
                .session_id
                .unwrap_or_else(SessionStore::new_session_id);
            run_headless(&cfg, &sessions, &session_id, &prompt, json).await
        }
        CliCommand::Repl => {
            let session_id = parsed
                .session_id
                .unwrap_or_else(SessionStore::new_session_id);
            run_repl(cfg, sessions, session_id).await
        }
    }
}

async fn run_headless(
    cfg: &AppConfig,
    sessions: &SessionStore,
    session_id: &str,
    prompt: &str,
    json_output: bool,
) -> Result<(), String> {
    let provider = build_provider(cfg);
    let runner = AgentRunner {
        provider,
        model: cfg.model.clone(),
        executor: ToolExecutor::new(
            &cfg.workspace_dir,
            cfg.sandbox_mode,
            cfg.max_output_bytes,
            cfg.command_timeout_secs,
        ),
        approval_mode: cfg.approval_mode,
        max_turns: cfg.max_turns,
        system_prompt: AgentRunner::default_system_prompt(&cfg.workspace_dir),
    };

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(128);
    let allow_all = cfg.approval_mode == ApprovalMode::Yolo;
    let hook = Arc::new(PolicyApprovalHook { allow_all });

    let printer = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if json_output {
                if let Ok(line) = serde_json::to_string(&ev) {
                    println!("{line}");
                }
            } else {
                match ev {
                    AgentEvent::TextDelta { text } => {
                        print!("{text}");
                        let _ = io::stdout().flush();
                    }
                    AgentEvent::Error { message } => {
                        eprintln!("\nError: {message}");
                    }
                    AgentEvent::Done { .. } => {
                        println!();
                    }
                    _ => {}
                }
            }
        }
    });

    let res = runner
        .run_turn(sessions, session_id, prompt, hook, tx)
        .await
        .map_err(|e| e.to_string());
    let _ = printer.await;
    res.map(|_| ())
}

async fn run_repl(
    mut cfg: AppConfig,
    sessions: SessionStore,
    mut session_id: String,
) -> Result<(), String> {
    ui::print_banner(
        &format!("{:?}", cfg.provider),
        &cfg.model,
        &format!("{:?}", cfg.approval_mode),
        &cfg.workspace_dir.display().to_string(),
    );

    let stdin = io::stdin();
    loop {
        print!("{}ai-studio ({}) >{} ", ui::INDIGO, cfg.model, ui::RESET);
        let _ = io::stdout().flush();

        let mut line = String::new();
        let bytes = stdin
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(cmd) = trimmed.strip_prefix('!') {
            match shell::execute_command(
                &cfg.workspace_dir,
                cmd,
                SandboxMode::Host,
                cfg.command_timeout_secs,
                cfg.max_output_bytes,
            )
            .await
            {
                Ok(res) => println!(
                    "{}\n{}[exit {}]{}",
                    res.output,
                    ui::DIM,
                    res.exit_code,
                    ui::RESET
                ),
                Err(e) => eprintln!("{}Shell error: {e}{}", ui::RED, ui::RESET),
            }
            continue;
        }

        if trimmed.starts_with('/') {
            let mut parts = trimmed.split_whitespace();
            match parts.next().unwrap_or("") {
                "/exit" | "/quit" => break,
                "/help" => {
                    println!(
                        "{}Commands:{} /model <name>, /provider <ollama|openai|gemini|gguf>, \
                         /mode <plan|ask|auto_edit|yolo>, /sessions, /resume <id>, /clear, /exit, !<shell>",
                        ui::BOLD,
                        ui::RESET
                    );
                }
                "/model" => {
                    if let Some(m) = parts.next() {
                        cfg.model = m.to_string();
                        println!("{}Model switched to {}{}", ui::GREEN, cfg.model, ui::RESET);
                    }
                }
                "/provider" => {
                    if let Some(p) = parts.next() {
                        match p.to_ascii_lowercase().as_str() {
                            "ollama" => cfg.provider = ProviderKind::Ollama,
                            "openai" => cfg.provider = ProviderKind::OpenAiCompat,
                            "gemini" => cfg.provider = ProviderKind::Gemini,
                            "gguf" => cfg.provider = ProviderKind::Gguf,
                            _ => eprintln!("Unknown provider: {p}"),
                        }
                        println!("{}Provider: {:?}{}", ui::GREEN, cfg.provider, ui::RESET);
                    }
                }
                "/mode" => {
                    if let Some(m) = parts.next() {
                        match m.to_ascii_lowercase().as_str() {
                            "plan" => cfg.approval_mode = ApprovalMode::Plan,
                            "ask" => cfg.approval_mode = ApprovalMode::Ask,
                            "auto_edit" => cfg.approval_mode = ApprovalMode::AutoEdit,
                            "yolo" => cfg.approval_mode = ApprovalMode::Yolo,
                            _ => eprintln!("Unknown mode: {m}"),
                        }
                        println!(
                            "{}Approval mode: {:?}{}",
                            ui::GREEN,
                            cfg.approval_mode,
                            ui::RESET
                        );
                    }
                }
                "/sessions" => {
                    if let Ok(list) = sessions.list() {
                        for s in list.iter().take(15) {
                            println!(
                                "  {}{} ({} msgs){} — {}",
                                ui::CYAN,
                                s.session_id,
                                s.message_count,
                                ui::RESET,
                                s.title
                            );
                        }
                    }
                }
                "/resume" => {
                    if let Some(id) = parts.next() {
                        if SessionStore::validate_session_id(id).is_ok() {
                            session_id = id.to_string();
                            println!("{}Resumed session {}{}", ui::GREEN, session_id, ui::RESET);
                        }
                    }
                }
                "/clear" => {
                    session_id = SessionStore::new_session_id();
                    println!(
                        "{}Started fresh session {}{}",
                        ui::GREEN,
                        session_id,
                        ui::RESET
                    );
                }
                other => println!("Unknown command '{other}'. Type /help."),
            }
            continue;
        }

        let provider = build_provider(&cfg);
        let runner = AgentRunner {
            provider,
            model: cfg.model.clone(),
            executor: ToolExecutor::new(
                &cfg.workspace_dir,
                cfg.sandbox_mode,
                cfg.max_output_bytes,
                cfg.command_timeout_secs,
            ),
            approval_mode: cfg.approval_mode,
            max_turns: cfg.max_turns,
            system_prompt: AgentRunner::default_system_prompt(&cfg.workspace_dir),
        };

        let (tx, mut rx) = mpsc::channel::<AgentEvent>(128);
        let hook = Arc::new(TerminalApprovalHook);

        let renderer = tokio::spawn(async move {
            let mut in_thought = false;
            while let Some(ev) = rx.recv().await {
                match ev {
                    AgentEvent::ThoughtDelta { text } => {
                        if !in_thought {
                            print!("\n{}{}💭 Thinking: ", ui::DIM, ui::ITALIC);
                            in_thought = true;
                        }
                        print!("{text}");
                        let _ = io::stdout().flush();
                    }
                    AgentEvent::TextDelta { text } => {
                        if in_thought {
                            println!("{}\n", ui::RESET);
                            in_thought = false;
                        }
                        print!("{text}");
                        let _ = io::stdout().flush();
                    }
                    AgentEvent::ToolCompleted {
                        tool_name,
                        ok,
                        diff,
                        ..
                    } => {
                        if in_thought {
                            println!("{}", ui::RESET);
                            in_thought = false;
                        }
                        let badge = if ok {
                            format!("{}✓{}", ui::GREEN, ui::RESET)
                        } else {
                            format!("{}✗{}", ui::RED, ui::RESET)
                        };
                        println!("\n{badge} {}{tool_name}{}", ui::CYAN, ui::RESET);
                        if let Some(d) = diff {
                            ui::print_diff(&d);
                        }
                    }
                    AgentEvent::Error { message } => {
                        eprintln!("\n{}Error: {message}{}", ui::RED, ui::RESET);
                    }
                    AgentEvent::Done { .. } => {
                        if in_thought {
                            print!("{}", ui::RESET);
                        }
                        println!("\n");
                    }
                    _ => {}
                }
            }
        });

        let _ = runner
            .run_turn(&sessions, &session_id, trimmed, hook, tx)
            .await;
        let _ = renderer.await;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headless_and_serve_cli_args() {
        let p = parse_args(vec![
            "-p".into(),
            "Explain main.rs".into(),
            "--json".into(),
            "--provider".into(),
            "gemini".into(),
            "--model".into(),
            "gemini-2.5-pro".into(),
            "--yolo".into(),
        ])
        .unwrap();
        assert_eq!(
            p.command,
            CliCommand::Prompt {
                prompt: "Explain main.rs".into(),
                json: true
            }
        );
        assert_eq!(p.provider, Some(ProviderKind::Gemini));
        assert_eq!(p.approval_mode, Some(ApprovalMode::Yolo));

        let s = parse_args(vec![
            "serve".into(),
            "--host".into(),
            "0.0.0.0".into(),
            "--port".into(),
            "1858".into(),
            "--api-key".into(),
            "lan-key".into(),
        ])
        .unwrap();
        assert_eq!(
            s.command,
            CliCommand::Serve {
                host: Some("0.0.0.0".into()),
                port: Some(1858),
                api_key: Some("lan-key".into())
            }
        );
    }
}
