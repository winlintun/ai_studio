use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasSlide {
    pub index: usize,
    pub title: String,
    pub body: String,
}

/// Split Markdown into presentation slides using `---` separators.
pub fn parse_slides(markdown: &str) -> Vec<CanvasSlide> {
    markdown
        .split("\n---\n")
        .enumerate()
        .map(|(i, raw)| {
            let trimmed = raw.trim();
            let title = trimmed
                .lines()
                .find(|l| l.starts_with('#'))
                .map(|l| l.trim_start_matches('#').trim().to_string())
                .unwrap_or_else(|| format!("Slide {}", i + 1));
            CanvasSlide {
                index: i + 1,
                title,
                body: trimmed.to_string(),
            }
        })
        .collect()
}

pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Export Markdown slides into a self-contained, XSS-escaped static HTML deck.
pub fn export_static_html(title: &str, markdown: &str) -> String {
    let slides = parse_slides(markdown);
    let safe_title = escape_html(title);
    let mut sections = String::new();
    for s in slides {
        sections.push_str(&format!(
            "<section class=\"slide\"><h2>{}</h2><pre>{}</pre></section>\n",
            escape_html(&s.title),
            escape_html(&s.body)
        ));
    }
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>{safe_title}</title>\n\
         <style>body{{background:#0b0f1a;color:#e5e7eb;font-family:system-ui,sans-serif;max-width:900px;margin:2rem auto;padding:0 1rem}}\
         .slide{{background:#111827;border:1px solid #26324d;border-radius:12px;padding:1.5rem;margin-bottom:1.5rem}}\
         pre{{white-space:pre-wrap;font-family:ui-monospace,monospace;line-height:1.5}}</style>\n\
         </head><body><h1>{safe_title}</h1>\n{sections}</body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_parses_slides_and_escapes_xss() {
        let md = "# Intro\nHello <script>alert(1)</script>\n---\n# Architecture\nRust + Tauri";
        let slides = parse_slides(md);
        assert_eq!(slides.len(), 2);
        let html = export_static_html("Deck", md);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
    }
}
