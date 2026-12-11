//! Custom terminal line editor with history and completion menus.
//!
//! qwen-code style: a single-line input with a horizontal scroll window, an
//! inline hint/status row, and popup menus for `/commands` and `@files`.
//! Editing state is pure and unit-tested; [`InputView`] handles raw-mode keys
//! and redraws in place.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crossterm::cursor::MoveToColumn;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::queue;
use crossterm::style::Print;
use crossterm::terminal::{Clear, ClearType};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::term;
use super::ui::Style;

/// One completion entry shown in the popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub value: String,
    pub description: String,
}

/// What kind of token the cursor is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Slash,
    File,
}

/// Active token context (`/mod` or `@src/ma`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionContext {
    pub kind: CompletionKind,
    pub prefix: String,
    /// Char index where the token starts (including `/` or `@`).
    pub start: usize,
}

/// Built-in slash commands shown by the popup (name, description).
const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("help", "Show commands and keyboard shortcuts"),
    ("quit", "Exit the session"),
    ("clear", "Clear the model context"),
    ("new", "Start a fresh session"),
    ("status", "Workspace, backend, model, context"),
    ("model", "Show or switch the model"),
    ("models", "List models from the backend"),
    ("backend", "Switch backend (ollama/openai/gguf)"),
    ("mode", "ask | plan | agent | goal"),
    ("approval", "plan | ask | auto | yolo"),
    ("tools", "Tools and the active policy"),
    ("cwd", "Show or change the workspace"),
    ("attach", "Attach files to the next prompt"),
    ("detach", "Drop pending attachments"),
    ("sessions", "List saved sessions"),
    ("resume", "Resume a session"),
    ("export", "Export the session as Markdown"),
    ("history", "Show stored messages"),
    ("memory", "Show or add persistent memory"),
    ("compact", "Context token usage"),
    ("skills", "List slash skills"),
    ("gguf", "Start/stop/inspect llama-server"),
    ("hf", "HuggingFace list/download"),
    ("git", "Run git in the workspace"),
    ("diff", "Git status and diff"),
    ("commit", "Local commit"),
    ("init", "Generate AGENTS.md context"),
    ("stats", "Session statistics"),
    ("save", "Persist config"),
];

/// Case-insensitive fuzzy match score (higher is better).
fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay = haystack.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    if let Some(pos) = hay.find(&needle) {
        return Some(100 - pos.min(90) as i32);
    }
    let mut score = 20i32;
    let mut last = 0usize;
    for ch in needle.chars() {
        let found = hay[last..].find(ch)?;
        score -= (found as i32).min(5);
        last += found + ch.len_utf8();
    }
    Some(score.max(1))
}

/// Slash commands matching `prefix` (without the leading `/`).
pub fn filter_slash(prefix: &str) -> Vec<Completion> {
    let mut matches: Vec<(i32, Completion)> = SLASH_COMMANDS
        .iter()
        .filter_map(|(name, description)| {
            fuzzy_score(name, prefix).map(|score| {
                (
                    score,
                    Completion {
                        value: (*name).to_string(),
                        description: (*description).to_string(),
                    },
                )
            })
        })
        .collect();
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.value.cmp(&b.1.value)));
    matches.into_iter().map(|(_, c)| c).collect()
}

/// Workspace files matching an `@` prefix, best first.
pub fn filter_files(files: &[String], prefix: &str) -> Vec<Completion> {
    let mut matches: Vec<(i32, Completion)> = files
        .iter()
        .filter_map(|path| {
            fuzzy_score(path, prefix).map(|score| {
                (
                    score,
                    Completion {
                        value: path.clone(),
                        description: String::new(),
                    },
                )
            })
        })
        .collect();
    matches.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.value.len().cmp(&b.1.value.len()))
            .then_with(|| a.1.value.cmp(&b.1.value))
    });
    matches.into_iter().take(8).map(|(_, c)| c).collect()
}

/// Pure editing buffer + history state.
#[derive(Debug, Clone, Default)]
pub struct EditorState {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    hist_idx: Option<usize>,
    draft: String,
}

