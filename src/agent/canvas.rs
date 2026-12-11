//! Self-hosted Web Fetch, Linux Computer-Use Helpers & Output Canvas / Sites / Slides (v0.9).
//!
//! Conceptually inspired by Qoder (`browser`, `computer-use`, `canvas`, `sites`, `presentations`)
//! and Hirara's zero-API-key self-hosted agent toolkit philosophy — implemented cleanly in Rust
//! for Linux with bounded reads, HTML escaping, and explicit user approval.

use std::path::{Path, PathBuf};

/// Fetched web page snapshot (bounded readable text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPageSnapshot {
    pub url: String,
    pub title: Option<String>,
    pub text: String,
}

/// Structured Markdown block rendered by the in-app Canvas preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasBlock {
    Heading { level: u8, text: String },
    Bullet(String),
    CodeBlock { lang: String, code: String },
    Paragraph(String),
}

/// One slide in a Markdown presentation deck (`---` separated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slide {
    pub title: String,
    pub blocks: Vec<CanvasBlock>,
}

/// Detected Linux desktop session & automation binaries (`computer-use`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxDesktopCapabilities {
    pub session: String,
    pub has_grim: bool,
    pub has_scrot: bool,
    pub has_xdotool: bool,
    pub has_ydotool: bool,
    pub has_chromium: bool,
    pub has_firefox: bool,
}

impl LinuxDesktopCapabilities {
    /// Inspect `WAYLAND_DISPLAY`/`DISPLAY` and `PATH` for Linux desktop tools.
    pub fn detect() -> Self {
        let session = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "wayland".to_string()
        } else if std::env::var_os("DISPLAY").is_some() {
            "x11".to_string()
        } else {
            "headless".to_string()
        };
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
        let has = |bin: &str| dirs.iter().any(|d| d.join(bin).is_file());
        Self {
            session,
            has_grim: has("grim"),
            has_scrot: has("scrot"),
            has_xdotool: has("xdotool"),
            has_ydotool: has("ydotool"),
            has_chromium: has("chromium") || has("chromium-browser") || has("google-chrome"),
            has_firefox: has("firefox"),
        }
    }
}

/// Build a Linux screenshot command for explicit user-approved capture.
pub fn build_screenshot_command(
    caps: &LinuxDesktopCapabilities,
    output_path: &Path,
) -> Result<(String, Vec<String>), String> {
    let out = output_path.to_string_lossy().into_owned();
    if caps.session == "wayland" && caps.has_grim {
        return Ok(("grim".into(), vec![out]));
    }
    if caps.session == "x11" && caps.has_scrot {
        return Ok(("scrot".into(), vec![out]));
    }
    if caps.has_grim {
        return Ok(("grim".into(), vec![out]));
    }
    if caps.has_scrot {
        return Ok(("scrot".into(), vec![out]));
    }
    Err(
        "no Linux screenshot tool found on PATH (install `grim` for Wayland or `scrot` for X11)"
            .into(),
    )
}

/// Extract `<title>` and readable plain text from an HTML document, stripping
/// `<script>` and `<style>` blocks and decoding basic entities.
pub fn html_to_readable_text(html: &str) -> (Option<String>, String) {
    let title = extract_between_case_insensitive(html, "<title", "</title>")
        .and_then(|inner| inner.split_once('>').map(|(_, rest)| rest))
        .map(|s| decode_entities(s.trim()))
        .filter(|s| !s.is_empty());

    let stripped = strip_tag_block(html, "script");
    let stripped = strip_tag_block(&stripped, "style");

    let mut plain = String::with_capacity(stripped.len() / 2);
    let mut in_tag = false;
    for ch in stripped.chars() {
        match ch {
            '<' => {
                in_tag = true;
                plain.push(' ');
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => plain.push(ch),
            _ => {}
        }
    }

    let decoded = decode_entities(&plain);
    let collapsed = decoded
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (title, collapsed)
}

fn extract_between_case_insensitive<'a>(
    src: &'a str,
    start_pat: &str,
    end_pat: &str,
) -> Option<&'a str> {
    let lower = src.to_ascii_lowercase();
    let start = lower.find(start_pat)?;
    let rest_lower = &lower[start..];
    let end_rel = rest_lower.find(end_pat)?;
    Some(&src[start..start + end_rel])
}

fn strip_tag_block(src: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(src.len());
    let mut remaining = src;
    loop {
        let lower = remaining.to_ascii_lowercase();
        let Some(start) = lower.find(&open) else {
            out.push_str(remaining);
            break;
        };
        out.push_str(&remaining[..start]);
        let after_open = &remaining[start..];
        let after_lower = &lower[start..];
        if let Some(end_rel) = after_lower.find(&close) {
            remaining = &after_open[end_rel + close.len()..];
        } else {
            break;
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Self-hosted web page fetcher (no third-party API key; bounded bytes; `http`/`https` only).
pub async fn fetch_webpage_text(url: &str, max_bytes: usize) -> Result<WebPageSnapshot, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!(
            "only http:// and https:// URLs are supported: {trimmed}"
        ));
    }
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("ai-studio-agent/0.9 (local-linux)")
        .build()
        .map_err(|e| format!("http client error: {e}"))?;

    let mut resp = client
        .get(trimmed)
        .send()
        .await
        .map_err(|e| format!("fetch failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status} for {trimmed}"));
    }

    let cap = max_bytes.max(1024);
    let mut raw = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("read error: {e}"))? {
        let room = cap.saturating_sub(raw.len());
        if room == 0 {
            break;
        }
        let take = chunk.len().min(room);
        raw.extend_from_slice(&chunk[..take]);
        if raw.len() >= cap {
            break;
        }
    }
    let body = String::from_utf8_lossy(&raw).into_owned();
    let (title, text) = html_to_readable_text(&body);
    Ok(WebPageSnapshot {
        url: trimmed.to_string(),
        title,
        text,
    })
}

