//! CLI argument parsing for the terminal agent (`chat` / `run` / `-p`).
//!
//! Hand-rolled to keep the dependency surface small; every value is exposed
//! through [`CliArgs`] so the REPL and headless runner stay testable.

use std::path::PathBuf;

use crate::agent::runner::AgentMode;
use crate::agent::sandbox::ApprovalMode;
use crate::config::Backend;

pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_GGUF_PORT: u16 = 8081;

/// Parsed command-line options.
#[derive(Debug, Clone, PartialEq)]
pub struct CliArgs {
    /// Run the interactive REPL (default `chat`).
    pub interactive: bool,
    /// Initial prompt, or the full prompt in headless mode.
    pub prompt: Option<String>,
    /// Emit newline-delimited JSON events (headless only).
    pub json: bool,
    /// Disable token streaming (print the final answer once).
    pub no_stream: bool,
    pub workspace: Option<PathBuf>,
    pub model: Option<String>,
    /// Explicit backend override (flags beat config and env).
    pub backend: Option<Backend>,
    pub approval: Option<ApprovalMode>,
    pub mode: Option<AgentMode>,
    pub max_steps: Option<usize>,
    /// `Some(None)` resumes the latest session; `Some(Some(id))` a specific one.
    pub resume: Option<Option<String>>,
    pub sessions_dir: Option<PathBuf>,
    pub help: bool,
    pub version: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            interactive: true,
            prompt: None,
            json: false,
            no_stream: false,
            workspace: None,
            model: None,
            backend: None,
            approval: None,
            mode: None,
            max_steps: None,
            resume: None,
            sessions_dir: None,
            help: false,
            version: false,
        }
    }
}

/// Any argument at all switches the binary into CLI mode; no arguments opens
/// the desktop GUI (backwards compatible).
pub fn is_cli_invocation(args: &[String]) -> bool {
    !args.is_empty()
}

