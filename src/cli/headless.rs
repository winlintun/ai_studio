//! Headless one-shot runner (`ai-studio-agent -p "..."`).
//!
//! Streams tokens to stdout (or NDJSON with `--json`), sends tool progress to
//! stderr, and exits non-zero when the agent fails.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::agent::runner::{expand_file_mentions_detailed, Agent, AgentEvent, AgentMode};
use crate::agent::tools::ToolExecutor;
use crate::app::build_provider;
use crate::config::AppConfig;
use crate::provider::Message;

use super::approval::PolicyApproval;
use super::args::CliArgs;
use super::backend::{provider_label, GgufRuntime};
use super::session::SessionStore;
use super::ui::{self, Style};

pub fn run(
    rt: Handle,
    cfg: AppConfig,
    cfg_path: PathBuf,
    data_dir: PathBuf,
    sessions_dir: PathBuf,
    args: CliArgs,
) -> i32 {
    let prompt = match resolve_prompt(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("ai-studio-agent: {e}");
            return 2;
        }
    };

    let mut gguf = match GgufRuntime::start_if_needed(&rt, &cfg) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("ai-studio-agent: {e}");
            return 1;
        }
    };

    let code = run_inner(
        &rt,
        &cfg,
        &cfg_path,
        &data_dir,
        &sessions_dir,
        &args,
        &prompt,
    );
    gguf.stop(&rt);
    code
}