impl EditorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn set_text(&mut self, text: &str) {
        self.chars = text.chars().collect();
        self.cursor = self.chars.len();
        self.hist_idx = None;
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.hist_idx = None;
        self.draft.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn cursor_at_start(&self) -> bool {
        self.cursor == 0
    }

    pub fn cursor_at_end(&self) -> bool {
        self.cursor == self.chars.len()
    }

    pub fn set_cursor(&mut self, idx: usize) {
        self.cursor = idx.min(self.chars.len());
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch == '\n' || ch == '\r' {
            return;
        }
        if ch.is_control() {
            return;
        }
        self.chars.insert(self.cursor, ch);
        self.cursor += 1;
        self.hist_idx = None;
    }

    pub fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\n' || ch == '\r' {
                self.insert_char(' ');
            } else {
                self.insert_char(ch);
            }
        }
    }

    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        let start = start.min(self.chars.len());
        let end = end.min(self.chars.len()).max(start);
        self.chars.splice(start..end, text.chars());
        self.cursor = start + text.chars().count();
        self.hist_idx = None;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
            self.hist_idx = None;
        }
    }

    pub fn delete_forward(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
            self.hist_idx = None;
        }
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.chars.len() {
            self.cursor += 1;
        }
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.chars.len();
    }

    fn is_word(ch: char) -> bool {
        ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.' || ch == '/'
    }

    pub fn move_word_left(&mut self) {
        while self.cursor > 0 && !Self::is_word(self.chars[self.cursor - 1]) {
            self.cursor -= 1;
        }
        while self.cursor > 0 && Self::is_word(self.chars[self.cursor - 1]) {
            self.cursor -= 1;
        }
    }

    pub fn move_word_right(&mut self) {
        while self.cursor < self.chars.len() && !Self::is_word(self.chars[self.cursor]) {
            self.cursor += 1;
        }
        while self.cursor < self.chars.len() && Self::is_word(self.chars[self.cursor]) {
            self.cursor += 1;
        }
    }

    pub fn kill_to_start(&mut self) {
        self.chars.drain(..self.cursor);
        self.cursor = 0;
        self.hist_idx = None;
    }

    pub fn kill_to_end(&mut self) {
        self.chars.truncate(self.cursor);
        self.hist_idx = None;
    }

    pub fn delete_word_back(&mut self) {
        let end = self.cursor;
        self.move_word_left();
        self.chars.drain(self.cursor..end);
        self.hist_idx = None;
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        match self.hist_idx {
            None => {
                self.draft = self.text();
                self.hist_idx = Some(self.history.len() - 1);
            }
            Some(0) => {}
            Some(idx) => self.hist_idx = Some(idx - 1),
        }
        if let Some(idx) = self.hist_idx {
            self.chars = self.history[idx].chars().collect();
            self.cursor = self.chars.len();
        }
    }

    pub fn history_next(&mut self) {
        match self.hist_idx {
            None => {}
            Some(idx) if idx + 1 < self.history.len() => {
                self.hist_idx = Some(idx + 1);
                self.chars = self.history[idx + 1].chars().collect();
                self.cursor = self.chars.len();
            }
            Some(_) => {
                self.hist_idx = None;
                self.chars = self.draft.chars().collect();
                self.cursor = self.chars.len();
            }
        }
    }

    pub fn record_history(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) == Some(line) {
            return;
        }
        self.history.push(line.to_string());
        if self.history.len() > 500 {
            self.history.remove(0);
        }
        self.hist_idx = None;
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// The token under the cursor that could be completed, if any.
    pub fn completion_context(&self) -> Option<CompletionContext> {
        let text: String = self.chars[..self.cursor].iter().collect();
        let trimmed_end = text.trim_end_matches(|c: char| c.is_whitespace());
        if trimmed_end.len() != text.len() {
            return None;
        }
        if text.starts_with('/') && !text.contains(char::is_whitespace) {
            return Some(CompletionContext {
                kind: CompletionKind::Slash,
                prefix: text[1..].to_string(),
                start: 0,
            });
        }
        let word_start = text
            .rfind(char::is_whitespace)
            .map(|pos| pos + text[pos..].chars().next().map(char::len_utf8).unwrap_or(1))
            .unwrap_or(0);
        let word = &text[word_start..];
        let at = word.strip_prefix('@')?;
        if at.contains('/') && at.split('/').any(|seg| seg.is_empty()) {
            // Allow `@src/` and `@./x`, only reject a bare `@`.
        }
        Some(CompletionContext {
            kind: CompletionKind::File,
            prefix: at.to_string(),
            start: text[..word_start].chars().count(),
        })
    }

    /// Replace the active token with `value`.
    pub fn apply_completion(&mut self, ctx: &CompletionContext, value: &str) {
        let replacement = match ctx.kind {
            CompletionKind::Slash => format!("/{value} "),
            CompletionKind::File => format!("@{value} "),
        };
        self.replace_range(ctx.start, self.cursor, &replacement);
    }
}

