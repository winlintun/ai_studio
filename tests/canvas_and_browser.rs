use std::path::Path;

use ai_studio_agent::agent::canvas::{
    build_screenshot_command, export_static_site_html, fetch_webpage_text, html_to_readable_text,
    parse_markdown_blocks, parse_slides, CanvasBlock, LinuxDesktopCapabilities,
};
use axum::{routing::get, Router};

#[test]
fn html_to_readable_text_extracts_title_and_strips_scripts() {
    let html = r#"<!doctype html>
<html>
  <head>
    <title>Demo &amp; Docs</title>
    <style>body { color: red; }</style>
  </head>
  <body>
    <h1>Hello World</h1>
    <script>alert("xss")</script>
    <p>Local-first &lt;agent&gt; toolkit.</p>
  </body>
</html>"#;
    let (title, body) = html_to_readable_text(html);
    assert_eq!(title.as_deref(), Some("Demo & Docs"));
    assert!(body.contains("Hello World"));
    assert!(body.contains("Local-first <agent> toolkit."));
    assert!(!body.contains("alert"));
    assert!(!body.contains("color: red"));
}

#[tokio::test]
async fn fetch_webpage_text_reads_mock_http_and_rejects_bad_schemes() {
    let err = fetch_webpage_text("file:///etc/passwd", 4096)
        .await
        .unwrap_err();
    assert!(err.contains("http"), "expected scheme error, got: {err}");

    let app = Router::new().route(
        "/doc",
        get(|| async {
            "<html><head><title>Local Mock</title></head><body><p>Ready</p></body></html>"
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let snap = fetch_webpage_text(&format!("http://{addr}/doc"), 4096)
        .await
        .unwrap();
    assert_eq!(snap.title.as_deref(), Some("Local Mock"));
    assert!(snap.text.contains("Ready"));
    srv.abort();
}

#[test]
fn parse_slides_and_export_static_site_escapes_html() {
    let deck = "# Slide One\n- Point A\n\n---\n\n# Slide Two\n```rust\nfn main() {}\n```\n";
    let slides = parse_slides(deck);
    assert_eq!(slides.len(), 2);
    assert_eq!(slides[0].title, "Slide One");
    assert_eq!(slides[1].title, "Slide Two");

    let blocks = parse_markdown_blocks(deck);
    assert!(blocks
        .iter()
        .any(|b| matches!(b, CanvasBlock::Heading { level: 1, .. })));
    assert!(blocks
        .iter()
        .any(|b| matches!(b, CanvasBlock::CodeBlock { .. })));

    let html = export_static_site_html("My <Site>", "Use `a < b` & enjoy.");
    assert!(html.contains("<title>My &lt;Site&gt;</title>"));
    assert!(html.contains("a &lt; b"));
    assert!(!html.contains("<Site>"));
}

#[test]
fn linux_screenshot_command_picks_wayland_or_x11_tool() {
    let out = Path::new("/tmp/screen.png");

    let wayland = LinuxDesktopCapabilities {
        session: "wayland".into(),
        has_grim: true,
        has_scrot: false,
        ..LinuxDesktopCapabilities::default()
    };
    let (prog, args) = build_screenshot_command(&wayland, out).unwrap();
    assert_eq!(prog, "grim");
    assert_eq!(args, vec!["/tmp/screen.png"]);

    let x11 = LinuxDesktopCapabilities {
        session: "x11".into(),
        has_grim: false,
        has_scrot: true,
        ..LinuxDesktopCapabilities::default()
    };
    let (prog, args) = build_screenshot_command(&x11, out).unwrap();
    assert_eq!(prog, "scrot");
    assert_eq!(args, vec!["/tmp/screen.png"]);

    let none = LinuxDesktopCapabilities::default();
    assert!(build_screenshot_command(&none, out).is_err());
}

#[test]
fn parse_slides_ignores_hr_inside_code_fence_and_site_wraps_ul() {
    // R5-B3: `---` inside a fenced code block must not split slides.
    let deck = "# Intro\n```yaml\n---\nkey: value\n---\n```\n\n---\n\n# Second\n- A\n- B\n";
    let slides = parse_slides(deck);
    assert_eq!(slides.len(), 2, "got slides: {slides:?}");
    assert_eq!(slides[0].title, "Intro");
    assert_eq!(slides[1].title, "Second");

    // R5-B4: consecutive bullets are wrapped in <ul>...</ul>.
    let html = export_static_site_html("List Test", "# Items\n- First\n- Second\n\nParagraph");
    assert!(html.contains("<ul>\n<li>First</li>\n<li>Second</li>\n</ul>"));
    assert!(html.contains("<p>Paragraph</p>"));
}
