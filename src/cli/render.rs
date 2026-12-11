//! qwen-code style rendering: gradient banner, streaming Markdown, tool cards,
//! spinner, and the status footer.
//!
//! Rendering is line-oriented (tokens are buffered until a newline) which keeps
//! output stable in scrollback and readable when piped.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::term;
use super::ui::{self, Style};

/// Data shown once at startup.
pub struct Banner<'a> {
    pub version: &'a str,
    pub model: &'a str,
    pub backend: &'a str,
    pub workspace: &'a str,
    pub mode: &'a str,
    pub approval: &'a str,
    pub session: &'a str,
    pub skill_count: usize,
}

/// Print the startup banner with brand wordmark, session metadata, and tips.
pub fn print_banner(style: Style, info: &Banner<'_>) {
    let width = term::width() as usize;
    term::println("");
    let rule = "▰".repeat(6);
    let brand = format!(
        "  {}  {}  {}",
        style.gradient(&rule),
        style.bold(style.gradient("AI STUDIO")),
        style.gradient(&rule)
    );
    if width >= 30 {
        term::println(&brand);
    } else {
        term::println(&format!("  {}", style.bold(style.gradient("AI STUDIO"))));
    }
    term::println(&term::truncate_display(
        &format!(
            "  {}",
            style.muted("terminal coding agent · local-first · zero telemetry")
        ),
        width,
    ));
    term::println("");

    let rows = [
        ("model", info.model.to_string()),
        ("backend", info.backend.to_string()),
        ("mode", format!("{} · {}", info.mode, info.approval)),
        ("workspace", info.workspace.to_string()),
        (
            "session",
            format!("{} · {} skills", info.session, info.skill_count),
        ),
        ("version", info.version.to_string()),
    ];
    let label_w = 9usize;
    let value_w = width.saturating_sub(2 + label_w + 2).max(4);
    for (label, value) in rows {
        term::println(&format!(
            "  {}  {}",
            style.muted(format!("{label:<label_w$}")),
            term::truncate_display(&value, value_w)
        ));
    }
    term::println("");

    let tips = [
        "Type a task, or @path/to/file to attach workspace context",
        "/help commands · Tab complete · ↑/↓ history · Esc interrupt",
        "!command runs a shell command · Ctrl+C twice to exit",
    ];
    let mut body: Vec<String> = Vec::new();
    for (idx, tip) in tips.iter().enumerate() {
        body.push(format!(
            "{} {}",
            style.accent(format!("{}.", idx + 1)),
            style.dim(*tip)
        ));
    }
    for line in frame("Tips for getting started", &body, style, width) {
        term::println(&line);
    }
    term::println("");
}

/// Rounded box around `body`; widths are computed from visible text.
pub fn frame(title: &str, body: &[String], style: Style, max_width: usize) -> Vec<String> {
    let inner_w = body
        .iter()
        .map(|line| term::visible_width(line))
        .chain(std::iter::once(term::visible_width(title) + 4))
        .max()
        .unwrap_or(12)
        .min(max_width.saturating_sub(6).max(12));
    let title_plain = term::truncate_display(title, inner_w.saturating_sub(4));
    let title_w = term::visible_width(&title_plain);
    let head_fill = inner_w.saturating_sub(title_w + 1);
    let mut lines = Vec::with_capacity(body.len() + 2);
    lines.push(format!(
        "  {} {}{}{}",
        style.accent("╭─"),
        style.accent(&title_plain),
        style.dim(format!(" {}", "─".repeat(head_fill))),
        style.dim("╮")
    ));
    for line in body {
        let clipped = term::truncate_display(line, inner_w);
        let pad = " ".repeat(inner_w.saturating_sub(term::visible_width(&clipped)));
        lines.push(format!(
            "  {} {}{} {}",
            style.dim("│"),
            clipped,
            pad,
            style.dim("│")
        ));
    }
    lines.push(format!(
        "  {}{}",
        style.dim("╰"),
        style.dim(format!("{}╯", "─".repeat(inner_w + 2)))
    ));
    lines
}

/// Tool call start card: `● Read(src/main.rs)   step 2`.
pub fn tool_start(style: Style, step: usize, tool: &str, args: &Value) {
    let line = format!(
        "{} {} {}",
        style.accent("●"),
        style.bold(ui::tool_card_label(tool, args)),
        style.muted(format!("step {step}"))
    );
    term::println(&term::truncate_display(&line, term::width() as usize));
}

/// Tool result card: `└ first line` plus a bounded preview.
pub fn tool_result(style: Style, result: &str) {
    let width = term::width() as usize;
    let is_error = result.trim_start().starts_with("[tool error]");
    let total = result.lines().count();
    let mut lines = result.lines();
    let first = lines.next().unwrap_or("(no output)");
    let head = if is_error {
        style.error("└ error")
    } else {
        style.dim("└")
    };
    let head_line = format!(
        "  {head} {}",
        if is_error {
            style.error(ui::first_line(first, 160))
        } else {
            style.dim(ui::first_line(first, 160))
        }
    );
    term::println(&term::truncate_display(&head_line, width));
    let rest: Vec<&str> = lines.take(5).collect();
    for line in &rest {
        let painted = diff_line(style, line);
        term::println(&format!(
            "    {}",
            term::truncate_display(&painted, width.saturating_sub(4))
        ));
    }
    if total > 6 {
        term::println(&format!(
            "    {}",
            style.muted(format!("… (+{} lines)", total - 6))
        ));
    }
    term::println("");
}