/// Append-only line history (`0600`, capped navigation in memory).
pub struct HistoryFile {
    path: PathBuf,
    persisted: usize,
}

impl HistoryFile {
    pub fn load(path: impl Into<PathBuf>) -> (Self, Vec<String>) {
        let path = path.into();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut entries: Vec<String> = text
            .lines()
            .map(|line| line.trim_end().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        if entries.len() > 500 {
            entries.drain(..entries.len() - 500);
        }
        let persisted = entries.len();
        (Self { path, persisted }, entries)
    }

    /// Append entries that were added since the last sync.
    pub fn sync(&mut self, entries: &[String]) -> io::Result<()> {
        if self.persisted >= entries.len() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&self.path)?;
        for entry in &entries[self.persisted..] {
            writeln!(file, "{}", entry.replace('\n', " "))?;
        }
        self.persisted = entries.len();
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Result of one interactive read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    Line(String),
    Eof,
    /// Ctrl+C pressed at the prompt.
    Interrupt,
}

struct Popup {
    kind: CompletionKind,
    items: Vec<Completion>,
    selected: usize,
    start: usize,
}

/// Interactive input view owning terminal drawing and completion popups.
pub struct InputView {
    pub state: EditorState,
    style: Style,
    files: Vec<String>,
    popup: Option<Popup>,
    popup_dismissed: bool,
}

impl InputView {
    pub fn new(style: Style, workspace: &Path, history: Vec<String>) -> Self {
        let mut state = EditorState::new();
        for entry in history {
            state.record_history(&entry);
        }
        Self {
            state,
            style,
            files: list_files(workspace),
            popup: None,
            popup_dismissed: false,
        }
    }

    pub fn refresh_files(&mut self, workspace: &Path) {
        self.files = list_files(workspace);
    }

    fn active_context(&self) -> Option<CompletionContext> {
        self.state.completion_context()
    }

    fn refresh_popup(&mut self) {
        if self.popup_dismissed {
            return;
        }
        let Some(ctx) = self.active_context() else {
            self.popup = None;
            return;
        };
        let items = match ctx.kind {
            CompletionKind::Slash => filter_slash(&ctx.prefix),
            CompletionKind::File => filter_files(&self.files, &ctx.prefix),
        };
        if items.is_empty() {
            self.popup = None;
            return;
        }
        let selected = self
            .popup
            .as_ref()
            .filter(|p| p.kind == ctx.kind && p.start == ctx.start)
            .map(|p| p.selected.min(items.len() - 1))
            .unwrap_or(0);
        self.popup = Some(Popup {
            kind: ctx.kind,
            items,
            selected,
            start: ctx.start,
        });
    }

    fn accept_completion(&mut self) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        let Some(item) = popup.items.get(popup.selected) else {
            return;
        };
        if let Some(ctx) = self.active_context() {
            self.state.apply_completion(&ctx, &item.value);
        }
        self.popup_dismissed = false;
    }

    /// Read one submitted line, handling editing keys, history, and popups.
    pub fn read_line(
        &mut self,
        prompt: &str,
        hint_left: &str,
        status: &str,
        allow_empty: bool,
    ) -> io::Result<ReadOutcome> {
        self.state.clear();
        self.popup = None;
        self.popup_dismissed = false;
        let prompt_w = term::visible_width(prompt);
        self.draw(prompt, prompt_w, hint_left, status);

        loop {
            let Some(event) = term::poll_event(std::time::Duration::from_millis(100))? else {
                continue;
            };
            let mut dirty = true;
            match event {
                Event::Resize(_, _) => {}
                Event::Paste(text) => {
                    self.state.insert_str(&text);
                    self.popup_dismissed = false;
                    self.refresh_popup();
                }
                Event::Key(key) if term::is_press(&key) => {
                    if let Some(outcome) = self.handle_key(key, prompt, allow_empty)? {
                        return Ok(outcome);
                    }
                }
                _ => dirty = false,
            }
            if dirty {
                let prompt_w = term::visible_width(prompt);
                self.draw(prompt, prompt_w, hint_left, status);
            }
        }
    }

