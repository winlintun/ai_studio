//! Arrow-key approval menu (qwen-code style permission box).
//!
//! The REPL enters raw mode before calling this, so the menu owns the keyboard
//! until the user confirms. Esc and Ctrl+C deny.

use std::io::{self, Write};

use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use crossterm::queue;
use crossterm::style::Print;
use crossterm::terminal::{Clear, ClearType};
use serde_json::Value;

use super::term;
use super::ui::Style;

/// What the user chose in the permission box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalAction {
    AllowOnce,
    AllowAlways,
    Deny,
    DenyWithReason,
}

const OPTIONS: [(&str, &str); 4] = [
    ("Yes, allow once", "run just this tool call"),
    ("Yes, always allow", "switch this session to YOLO"),
    ("No, deny", "the model is told why"),
    ("No, with feedback", "tell the model what to do instead"),
];

/// Interactive permission box. Blocks until a decision is made.
pub fn select_approval(style: Style, tool: &str, arguments: &Value) -> io::Result<ApprovalAction> {
    let mut selected = 0usize;
    let width = term::width() as usize;
    loop {
        let body = approval_body(style, tool, arguments, selected, width);
        let mut lines = vec![String::new()];
        lines.extend(super::render::frame(
            "Permission required",
            &body,
            style,
            width,
        ));
        lines.push(format!(
            "    {}",
            style.dim("↑/↓ select · enter confirm · 1-4 jump · esc deny")
        ));
        draw(&lines)?;

        let Some(event) = term::poll_event(std::time::Duration::from_millis(200))? else {
            continue;
        };
        let Event::Key(key) = event else {
            continue;
        };
        if !term::is_press(&key) {
            continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                selected = selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                selected = (selected + 1).min(OPTIONS.len() - 1);
            }
            KeyCode::Char(c) if ('1'..='4').contains(&c) => {
                selected = c as usize - '1' as usize;
            }
            KeyCode::Enter => {
                clear_block();
                return Ok(match selected {
                    0 => ApprovalAction::AllowOnce,
                    1 => ApprovalAction::AllowAlways,
                    2 => ApprovalAction::Deny,
                    _ => ApprovalAction::DenyWithReason,
                });
            }
            KeyCode::Esc => {
                clear_block();
                return Ok(ApprovalAction::Deny);
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                clear_block();
                return Ok(ApprovalAction::Deny);
            }
            _ => {}
        }
    }
}

fn approval_body(
    style: Style,
    tool: &str,
    arguments: &Value,
    selected: usize,
    width: usize,
) -> Vec<String> {
    let room = width.saturating_sub(10).max(20);
    let mut body = vec![
        format!(
            "{} {}",
            style.muted("tool:"),
            style.bold(super::ui::tool_card_label(tool, arguments))
        ),
        format!(
            "      {}",
            style.dim(term::truncate_display(
                &super::ui::approval_detail(tool, arguments, 240),
                room
            ))
        ),
        String::new(),
    ];
    for (idx, (label, desc)) in OPTIONS.iter().enumerate() {
        let marker = if idx == selected {
            style.accent("❯")
        } else {
            " ".to_string()
        };
        let number = format!("{}.", idx + 1);
        if idx == selected {
            body.push(format!(
                "{marker} {}  {}",
                style.bold(&number),
                style.bold(*label)
            ));
            body.push(format!(
                "    {} {}",
                " ".repeat(number.len()),
                style.dim(*desc)
            ));
        } else {
            body.push(format!(
                "{marker} {}  {}",
                style.muted(&number),
                style.muted(*label)
            ));
        }
    }
    body
}

fn draw(lines: &[String]) -> io::Result<()> {
    let mut out = io::stdout();
    let _ = queue!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown));
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            let _ = queue!(out, Print("\r\n"));
        }
        let _ = queue!(out, Clear(ClearType::CurrentLine), Print(line));
    }
    let up = (lines.len().saturating_sub(1)) as u16;
    if up > 0 {
        let _ = queue!(out, MoveUp(up));
    }
    let _ = queue!(out, MoveToColumn(0));
    out.flush()
}

fn clear_block() {
    let mut out = io::stdout();
    let _ = queue!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown));
    let _ = out.flush();
}