/// Color `+`/`-` diff-like lines, otherwise dim output.
fn diff_line(style: Style, line: &str) -> String {
    let trimmed = line.trim_start();
    if trimmed.starts_with('+') && !trimmed.starts_with("+++") {
        style.success(line)
    } else if trimmed.starts_with('-') && !trimmed.starts_with("---") {
        style.error(line)
    } else {
        style.dim(line)
    }
}

pub fn notice(style: Style, text: &str) {
    let line = format!("{} {}", style.warn("!"), style.warn(text));
    term::println(&term::truncate_display(&line, term::width() as usize));
}

pub fn error(style: Style, text: &str) {
    let line = format!("{} {}", style.error("✖"), style.error(text));
    term::println(&term::truncate_display(&line, term::width() as usize));
}

pub fn success(style: Style, text: &str) {
    let line = format!("{} {}", style.success("✓"), style.success(text));
    term::println(&term::truncate_display(&line, term::width() as usize));
}

pub fn info(style: Style, text: &str) {
    let line = format!("{} {}", style.accent2("·"), style.dim(text));
    term::println(&term::truncate_display(&line, term::width() as usize));
}

/// `✓ done · 12.3 s · 1.2k tokens · 3 steps`
pub fn turn_summary(style: Style, elapsed: Duration, tokens: usize, steps: usize) {
    let line = format!(
        "{} {}",
        style.success("✓"),
        style.muted(format!(
            "done · {:.1}s · {} tokens · {} step{}",
            elapsed.as_secs_f64(),
            human_tokens(tokens),
            steps,
            if steps == 1 { "" } else { "s" }
        ))
    );
    term::println(&term::truncate_display(&line, term::width() as usize));
}

pub fn human_tokens(tokens: usize) -> String {
    if tokens >= 10_000 {
        format!("{:.1}k", tokens as f64 / 1000.0)
    } else {
        tokens.to_string()
    }
}

/// Remaining-context percentage for the footer (None when unlimited).
pub fn context_percent(tokens: usize, budget: usize) -> Option<u8> {
    if budget == 0 {
        return None;
    }
    let used = (tokens * 100 / budget).min(100) as u8;
    Some(100u8.saturating_sub(used))
}

// ---------------------------------------------------------------------------
// Streaming Markdown
// ---------------------------------------------------------------------------

/// Line-buffered Markdown printer with fenced-code awareness.
pub struct Markdown {
    style: Style,
    code_lang: Option<String>,
    line: String,
    wrote_anything: bool,
}

impl Markdown {
    pub fn new(style: Style) -> Self {
        Self {
            style,
            code_lang: None,
            line: String::new(),
            wrote_anything: false,
        }
    }

    pub fn wrote_anything(&self) -> bool {
        self.wrote_anything
    }

    pub fn push(&mut self, delta: &str) {
        for ch in delta.chars() {
            if ch == '\n' {
                self.flush_line();
            } else if ch == '\r' {
                // CRLF: ignore, the following LF flushes.
            } else {
                self.line.push(ch);
            }
        }
    }

    /// Flush any partial line and close an unterminated code fence.
    pub fn finish(&mut self) {
        if !self.line.is_empty() {
            self.flush_line();
        }
        if self.code_lang.take().is_some() {
            term::println(&format!("  {}", self.style.dim("╰────────────────────")));
        }
    }

    fn flush_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        self.wrote_anything = true;
        if self.code_lang.is_some() {
            if line.trim_start().starts_with("```") {
                self.code_lang = None;
                term::println(&format!("  {}", self.style.dim("╰────────────────────")));
            } else {
                term::println(&format!(
                    "  {} {}",
                    self.style.dim("│"),
                    self.code_line(&line)
                ));
            }
            return;
        }
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let lang = rest.trim().to_string();
            term::println(&format!(
                "  {} {}",
                self.style.dim("╭─"),
                self.style.muted(if lang.is_empty() {
                    "code".to_string()
                } else {
                    lang.clone()
                })
            ));
            self.code_lang = Some(lang);
            return;
        }
        term::println(&markdown_line(self.style, &line));
    }

    fn code_line(&self, line: &str) -> String {
        // Keep code readable: comments muted, everything else in a soft cyan.
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('#') && !trimmed.starts_with("#!") {
            self.style.muted(line)
        } else {
            self.style.accent2(line)
        }
    }
}