/// Parse `args` (without the program name).
pub fn parse(args: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs::default();
    let mut i = 0usize;

    // Optional subcommand.
    let mut explicit_interactive = false;
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "chat" | "cli" | "interactive" => {
                out.interactive = true;
                explicit_interactive = true;
                i = 1;
            }
            "run" | "headless" => {
                out.interactive = false;
                i = 1;
            }
            _ => {}
        }
    }

    let mut base_url: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut gguf_path: Option<PathBuf> = None;
    let mut gguf_port: Option<u16> = None;
    let mut llama_bin: Option<String> = None;
    let mut backend_kind: Option<String> = None;
    let mut positional: Option<String> = None;

    while i < args.len() {
        let arg = args[i].as_str();
        let mut inline_value: Option<&str> = None;
        let flag = if let Some((head, tail)) = arg.split_once('=') {
            inline_value = Some(tail);
            head
        } else {
            arg
        };

        let take_value = |i: &mut usize, inline: Option<&str>| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for `{flag}`"))
        };

        match flag {
            "-h" | "--help" => out.help = true,
            "-V" | "--version" => out.version = true,
            "-p" | "--prompt" => {
                let v = take_value(&mut i, inline_value)?;
                out.prompt = Some(v);
            }
            "--json" => out.json = true,
            "--no-stream" => out.no_stream = true,
            "-C" | "--cwd" | "--workspace" => {
                let v = take_value(&mut i, inline_value)?;
                if v.trim().is_empty() {
                    return Err("workspace path cannot be empty".into());
                }
                out.workspace = Some(PathBuf::from(v));
            }
            "-m" | "--model" => out.model = Some(take_value(&mut i, inline_value)?),
            "--backend" => {
                backend_kind = Some(take_value(&mut i, inline_value)?.to_ascii_lowercase());
            }
            "--base-url" => base_url = Some(take_value(&mut i, inline_value)?),
            "--api-key" => api_key = Some(take_value(&mut i, inline_value)?),
            "--gguf" | "--model-path" => {
                let v = take_value(&mut i, inline_value)?;
                gguf_path = Some(PathBuf::from(v));
                backend_kind.get_or_insert_with(|| "gguf".into());
            }
            "--gguf-port" => {
                let v = take_value(&mut i, inline_value)?;
                gguf_port = Some(
                    v.parse::<u16>()
                        .map_err(|_| format!("invalid --gguf-port `{v}`"))?,
                );
            }
            "--llama-bin" | "--server-bin" => llama_bin = Some(take_value(&mut i, inline_value)?),
            "--approval" | "--approve" => {
                let v = take_value(&mut i, inline_value)?;
                out.approval = Some(parse_approval(&v)?);
            }
            "--mode" => {
                let v = take_value(&mut i, inline_value)?;
                out.mode = Some(parse_agent_mode(&v)?);
            }
            "--max-steps" => {
                let v = take_value(&mut i, inline_value)?;
                let n = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --max-steps `{v}`"))?;
                if n == 0 {
                    return Err("--max-steps must be at least 1".into());
                }
                out.max_steps = Some(n);
            }
            "--resume" | "--session" => {
                let id = match inline_value {
                    Some(v) => Some(v.to_string()),
                    None => {
                        let next = args.get(i + 1).map(String::as_str);
                        match next {
                            Some(v) if !v.starts_with('-') && v != "-" => {
                                i += 1;
                                Some(v.to_string())
                            }
                            _ => None,
                        }
                    }
                };
                out.resume = Some(id);
            }
            "--continue" => out.resume = Some(None),
            "--sessions-dir" => {
                out.sessions_dir = Some(PathBuf::from(take_value(&mut i, inline_value)?))
            }
            "--yolo" | "--dangerously-skip-permissions" => out.approval = Some(ApprovalMode::Yolo),
            "--plan" => {
                out.mode = Some(AgentMode::Plan);
                out.approval = Some(ApprovalMode::Plan);
            }
            _ if arg.starts_with('-') && arg != "-" => {
                return Err(format!("unknown option `{arg}`"));
            }
            _ => {
                if positional.is_some() {
                    return Err(format!("unexpected extra argument `{arg}`"));
                }
                positional = Some(arg.to_string());
            }
        }
        i += 1;
    }

    if let Some(p) = positional {
        if out.prompt.is_some() {
            return Err("prompt was provided twice (positional + --prompt)".into());
        }
        out.prompt = Some(p);
    }

    // `-p` without an explicit `chat` subcommand is headless.
    if out.prompt.is_some() && !explicit_interactive {
        out.interactive = false;
    }

    // Backend flags → typed Backend.
    if backend_kind.is_none() {
        if gguf_path.is_some() {
            backend_kind = Some("gguf".into());
        } else if base_url.is_some() || api_key.is_some() {
            backend_kind = Some("openai".into());
        }
    }
    if let Some(kind) = backend_kind {
        out.backend = Some(match kind.as_str() {
            "ollama" | "local" => Backend::Ollama {
                base_url: base_url.unwrap_or_else(|| DEFAULT_OLLAMA_URL.into()),
            },
            "openai" | "openai-compat" | "openai_compat" | "api" | "online" => {
                let base_url = base_url
                    .ok_or_else(|| "--base-url is required for --backend openai".to_string())?;
                Backend::OpenAiCompat { base_url, api_key }
            }
            "gguf" | "llama" | "llama.cpp" | "llamacpp" => {
                let model_path = gguf_path.ok_or_else(|| {
                    "--gguf <model.gguf> is required for --backend gguf".to_string()
                })?;
                Backend::Gguf {
                    model_path,
                    binary: llama_bin,
                    port: gguf_port.unwrap_or(DEFAULT_GGUF_PORT),
                    extra_args: Vec::new(),
                }
            }
            other => {
                return Err(format!(
                    "unknown backend `{other}` (use ollama|openai|gguf)"
                ))
            }
        });
    } else if base_url.is_some() || api_key.is_some() || gguf_port.is_some() {
        return Err("backend flags were given without --backend".into());
    }

    Ok(out)
}

