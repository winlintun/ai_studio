//! Slash command and input-line parsing for the terminal agent.

/// One built-in slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Quit,
    Clear,
    New,
    Status,
    Model(Option<String>),
    Models,
    Backend(Option<String>),
    Mode(Option<String>),
    Approval(Option<String>),
    Tools,
    Cwd(Option<String>),
    Attach(Vec<String>),
    Detach,
    Sessions,
    Resume(Option<String>),
    Export(Option<String>),
    History(usize),
    Memory(Vec<String>),
    Compact,
    Stats,
    Init,
    Skills,
    Gguf(Vec<String>),
    Hf(Vec<String>),
    Git(Vec<String>),
    Diff,
    Commit(String),
    Save,
    Unknown { name: String, args: String },
}

/// What the user typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputLine {
    Empty,
    Prompt(String),
    Command(SlashCommand),
    /// `!cmd` — run a shell command through the sandboxed executor.
    Shell(String),
}

/// Parse one input line. `/name rest` is a slash command, `!cmd` is a shell
/// escape, everything else is a prompt.
pub fn parse_line(line: &str) -> InputLine {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return InputLine::Empty;
    }
    if let Some(rest) = trimmed.strip_prefix('!') {
        let cmd = rest.trim();
        if cmd.is_empty() {
            return InputLine::Empty;
        }
        return InputLine::Shell(cmd.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('/') {
        return InputLine::Command(parse_slash(rest));
    }
    InputLine::Prompt(trimmed.to_string())
}

fn split_word(rest: &str) -> (&str, &str) {
    let rest = rest.trim();
    match rest.find(char::is_whitespace) {
        Some(pos) => (&rest[..pos], rest[pos..].trim()),
        None => (rest, ""),
    }
}

/// Parse `/command args...` (without the leading slash).
pub fn parse_slash(rest: &str) -> SlashCommand {
    let (name, args) = split_word(rest);
    let name = name.to_ascii_lowercase();
    let arg = args.trim();
    match name.as_str() {
        "" | "help" | "?" => SlashCommand::Help,
        "quit" | "exit" | "q" => SlashCommand::Quit,
        "clear" | "reset" => SlashCommand::Clear,
        "new" => SlashCommand::New,
        "status" | "info" => SlashCommand::Status,
        "models" | "ls-models" => SlashCommand::Models,
        "model" => {
            if arg.eq_ignore_ascii_case("list") {
                SlashCommand::Models
            } else if arg.is_empty() {
                SlashCommand::Model(None)
            } else {
                SlashCommand::Model(Some(arg.to_string()))
            }
        }
        "backend" => {
            if arg.is_empty() {
                SlashCommand::Backend(None)
            } else {
                SlashCommand::Backend(Some(arg.to_string()))
            }
        }
        "mode" => {
            if arg.is_empty() {
                SlashCommand::Mode(None)
            } else {
                SlashCommand::Mode(Some(arg.to_string()))
            }
        }
        "approval" | "approve" | "yolo" => {
            if name == "yolo" {
                SlashCommand::Approval(Some("yolo".into()))
            } else if arg.is_empty() {
                SlashCommand::Approval(None)
            } else {
                SlashCommand::Approval(Some(arg.to_string()))
            }
        }
        "tools" | "permissions" => SlashCommand::Tools,
        "cwd" | "cd" | "pwd" => {
            if arg.is_empty() {
                SlashCommand::Cwd(None)
            } else {
                SlashCommand::Cwd(Some(arg.to_string()))
            }
        }
        "attach" | "add" => {
            let paths: Vec<String> = arg
                .split_whitespace()
                .map(|s| s.trim_matches(|c| c == '"' || c == '\'').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if paths.is_empty() {
                SlashCommand::Attach(Vec::new())
            } else {
                SlashCommand::Attach(paths)
            }
        }
        "detach" | "clear-attachments" => SlashCommand::Detach,
        "sessions" => SlashCommand::Sessions,
        "resume" | "continue" => {
            if arg.is_empty() {
                SlashCommand::Resume(None)
            } else {
                SlashCommand::Resume(Some(arg.to_string()))
            }
        }
        "export" => {
            if arg.is_empty() {
                SlashCommand::Export(None)
            } else {
                SlashCommand::Export(Some(arg.to_string()))
            }
        }
        "history" => {
            let n = arg.parse::<usize>().unwrap_or(20).clamp(1, 500);
            SlashCommand::History(n)
        }
        "memory" | "memories" => SlashCommand::Memory(split_args(arg)),
        "compact" | "context" => SlashCommand::Compact,
        "stats" => SlashCommand::Stats,
        "init" => SlashCommand::Init,
        "skills" => SlashCommand::Skills,
        "gguf" | "llama" => SlashCommand::Gguf(split_args(arg)),
        "hf" | "huggingface" => SlashCommand::Hf(split_args(arg)),
        "git" => SlashCommand::Git(split_args(arg)),
        "diff" => SlashCommand::Diff,
        "commit" => SlashCommand::Commit(arg.to_string()),
        "save" => SlashCommand::Save,
        _ => SlashCommand::Unknown {
            name,
            args: arg.to_string(),
        },
    }
}

fn split_args(arg: &str) -> Vec<String> {
    arg.split_whitespace().map(String::from).collect()
}

/// Slash command reference printed by `/help`.
pub fn help_text() -> &'static str {
    "\
KEYBOARD
  Enter              Send · in a menu, confirm the highlighted item
  Tab                Complete /commands and @files
  ↑ / ↓              History · move inside a completion menu
  ← / →  Alt+B/F     Move by character / word
  Ctrl+A / E         Line start / end
  Ctrl+U / K / W     Delete to start / end / previous word
  Ctrl+L             Clear the screen
  Esc                Interrupt the model · clear input · close a menu
  Ctrl+C             Clear input · press twice to exit
  Ctrl+D             Delete under cursor · twice on empty input to exit

SLASH COMMANDS
  /help                      Show this help
  /quit                      Leave the session (Ctrl-D also works)
  /clear                     Clear the model context (keeps the session file)
  /new                       Start a fresh session
  /status                    Workspace, backend, model, modes, session
  /model [name]              Show or switch the model
  /models                    List models reported by the backend
  /backend [spec]            Show or switch backend:
                               /backend ollama [url]
                               /backend openai <base-url> [api-key]
                               /backend gguf <model.gguf> [port]
  /mode [ask|plan|agent|goal] Show or switch the agent mode
  /approval [plan|ask|auto|yolo] Show or switch tool approval
  /tools                     List tools and the active policy
  /cwd [dir]                 Show or change the workspace root
  /attach <path>...          Attach files to the next prompt
  /detach                    Drop pending attachments
  /sessions                  List saved sessions
  /resume [id]               Resume a session (latest when omitted)
  /history [n]               Show the last n stored messages
  /export [path]             Export the session as Markdown
  /memory [add <text>]       Show persistent memory, or append a project note
  /compact                   Show context token usage
  /stats                     Session statistics
  /skills                    List built-in and workspace skills
  /init                      Ask the model to generate AGENTS.md context
  /diff                      Show git status + diff
  /commit <message>          Stage all changes and commit locally (never pushes)
  /git <args>                Run `git <args>` in the workspace
  /gguf start <path> [port]  Launch a local llama-server
  /gguf status | stop
  /hf list <repo>            List files in a HuggingFace repo
  /hf download <repo> [file] Download a GGUF/safetensors file into the cache
  /save                      Persist the current model/backend/approval config

INPUT
  @path/to/file              Attach a workspace file (Tab completes paths)
  !command                   Run a shell command (approval policy applies)
  /<skill> [args]            Invoke a built-in or workspace slash skill
  ?                          Same as /help when the input is empty
"
}
