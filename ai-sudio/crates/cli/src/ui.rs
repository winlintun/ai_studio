use ai_studio_core::protocol::{ApprovalDecision, DiffPreview, PendingApproval};
use std::io::{self, Write};

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const ITALIC: &str = "\x1b[3m";
pub const INDIGO: &str = "\x1b[38;5;105m";
pub const CYAN: &str = "\x1b[38;5;81m";
pub const GREEN: &str = "\x1b[38;5;114m";
pub const RED: &str = "\x1b[38;5;203m";
pub const AMBER: &str = "\x1b[38;5;215m";

pub fn print_banner(provider: &str, model: &str, mode: &str, workspace: &str) {
    println!();
    println!(
        "{BOLD}{INDIGO}╭──────────────────────────────────────────────────────────────╮{RESET}"
    );
    println!("{BOLD}{INDIGO}│{RESET}  {BOLD}AI Studio v2{RESET} {DIM}— Clean-Room Rust Coding Agent (Qwen/Gemini UX){RESET} {BOLD}{INDIGO}│{RESET}");
    println!(
        "{BOLD}{INDIGO}╰──────────────────────────────────────────────────────────────╯{RESET}"
    );
    println!("  {DIM}Provider:{RESET} {CYAN}{provider}{RESET}  {DIM}Model:{RESET} {BOLD}{model}{RESET}  {DIM}Mode:{RESET} {AMBER}{mode}{RESET}");
    println!("  {DIM}Workspace:{RESET} {workspace}");
    println!(
        "  {DIM}Type a prompt, @file to attach, /help for commands, or !cmd for shell.{RESET}"
    );
    println!();
}

pub fn print_diff(diff: &DiffPreview) {
    println!(
        "\n{DIM}┌─ Diff: {RESET}{BOLD}{}{RESET} {GREEN}+{}{RESET}/{RED}-{}{RESET}",
        diff.path, diff.additions, diff.deletions
    );
    for line in diff.unified_diff.lines().take(60) {
        if line.starts_with('+') && !line.starts_with("+++") {
            println!("{DIM}│{RESET} {GREEN}{line}{RESET}");
        } else if line.starts_with('-') && !line.starts_with("---") {
            println!("{DIM}│{RESET} {RED}{line}{RESET}");
        } else {
            println!("{DIM}│ {line}{RESET}");
        }
    }
    println!("{DIM}└────────────────────────────────────────────────────────{RESET}");
}

pub fn prompt_approval_tty(pending: &PendingApproval) -> ApprovalDecision {
    println!(
        "\n{BOLD}{AMBER}⚡ Tool Approval Required{RESET} [{CYAN}{}{RESET}] ({DIM}risk: {}{RESET})",
        pending.tool_call.name, pending.risk
    );
    println!("{DIM}Args:{RESET} {}", pending.tool_call.arguments);
    if let Some(ref diff) = pending.diff {
        print_diff(diff);
    }
    print!("{BOLD}[y]{RESET} Allow once  {BOLD}[a]{RESET} Allow always  {BOLD}[n]{RESET} Deny > ");
    let _ = io::stdout().flush();

    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return ApprovalDecision::Deny {
            feedback: Some("Failed to read approval input.".into()),
        };
    }
    match input.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => ApprovalDecision::AllowOnce,
        "a" | "always" => ApprovalDecision::AllowAlways,
        _ => ApprovalDecision::Deny {
            feedback: Some("Denied by user in terminal.".into()),
        },
    }
}
