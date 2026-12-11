//! ANSI styling, palette, and tool-output rendering for the terminal agent.
//!
//! The palette follows the desktop app's Indigo-Obsidian accent: violet for the
//! brand, cyan for secondary accents, and muted gray for chrome. 24-bit color is
//! used when the terminal advertises it, with 16-color fallbacks otherwise.

use std::io::IsTerminal;

use serde_json::Value;

pub const ACCENT: (u8, u8, u8) = (139, 92, 246);
pub const ACCENT2: (u8, u8, u8) = (34, 211, 238);
pub const SUCCESS: (u8, u8, u8) = (52, 211, 153);
pub const WARN: (u8, u8, u8) = (251, 191, 36);
pub const ERROR: (u8, u8, u8) = (248, 113, 113);
pub const MUTED: (u8, u8, u8) = (107, 114, 128);

/// ANSI palette; disabled automatically for pipes, `NO_COLOR`, or `TERM=dumb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    color: bool,
    truecolor: bool,
}

impl Style {
    pub fn detect() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let dumb_term = std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false);
        let color = std::io::stdout().is_terminal() && !no_color && !dumb_term;
        let colorterm = std::env::var("COLORTERM")
            .map(|v| {
                let v = v.to_ascii_lowercase();
                v.contains("truecolor") || v.contains("24bit")
            })
            .unwrap_or(false);
        let term_24 = std::env::var("TERM")
            .map(|v| v.contains("truecolor") || v.contains("direct"))
            .unwrap_or(false);
        Self {
            color,
            truecolor: color && (colorterm || term_24),
        }
    }

    pub fn plain() -> Self {
        Self {
            color: false,
            truecolor: false,
        }
    }

    pub fn enabled(self) -> bool {
        self.color
    }

    pub fn truecolor(self) -> bool {
        self.truecolor
    }

    fn wrap(self, code: &str, text: impl AsRef<str>) -> String {
        if self.color {
            format!("\x1b[{code}m{}\x1b[0m", text.as_ref())
        } else {
            text.as_ref().to_string()
        }
    }

    /// 24-bit foreground when supported, otherwise a 16-color fallback.
    fn paint(self, rgb: (u8, u8, u8), fallback: &str, text: impl AsRef<str>) -> String {
        let code = if self.truecolor {
            format!("38;2;{};{};{}", rgb.0, rgb.1, rgb.2)
        } else {
            fallback.to_string()
        };
        self.wrap(&code, text)
    }

    pub fn bold(self, text: impl AsRef<str>) -> String {
        self.wrap("1", text)
    }

    pub fn dim(self, text: impl AsRef<str>) -> String {
        self.wrap("2", text)
    }

    pub fn red(self, text: impl AsRef<str>) -> String {
        self.wrap("31", text)
    }

    pub fn yellow(self, text: impl AsRef<str>) -> String {
        self.wrap("33", text)
    }

    pub fn accent(self, text: impl AsRef<str>) -> String {
        self.paint(ACCENT, "35", text)
    }

    pub fn accent2(self, text: impl AsRef<str>) -> String {
        self.paint(ACCENT2, "36", text)
    }

    pub fn success(self, text: impl AsRef<str>) -> String {
        self.paint(SUCCESS, "32", text)
    }

    pub fn warn(self, text: impl AsRef<str>) -> String {
        self.paint(WARN, "33", text)
    }

    pub fn error(self, text: impl AsRef<str>) -> String {
        self.paint(ERROR, "31", text)
    }

    pub fn muted(self, text: impl AsRef<str>) -> String {
        self.paint(MUTED, "90", text)
    }

    /// Horizontal violet→cyan gradient across the whole string.
    pub fn gradient(self, text: impl AsRef<str>) -> String {
        self.gradient_between(text, ACCENT, ACCENT2)
    }

    pub fn gradient_between(
        self,
        text: impl AsRef<str>,
        from: (u8, u8, u8),
        to: (u8, u8, u8),
    ) -> String {
        let text = text.as_ref();
        if !self.color {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        if chars.len() < 2 {
            return self.paint(from, "35", text);
        }
        let last = (chars.len() - 1) as f32;
        let mut out = String::with_capacity(text.len() * 2);
        for (idx, ch) in chars.iter().enumerate() {
            if self.truecolor {
                let t = idx as f32 / last;
                let r = lerp(from.0, to.0, t);
                let g = lerp(from.1, to.1, t);
                let b = lerp(from.2, to.2, t);
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m{ch}"));
            } else {
                out.push_str(&self.accent(ch.to_string()));
            }
        }
        out.push_str("\x1b[0m");
        out
    }
}

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// qwen-style tool card label: `Read(src/main.rs)`, `Bash(cargo test)`.
pub fn tool_card_label(tool: &str, args: &Value) -> String {
    let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
    match tool {
        "read_file" => format!("Read({path})"),
        "write_file" => format!("Write({path})"),
        "edit_file" => format!("Edit({path})"),
        "list_dir" => format!("List({path})"),
        "execute" => {
            let cmd = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("<empty>");
            format!("Bash({})", first_line(cmd, 80))
        }
        other => {
            let compact = args.to_string();
            if compact == "{}" || compact.is_empty() {
                other.to_string()
            } else {
                format!("{other}({})", truncate_chars(&compact, 60))
            }
        }
    }
}

/// Multi-line detail shown in the approval prompt.
pub fn approval_detail(tool: &str, args: &Value, max_chars: usize) -> String {
    let raw = match tool {
        "execute" => args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("<empty command>")
            .to_string(),
        "write_file" | "edit_file" | "read_file" | "list_dir" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
            if tool == "write_file" {
                let bytes = args
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::len)
                    .unwrap_or(0);
                format!("{path}  ({bytes} bytes)")
            } else {
                path.to_string()
            }
        }
        _ => args.to_string(),
    };
    truncate_chars(&raw.replace('\n', " ↵ "), max_chars)
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// First line of a multi-line result, for compact step rendering.
pub fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    truncate_chars(line, max_chars)
}
