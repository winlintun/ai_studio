//! Terminal control for the interactive surface: TTY detection, raw mode with
//! bracketed paste, key events, sizing, and in-place redraw helpers.
//!
//! Everything here degrades to a no-op / plain output when stdout is not a TTY,
//! so piped `chat` sessions still work.

use std::io::{self, IsTerminal, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::cursor::{Hide, MoveToColumn, MoveUp, Show};
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEvent};
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthStr;

/// Both stdin and stdout are terminals (interactive REPL possible).
pub fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Terminal width, clamped to something sane.
pub fn width() -> u16 {
    terminal::size()
        .map(|(w, _)| w)
        .unwrap_or(80)
        .clamp(20, 500)
}

/// Display width of a string after stripping ANSI SGR sequences.
pub fn visible_width(text: &str) -> usize {
    UnicodeWidthStr::width(strip_ansi(text).as_str())
}

/// Remove ANSI escape sequences (`ESC [ ... m`).
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Truncate to `max` display columns, appending an ellipsis when cut.
/// ANSI SGR sequences are preserved so styled lines keep their colors.
pub fn truncate_display(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let plain = strip_ansi(text);
    if UnicodeWidthStr::width(plain.as_str()) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            out.push(ch);
            if chars.peek() == Some(&'[') {
                out.push(chars.next().expect("peeked"));
                for code in chars.by_ref() {
                    out.push(code);
                    if code.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    if out.contains('\x1b') {
        out.push_str("\x1b[0m");
    }
    out.push('…');
    out
}

static RAW_ACTIVE: AtomicBool = AtomicBool::new(false);

fn newline() -> &'static str {
    if RAW_ACTIVE.load(Ordering::Relaxed) {
        "\r\n"
    } else {
        "\n"
    }
}

/// Raw-mode + bracketed-paste guard. Restoring happens on drop, including
/// panics, so the shell never stays in raw mode.
pub struct RawMode {
    active: bool,
}

impl RawMode {
    pub fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        RAW_ACTIVE.store(true, Ordering::Relaxed);
        let mut out = io::stdout();
        execute!(out, EnableBracketedPaste, Hide)?;
        Ok(Self { active: true })
    }

    pub fn restore(&mut self) {
        if !self.active {
            return;
        }
        let mut out = io::stdout();
        let _ = execute!(out, DisableBracketedPaste, Show);
        let _ = terminal::disable_raw_mode();
        RAW_ACTIVE.store(false, Ordering::Relaxed);
        self.active = false;
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Next terminal event, or `None` after `timeout` (used to animate the spinner).
pub fn poll_event(timeout: Duration) -> io::Result<Option<Event>> {
    if event::poll(timeout)? {
        Ok(Some(event::read()?))
    } else {
        Ok(None)
    }
}

/// True for press/repeat key events (filter release events on capable terminals).
pub fn is_press(key: &KeyEvent) -> bool {
    !matches!(key.kind, event::KeyEventKind::Release)
}

/// Clear `rows` lines above the cursor plus the current line, then park at the
/// start of the first cleared row.
pub fn clear_block(out: &mut Stdout, rows: u16) {
    let _ = queue!(out, MoveToColumn(0));
    let mut left = rows;
    while left > 0 {
        let _ = queue!(out, MoveUp(1), MoveToColumn(0));
        left -= 1;
    }
    let _ = queue!(out, Clear(ClearType::FromCursorDown));
}

/// Overwrite the current line with `text` (no newline) and flush.
pub fn replace_line(text: &str) {
    let mut out = io::stdout();
    let _ = queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine));
    let _ = write!(out, "{text}");
    let _ = out.flush();
}

/// Clear the current line and flush.
pub fn clear_line() {
    let mut out = io::stdout();
    let _ = queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine));
    let _ = out.flush();
}

/// Clear the visible screen and park the cursor at the top.
pub fn clear_screen() {
    let mut out = io::stdout();
    let _ = execute!(out, Clear(ClearType::All));
    let _ = execute!(out, crossterm::cursor::MoveTo(0, 0));
    let _ = out.flush();
}

/// Print a line and flush with a raw-mode-safe line ending.
pub fn println(text: &str) {
    let mut out = io::stdout();
    let _ = write!(out, "{text}{}", newline());
    let _ = out.flush();
}

/// Print without a newline and flush.
pub fn print(text: &str) {
    let mut out = io::stdout();
    let _ = write!(out, "{text}");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_display_keeps_ansi_and_counts_visible_columns() {
        let styled = "\x1b[35mabcdef\x1b[0m";
        let cut = truncate_display(styled, 4);
        assert_eq!(visible_width(&cut), 4);
        assert!(cut.starts_with("\x1b[35m"));
        assert!(strip_ansi(&cut).ends_with('…'));
        assert_eq!(truncate_display("abc", 4), "abc");
    }

    #[test]
    fn strip_ansi_removes_sgr_sequences() {
        assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi("plain"), "plain");
    }
}