    fn handle_key(
        &mut self,
        key: KeyEvent,
        prompt: &str,
        allow_empty: bool,
    ) -> io::Result<Option<ReadOutcome>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.finish(prompt, false);
                return Ok(Some(ReadOutcome::Interrupt));
            }
            KeyCode::Char('d') if ctrl => {
                if self.state.is_empty() {
                    self.finish(prompt, false);
                    return Ok(Some(ReadOutcome::Eof));
                }
                self.state.delete_forward();
            }
            KeyCode::Char('l') if ctrl => {
                term::clear_screen();
            }
            KeyCode::Char('a') if ctrl => self.state.home(),
            KeyCode::Char('e') if ctrl => self.state.end(),
            KeyCode::Char('u') if ctrl => self.state.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.state.kill_to_end(),
            KeyCode::Char('w') if ctrl => self.state.delete_word_back(),
            KeyCode::Char('b') if alt => self.state.move_word_left(),
            KeyCode::Char('f') if alt => self.state.move_word_right(),
            KeyCode::Char(ch) if !ctrl && !alt => {
                self.state.insert_char(ch);
                self.popup_dismissed = false;
                self.refresh_popup();
            }
            KeyCode::Backspace => {
                self.state.backspace();
                self.popup_dismissed = false;
                self.refresh_popup();
            }
            KeyCode::Delete => {
                self.state.delete_forward();
                self.popup_dismissed = false;
                self.refresh_popup();
            }
            KeyCode::Left => {
                if ctrl || alt {
                    self.state.move_word_left();
                } else {
                    self.state.move_left();
                }
                self.refresh_popup();
            }
            KeyCode::Right => {
                if ctrl || alt {
                    self.state.move_word_right();
                } else {
                    self.state.move_right();
                }
                self.refresh_popup();
            }
            KeyCode::Home => self.state.home(),
            KeyCode::End => self.state.end(),
            KeyCode::Up => {
                if let Some(popup) = self.popup.as_mut() {
                    popup.selected = popup.selected.saturating_sub(1);
                } else {
                    self.state.history_prev();
                }
            }
            KeyCode::Down => {
                if let Some(popup) = self.popup.as_mut() {
                    popup.selected = (popup.selected + 1).min(popup.items.len() - 1);
                } else {
                    self.state.history_next();
                }
            }
            KeyCode::Tab => {
                if self.popup.is_some() {
                    self.accept_completion();
                } else {
                    self.refresh_popup();
                    if let Some(popup) = &self.popup {
                        if popup.items.len() == 1 {
                            self.accept_completion();
                        }
                    }
                }
            }
            KeyCode::Esc => {
                if self.popup.is_some() {
                    self.popup = None;
                    self.popup_dismissed = true;
                } else {
                    self.state.clear();
                }
            }
            KeyCode::Enter => {
                if self.popup.is_some() {
                    self.accept_completion();
                } else if self.state.is_empty() && !allow_empty {
                    // Keep the prompt visible; ignore empty submissions.
                } else {
                    let line = self.state.text();
                    self.finish(prompt, true);
                    return Ok(Some(ReadOutcome::Line(line)));
                }
            }
            _ => {}
        }
        // Keep the popup in sync with cursor moves.
        self.refresh_popup();
        Ok(None)
    }

    /// Erase the live input area, optionally print the submitted line into
    /// scrollback, and reset for the next read.
    fn finish(&mut self, prompt: &str, echo: bool) {
        let mut out = io::stdout();
        // Cursor sits on the input row; the hint/popup rows are cleared below.
        let _ = queue!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown));
        if echo {
            let _ = write!(out, "{prompt}{}\r\n", self.state.text());
        }
        let _ = out.flush();
        self.popup = None;
    }

    fn draw(&mut self, prompt: &str, prompt_w: usize, hint_left: &str, status: &str) {
        let width = term::width() as usize;
        let (visible, cursor_col) = visible_window(&self.state, prompt_w, width);
        let line = format!("{prompt}{visible}");
        let hint = compose_hint(hint_left, status, width, self.style);

        let popup_lines = self.popup_lines(width);
        let mut out = io::stdout();
        let _ = queue!(
            out,
            MoveToColumn(0),
            Clear(ClearType::FromCursorDown),
            Print(if line.is_empty() { prompt } else { &line })
        );
        let _ = queue!(
            out,
            Print("\r\n"),
            Clear(ClearType::CurrentLine),
            Print(&hint)
        );
        for popup in &popup_lines {
            let _ = queue!(
                out,
                Print("\r\n"),
                Clear(ClearType::CurrentLine),
                Print(popup)
            );
        }
        let down = (1 + popup_lines.len()) as u16;
        if down > 0 {
            let _ = queue!(out, crossterm::cursor::MoveUp(down));
        }
        let _ = queue!(
            out,
            MoveToColumn(cursor_col.min(width.saturating_sub(1)) as u16)
        );
        let _ = out.flush();
    }

    fn popup_lines(&self, width: usize) -> Vec<String> {
        let Some(popup) = &self.popup else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let visible = 8usize.min(popup.items.len());
        let offset = popup.selected.saturating_sub(visible - 1);
        for (idx, item) in popup.items.iter().enumerate().skip(offset).take(visible) {
            let marker = if idx == popup.selected {
                self.style.accent("❯")
            } else {
                " ".to_string()
            };
            let name = match popup.kind {
                CompletionKind::Slash => format!("/{}", item.value),
                CompletionKind::File => format!("@{}", item.value),
            };
            let desc = if popup.kind == CompletionKind::Slash {
                format!("  {}", self.style.dim(&item.description))
            } else {
                String::new()
            };
            let text = format!("  {marker} {}", self.style.bold(&name));
            let plain_len = 4 + term::visible_width(&name);
            let room = width.saturating_sub(plain_len + 2);
            let desc = term::truncate_display(&term::strip_ansi(&desc), room);
            let line = if desc.is_empty() {
                text
            } else {
                format!("{text}  {}", self.style.dim(desc))
            };
            lines.push(term::truncate_display(&line, width.saturating_sub(1)));
        }
        lines
    }
}