/// Parse Markdown into structured [`CanvasBlock`] items for clean native rendering.
pub fn parse_markdown_blocks(markdown: &str) -> Vec<CanvasBlock> {
    let mut blocks = Vec::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();

    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            if in_code {
                blocks.push(CanvasBlock::CodeBlock {
                    lang: std::mem::take(&mut code_lang),
                    code: code_buf.trim_end().to_string(),
                });
                code_buf.clear();
                in_code = false;
            } else {
                in_code = true;
                code_lang = fence.trim().to_string();
            }
            continue;
        }
        if in_code {
            code_buf.push_str(line);
            code_buf.push('\n');
            continue;
        }
        if trimmed.is_empty() || trimmed == "---" {
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            blocks.push(CanvasBlock::Heading {
                level: 3,
                text: h.trim().to_string(),
            });
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            blocks.push(CanvasBlock::Heading {
                level: 2,
                text: h.trim().to_string(),
            });
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            blocks.push(CanvasBlock::Heading {
                level: 1,
                text: h.trim().to_string(),
            });
        } else if let Some(b) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(CanvasBlock::Bullet(b.trim().to_string()));
        } else {
            blocks.push(CanvasBlock::Paragraph(trimmed.to_string()));
        }
    }
    if in_code && !code_buf.is_empty() {
        blocks.push(CanvasBlock::CodeBlock {
            lang: code_lang,
            code: code_buf.trim_end().to_string(),
        });
    }
    blocks
}

/// Split a Markdown presentation deck on `---` rules into slides (`presentations`).
/// Fence-aware: `---` lines inside triple-backtick code blocks do not split slides (R5-B3).
pub fn parse_slides(markdown: &str) -> Vec<Slide> {
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            cur.push_str(line);
            cur.push('\n');
            continue;
        }
        if !in_fence && trimmed == "---" {
            chunks.push(std::mem::take(&mut cur));
            continue;
        }
        cur.push_str(line);
        cur.push('\n');
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }

    let mut slides = Vec::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        let blocks = parse_markdown_blocks(chunk);
        if blocks.is_empty() {
            continue;
        }
        let title = blocks
            .iter()
            .find_map(|b| match b {
                CanvasBlock::Heading { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_else(|| format!("Slide {}", idx + 1));
        slides.push(Slide { title, blocks });
    }
    slides
}

/// Render Markdown content into a self-contained, XSS-escaped static HTML5 page (`sites`).
/// Groups consecutive bullet items inside `<ul>...</ul>` (R5-B4).
pub fn export_static_site_html(title: &str, markdown: &str) -> String {
    let safe_title = escape_html(title.trim());
    let blocks = parse_markdown_blocks(markdown);
    let mut body = String::new();
    let mut in_list = false;
    for b in blocks {
        if !matches!(b, CanvasBlock::Bullet(_)) && in_list {
            body.push_str("</ul>\n");
            in_list = false;
        }
        match b {
            CanvasBlock::Heading { level, text } => {
                let tag = match level {
                    1 => "h1",
                    2 => "h2",
                    _ => "h3",
                };
                body.push_str(&format!("<{tag}>{}</{tag}>\n", escape_html(&text)));
            }
            CanvasBlock::Bullet(text) => {
                if !in_list {
                    body.push_str("<ul>\n");
                    in_list = true;
                }
                body.push_str(&format!("<li>{}</li>\n", escape_html(&text)));
            }
            CanvasBlock::CodeBlock { lang, code } => {
                body.push_str(&format!(
                    "<pre><code class=\"lang-{}\">{}</code></pre>\n",
                    escape_html(&lang),
                    escape_html(&code)
                ));
            }
            CanvasBlock::Paragraph(text) => {
                body.push_str(&format!("<p>{}</p>\n", escape_html(&text)));
            }
        }
    }
    if in_list {
        body.push_str("</ul>\n");
    }
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>{safe_title}</title>\n\
         <style>body{{font-family:system-ui,sans-serif;max-width:820px;margin:2rem auto;padding:0 1rem;background:#0f172a;color:#e2e8f0;line-height:1.6}}pre{{background:#1e293b;padding:1rem;border-radius:8px;overflow:auto}}</style>\n\
         </head>\n<body>\n{body}</body>\n</html>\n"
    )
}

/// Save static site HTML to `<workspace>/.ai-studio/site/index.html` (symlink-safe, R5-S1).
pub fn save_static_site(root: &Path, title: &str, markdown: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let dir = super::knowledge::ensure_studio_dir(root, &["site"])?;
    let path = dir.join("index.html");
    let html = export_static_site_html(title, markdown);
    let mut f = super::knowledge::open_studio_write(&path, false)?;
    f.write_all(html.as_bytes())?;
    Ok(path)
}