/// Parse an approval mode from user input.
pub fn parse_approval(value: &str) -> Result<ApprovalMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "plan" | "readonly" | "read-only" => Ok(ApprovalMode::Plan),
        "ask" | "ask_per_tool" | "ask-per-tool" | "per-tool" => Ok(ApprovalMode::AskPerTool),
        "auto" | "auto_edit" | "auto-edit" | "autoedit" => Ok(ApprovalMode::AutoEdit),
        "yolo" | "allow" | "always" | "all" => Ok(ApprovalMode::Yolo),
        other => Err(format!(
            "unknown approval mode `{other}` (use plan|ask|auto|yolo)"
        )),
    }
}

/// Parse an agent mode from user input.
pub fn parse_agent_mode(value: &str) -> Result<AgentMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "ask" => Ok(AgentMode::Ask),
        "plan" => Ok(AgentMode::Plan),
        "agent" | "edit" | "code" => Ok(AgentMode::Agent),
        "goal" => Ok(AgentMode::Goal),
        other => Err(format!("unknown mode `{other}` (use ask|plan|agent|goal)")),
    }
}

/// Full usage text.
pub fn usage() -> String {
    format!(
        "\
ai-studio-agent — personal Linux coding agent (terminal + desktop)

USAGE
  ai-studio-agent                      Launch the desktop GUI
  ai-studio-agent chat [options]       Interactive terminal agent (qwen-style)
  ai-studio-agent run -p \"...\"        Headless one-shot run
  ai-studio-agent -p \"...\"             Same as run -p
  ai-studio-agent \"question\"           Interactive session seeded with a prompt

OPTIONS
  -p, --prompt <text>       Prompt for headless mode; use `-` to read stdin
      --json                Headless: emit newline-delimited JSON events
      --no-stream           Print only the final answer (no token streaming)
  -m, --model <name>        Model name (e.g. qwen2.5-coder:7b)
      --backend <kind>      ollama | openai | gguf
      --base-url <url>      Ollama / OpenAI-compatible endpoint (online API, vLLM, LAN peer)
      --api-key <key>       Bearer token for OpenAI-compatible endpoints
      --gguf <model.gguf>   Local GGUF file; auto-launches llama-server
      --gguf-port <port>    llama-server port (default {DEFAULT_GGUF_PORT})
      --llama-bin <path>    Explicit lu-llama-server / llama-server binary
  -C, --workspace <dir>     Workspace root for sandboxed tools (default: config)
      --mode <mode>         ask | plan | agent | goal
      --approval <mode>     plan | ask | auto | yolo
      --yolo                Shortcut for --approval yolo
      --plan                Shortcut for --mode plan --approval plan
      --max-steps <n>       Agent tool-call rounds per turn
      --resume [id]         Resume a session (latest when no id is given)
      --continue            Same as --resume
      --sessions-dir <dir>  Override the CLI session directory
  -h, --help                Show this help
  -V, --version             Show the version

ENVIRONMENT
  AI_STUDIO_WORKSPACE       Default workspace root
  AI_STUDIO_MODEL           Default model
  AI_STUDIO_BACKEND         ollama | openai | gguf
  OLLAMA_BASE_URL / OLLAMA_HOST
  OPENAI_BASE_URL / OPENAI_API_KEY / OPENAI_MODEL
  HF_TOKEN                  HuggingFace token for /hf downloads

INSIDE THE SESSION
  /help                     Slash command reference
  @path/to/file             Attach a workspace file to the next prompt
  !git status               Run a shell command (subject to approval)
"
    )
}

/// Version line.
pub fn version_line() -> String {
    format!("ai-studio-agent {}", env!("CARGO_PKG_VERSION"))
}