/// Prompt + horizontally scrolled buffer, plus the cursor's display column.
fn visible_window(state: &EditorState, prompt_w: usize, width: usize) -> (String, usize) {
    let text = state.text();
    let chars: Vec<char> = text.chars().collect();
    let avail = width.saturating_sub(prompt_w + 1).max(8);

    let width_of = |c: char| UnicodeWidthChar::width(c).unwrap_or(0);
    let cursor_w: usize = chars[..state.cursor()].iter().map(|c| width_of(*c)).sum();
    let mut start = 0usize;
    let mut before = cursor_w;
    while before > avail.saturating_sub(1) && start < state.cursor() {
        before -= width_of(chars[start]);
        start += 1;
    }
    let mut end = start;
    let mut used = 0usize;
    while end < chars.len() {
        let w = width_of(chars[end]);
        if used + w > avail {
            break;
        }
        used += w;
        end += 1;
    }
    let visible: String = chars[start..end].iter().collect();
    (visible, prompt_w + before)
}

fn compose_hint(left: &str, right: &str, width: usize, style: Style) -> String {
    let right_plain = term::truncate_display(right, width);
    let right_w = UnicodeWidthStr::width(right_plain.as_str());
    if width <= right_w {
        return format!("{}\x1b[0m", style.muted(&right_plain));
    }
    // Always keep the status visible; shrink the hint to whatever room is left
    // so the row never wraps onto a second line.
    let room = width.saturating_sub(right_w + 1);
    let left_plain = term::truncate_display(left, room);
    let left_w = UnicodeWidthStr::width(left_plain.as_str());
    let gap = width.saturating_sub(left_w + right_w).max(1);
    format!(
        "{}{}{}\x1b[0m",
        style.dim(&left_plain),
        " ".repeat(gap),
        style.muted(&right_plain)
    )
}