#[allow(clippy::too_many_arguments)]
fn run_inner(
    rt: &Handle,
    cfg: &AppConfig,
    cfg_path: &std::path::Path,
    data_dir: &std::path::Path,
    sessions_dir: &std::path::Path,
    args: &CliArgs,
    prompt: &str,
) -> i32 {
    let style = Style::detect();
    let provider = build_provider(cfg);
    let executor = ToolExecutor::from_config(cfg);
    let (expanded, attached, missing) =
        rt.block_on(expand_file_mentions_detailed(prompt, &executor));
    for path in &attached {
        if !args.json {
            eprintln!("{}", style.dim(format!("📎 attached {path}")));
        }
    }
    for path in &missing {
        if !args.json {
            eprintln!("{}", style.yellow(format!("⚠ could not attach @{path}")));
        }
    }

    let mode = args.mode.unwrap_or(AgentMode::Agent);
    let approval_mode = args.approval.unwrap_or(cfg.approval_mode);
    let mut messages = vec![Message::system(super::system_prompt(cfg_path, cfg, mode))];
    let input_len = messages.len();
    messages.push(Message::user(expanded));

    let model = cfg.model.clone();
    let max_steps = cfg.max_steps;
    let max_context_tokens = cfg.max_context_tokens;
    let pipeline = super::build_pipeline(cfg);
    let approval = Arc::new(PolicyApproval::new(approval_mode));
    let stream = !args.no_stream;

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(64);
    let run = rt.spawn(async move {
        let mut agent = Agent::new(provider, executor)
            .with_pipeline(pipeline)
            .with_approval(approval);
        agent.max_steps = max_steps;
        agent.max_context_tokens = max_context_tokens;
        agent.mode = mode;
        if stream {
            agent.run_streaming(&model, &messages, &tx).await
        } else {
            agent.run_with_events(&model, &messages, &tx).await
        }
    });

    let mut printed_token = false;
    let mut final_text: Option<String> = None;
    let mut failed = false;
    while let Some(event) = rx.blocking_recv() {
        match event {
            AgentEvent::Token(delta) => {
                printed_token = true;
                if args.json {
                    println!("{}", json!({"type": "token", "text": delta}));
                } else {
                    print!("{delta}");
                    let _ = std::io::stdout().flush();
                }
            }
            AgentEvent::StepStarted {
                step,
                tool_name,
                arguments,
            } => {
                if printed_token && !args.json {
                    println!();
                    printed_token = false;
                }
                if args.json {
                    println!(
                        "{}",
                        json!({
                            "type": "tool_start",
                            "step": step,
                            "tool": tool_name,
                            "arguments": arguments,
                        })
                    );
                } else {
                    eprintln!(
                        "{} {} {}",
                        style.accent("●"),
                        style.bold(ui::tool_card_label(&tool_name, &arguments)),
                        style.muted(format!("step {step}"))
                    );
                }
            }
            AgentEvent::StepDone {
                tool_name, result, ..
            } => {
                if args.json {
                    println!(
                        "{}",
                        json!({
                            "type": "tool_end",
                            "tool": tool_name,
                            "result": ui::truncate_chars(&result, 8000),
                        })
                    );
                } else {
                    let is_error = result.trim_start().starts_with("[tool error]");
                    let total = result.lines().count();
                    let mut lines = result.lines();
                    let first = ui::first_line(lines.next().unwrap_or("(no output)"), 160);
                    let (marker, body) = if is_error {
                        (style.error("└ error"), style.error(first))
                    } else {
                        (style.dim("└"), style.dim(first))
                    };
                    eprintln!("  {marker} {body}");
                    for line in lines.take(5) {
                        eprintln!("    {}", style.dim(ui::truncate_chars(line, 160)));
                    }
                    if total > 6 {
                        eprintln!("    {}", style.muted(format!("… (+{} lines)", total - 6)));
                    }
                }
            }
            AgentEvent::Notice(text) => {
                if args.json {
                    println!("{}", json!({"type": "notice", "text": text}));
                } else {
                    eprintln!("{}", style.yellow(text));
                }
            }
            AgentEvent::Finished {
                final_text: text, ..
            } => {
                final_text = Some(text);
            }
            AgentEvent::Failed { error } => {
                failed = true;
                if args.json {
                    println!("{}", json!({"type": "error", "error": error}));
                } else {
                    eprintln!("{}", style.red(format!("✖ {error}")));
                }
            }
        }
    }

    if args.json {
        if let Some(text) = &final_text {
            println!("{}", json!({"type": "final", "text": text}));
        }
    } else if let Some(text) = &final_text {
        if printed_token {
            println!();
        } else if !text.is_empty() {
            println!("{text}");
        }
    }

    let result = rt.block_on(run);
    let exit = match result {
        Ok(Ok(outcome)) => {
            let sessions = SessionStore::new(sessions_dir);
            let session = sessions.create();
            match sessions.append_turn(&session, 1, input_len, &outcome.messages) {
                Ok(lines) if lines > 0 => {
                    if args.json {
                        println!(
                            "{}",
                            json!({"type": "session", "id": session.id, "path": session.path})
                        );
                    } else {
                        eprintln!(
                            "{}",
                            style.dim(format!(
                                "session {} ({})",
                                session.id,
                                session.path.display()
                            ))
                        );
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    if args.json {
                        println!(
                            "{}",
                            json!({"type": "notice", "text": format!("session not saved: {e}")})
                        );
                    } else {
                        eprintln!("{}", style.yellow(format!("⚠ session not saved: {e}")));
                    }
                }
            }
            let _ = data_dir;
            if failed {
                1
            } else {
                0
            }
        }
        Ok(Err(e)) => {
            if !failed {
                if args.json {
                    println!("{}", json!({"type": "error", "error": e.to_string()}));
                } else {
                    eprintln!("{}", style.red(format!("✖ {e}")));
                }
            }
            1
        }
        Err(join) => {
            if args.json {
                println!(
                    "{}",
                    json!({"type": "error", "error": format!("agent task panicked: {join}")})
                );
            } else {
                eprintln!("{}", style.red(format!("✖ agent task panicked: {join}")));
            }
            1
        }
    };
    if !args.json {
        eprintln!("{}", style.dim(format!("backend: {}", provider_label(cfg))));
    }
    exit
}

fn resolve_prompt(args: &CliArgs) -> Result<String, String> {
    match &args.prompt {
        Some(p) if p == "-" => read_stdin(),
        Some(p) if !p.trim().is_empty() => Ok(p.clone()),
        Some(_) => Err("prompt is empty".into()),
        None => {
            use std::io::IsTerminal;
            if std::io::stdin().is_terminal() {
                Err(
                    "no prompt provided — use `-p \"...\"`, a positional prompt, or pipe stdin"
                        .into(),
                )
            } else {
                read_stdin()
            }
        }
    }
}

fn read_stdin() -> Result<String, String> {
    let mut raw = String::new();
    std::io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| format!("read stdin: {e}"))?;
    if raw.trim().is_empty() {
        return Err("stdin was empty".into());
    }
    Ok(raw)
}