/// Render one Markdown line with light inline styling.
pub fn markdown_line(style: Style, line: &str) -> String {
    if line.trim().is_empty() {
        return String::new();
    }
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    if trimmed.starts_with('#') {
        let heading = trimmed.trim_start_matches('#').trim_start();
        return format!("  {}{}", style.accent("§ "), style.bold(heading));
    }
    if trimmed == "---" || trimmed == "***" {
        return format!("  {}", style.dim("────────────────────────────"));
    }
    if let Some(quote) = trimmed.strip_prefix('>') {
        return format!("  {} {}", style.accent("│"), style.dim(quote.trim_start()));
    }
    let (bullet, body) = if let Some(rest) = trimmed.strip_prefix("- ") {
        (Some("•"), rest)
    } else if let Some(rest) = trimmed.strip_prefix("* ") {
        (Some("•"), rest)
    } else {
        (None, trimmed)
    };
    if let Some(mark) = bullet {
        return format!("  {}{} {}", indent, style.accent(mark), inline(style, body));
    }
    // Numbered list: keep the marker, style it.
    let numbered = trimmed
        .split_once('.')
        .filter(|(num, _)| !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()));
    if let Some((num, rest)) = numbered {
        return format!(
            "  {}{} {}",
            indent,
            style.accent(format!("{num}.")),
            inline(style, rest.trim_start())
        );
    }
    format!("  {}{}", indent, inline(style, trimmed))
}

/// Inline `**bold**` and `` `code` `` styling (markers removed).
fn inline(style: Style, text: &str) -> String {
    let mut out = String::new();
    let mut bold = false;
    let mut code = false;
    let mut buf = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if bold {
                    out.push_str(&style.bold(&buf));
                } else {
                    out.push_str(&buf);
                }
                buf.clear();
                bold = !bold;
            }
            '`' => {
                if code {
                    out.push_str(&style.accent2(&buf));
                } else {
                    out.push_str(&buf);
                }
                buf.clear();
                code = !code;
            }
            _ => buf.push(ch),
        }
    }
    if bold {
        out.push_str(&style.bold(&buf));
    } else if code {
        out.push_str(&style.accent2(&buf));
    } else {
        out.push_str(&buf);
    }
    out
}

// ---------------------------------------------------------------------------
// Spinner
// ---------------------------------------------------------------------------

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Animated "thinking" row pinned below streamed output.
pub struct Spinner {
    style: Style,
    started: Instant,
    frame: usize,
    tokens: usize,
    visible: bool,
}

impl Spinner {
    pub fn new(style: Style) -> Self {
        Self {
            style,
            started: Instant::now(),
            frame: 0,
            tokens: 0,
            visible: false,
        }
    }

    pub fn reset(&mut self) {
        self.started = Instant::now();
        self.frame = 0;
        self.tokens = 0;
        self.clear();
    }

    pub fn add_tokens(&mut self, count: usize) {
        self.tokens += count;
    }

    pub fn clear(&mut self) {
        if self.visible {
            term::clear_line();
            self.visible = false;
        }
    }

    /// Redraw the spinner row; call at ~10 Hz while waiting for events.
    pub fn tick(&mut self) {
        if !self.style.enabled() {
            return;
        }
        self.frame = (self.frame + 1) % FRAMES.len();
        let elapsed = self.started.elapsed().as_secs_f64();
        let text = format!(
            "  {} {}  {} · {} tokens · {}",
            self.style.accent(FRAMES[self.frame]),
            self.style.bold("Thinking"),
            self.style.muted(format!("{elapsed:.1}s")),
            self.style.muted(human_tokens(self.tokens)),
            self.style.dim("esc to interrupt")
        );
        term::replace_line(&term::truncate_display(&text, term::width() as usize));
        self.visible = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_percent_handles_unlimited_and_full() {
        assert_eq!(context_percent(100, 200), Some(50));
        assert_eq!(context_percent(0, 0), None);
        assert_eq!(context_percent(500, 200), Some(0));
    }

    #[test]
    fn markdown_plain_rendering_strips_inline_markers() {
        let style = Style::plain();
        assert_eq!(markdown_line(style, "# Title"), "  § Title");
        assert_eq!(
            markdown_line(style, "- `code` and **bold**"),
            "  • code and bold"
        );
        assert_eq!(markdown_line(style, "> quoted"), "  │ quoted");
        assert!(markdown_line(style, "").is_empty());
    }

    #[test]
    fn token_counts_are_humanized() {
        assert_eq!(human_tokens(42), "42");
        assert_eq!(human_tokens(12_345), "12.3k");
    }

    #[test]
    fn frame_lines_share_one_width_and_fit_the_terminal() {
        let style = Style::plain();
        let body = vec![
            "1. short".to_string(),
            "2. a much longer body line that must be clipped to fit the frame".to_string(),
        ];
        let lines = frame("Tips", &body, style, 40);
        let widths: Vec<usize> = lines.iter().map(|l| term::visible_width(l)).collect();
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "ragged frame: {widths:?}"
        );
        assert!(widths[0] <= 40, "frame too wide: {widths:?}");
        assert!(lines[0].contains('╮') && lines[0].contains("Tips"));
        assert!(lines.last().unwrap().contains('╯'));
    }

    #[test]
    fn markdown_numbered_lists_keep_their_marker() {
        let style = Style::plain();
        assert_eq!(markdown_line(style, "1. first"), "  1. first");
        assert_eq!(markdown_line(style, "12. **bold**"), "  12. bold");
    }
}