fn list_files(root: &Path) -> Vec<String> {
    crate::agent::workspace::list_workspace_files(root, 4000).unwrap_or_default()
}

/// Strip the leading `>` prompt for narrow terminals.
pub fn prompt_label(style: Style, mode: &str, yolo: bool) -> String {
    let branch = if mode.is_empty() {
        String::new()
    } else {
        style.dim(format!("{mode} "))
    };
    let flash = if yolo {
        style.accent("⚡ ")
    } else {
        String::new()
    };
    format!("{branch}{flash}{} ", style.accent("❯"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_operations_respect_char_boundaries() {
        let mut state = EditorState::new();
        state.insert_str("héllo 世界");
        assert_eq!(state.text(), "héllo 世界");
        state.home();
        state.move_right();
        state.backspace(); // delete 'h' at index 1? cursor at 1 -> removes index 0
        assert_eq!(state.text(), "éllo 世界");
        state.end();
        state.kill_to_start();
        assert!(state.is_empty());
    }

    #[test]
    fn word_movement_and_kills() {
        let mut state = EditorState::new();
        state.insert_str("git status --short");
        state.kill_to_end();
        state.set_cursor(0);
        state.move_word_right();
        assert_eq!(state.cursor(), 3);
        state.delete_word_back();
        state.insert_str("cargo");
        assert_eq!(state.text(), "cargo status --short");
    }

    #[test]
    fn history_roundtrip_restores_draft() {
        let mut state = EditorState::new();
        state.record_history("first");
        state.record_history("second");
        state.insert_str("draft");
        state.history_prev();
        assert_eq!(state.text(), "second");
        state.history_prev();
        assert_eq!(state.text(), "first");
        state.history_next();
        state.history_next();
        assert_eq!(state.text(), "draft");
    }

    #[test]
    fn slash_completion_matches_and_ranks() {
        let all = filter_slash("");
        assert!(all.len() > 5);
        let model = filter_slash("mod");
        assert!(model.iter().any(|c| c.value == "model"));
        assert!(model.iter().any(|c| c.value == "models"));
        let yolo = filter_slash("yol");
        assert!(yolo.is_empty());
    }

    #[test]
    fn file_completion_prefers_prefix_matches() {
        let files = vec![
            "src/main.rs".to_string(),
            "src/agent/runner.rs".to_string(),
            "docs/README.md".to_string(),
        ];
        let hits = filter_files(&files, "src/");
        assert!(hits.len() >= 2);
        let hits = filter_files(&files, "runner");
        assert_eq!(hits[0].value, "src/agent/runner.rs");
    }

    #[test]
    fn completion_context_detects_slash_and_at_tokens() {
        let mut state = EditorState::new();
        state.insert_str("/mod");
        let ctx = state.completion_context().unwrap();
        assert_eq!(ctx.kind, CompletionKind::Slash);
        assert_eq!(ctx.prefix, "mod");

        state.clear();
        state.insert_str("please read @src/ma");
        let ctx = state.completion_context().unwrap();
        assert_eq!(ctx.kind, CompletionKind::File);
        assert_eq!(ctx.prefix, "src/ma");

        state.clear();
        state.insert_str("mail me at foo@bar");
        assert!(state.completion_context().is_none());

        state.clear();
        state.insert_str("/model ");
        assert!(state.completion_context().is_none());
    }

    #[test]
    fn applying_completion_replaces_the_token() {
        let mut state = EditorState::new();
        state.insert_str("/mod");
        let ctx = state.completion_context().unwrap();
        state.apply_completion(&ctx, "model");
        assert_eq!(state.text(), "/model ");
        assert!(state.cursor_at_end());
    }

    #[test]
    fn hint_row_never_wraps_the_terminal_width() {
        let style = Style::plain();
        let left = "? for shortcuts · Tab complete · / commands · @ files · ! shell";
        let right = "qwen2.5-coder:32b · Auto-Edit · ctx 43%";
        let wide = compose_hint(left, right, 80, style);
        assert_eq!(term::visible_width(&wide), 80);
        let narrow = compose_hint(left, right, 24, style);
        assert!(term::visible_width(&narrow) <= 24, "{narrow:?}");
    }
}
