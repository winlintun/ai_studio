//! Visual theme tokens and styling for `ai-studio-agent` (egui).
//!
//! Qwen-inspired Indigo-Obsidian workbench palette: deep obsidian canvas,
//! crisp charcoal surfaces, violet-indigo accent, generous spacing, and
//! clean developer typography.

use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, Stroke, TextStyle, Visuals};

/// Core color tokens (Indigo-Obsidian).
pub const BG_CANVAS: Color32 = Color32::from_rgb(0x0D, 0x0F, 0x14);
pub const BG_SURFACE: Color32 = Color32::from_rgb(0x15, 0x18, 0x21);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(0x1D, 0x21, 0x2E);
pub const BG_USER: Color32 = Color32::from_rgb(0x1C, 0x1F, 0x36);
pub const BG_TOOL: Color32 = Color32::from_rgb(0x11, 0x14, 0x1B);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x24, 0x29, 0x38);
pub const BORDER_USER: Color32 = Color32::from_rgb(0x46, 0x42, 0x8A);

pub const ACCENT: Color32 = Color32::from_rgb(0x6C, 0x63, 0xFF);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x81, 0x79, 0xFF);
pub const SUCCESS: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
pub const WARNING: Color32 = Color32::from_rgb(0xFB, 0xBF, 0x24);
pub const DANGER: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xEC, 0xEF, 0xF7);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x8C, 0x95, 0xAA);

/// Apply the Indigo-Obsidian theme once to the egui context.
pub fn apply(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_SURFACE;
    visuals.extreme_bg_color = BG_TOOL;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(0x6C, 0x63, 0xFF, 0x55);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.hyperlink_color = ACCENT_HOVER;
    visuals.warn_fg_color = WARNING;
    visuals.error_fg_color = DANGER;

    let radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = radius;

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = radius;

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x2B, 0x32, 0x42);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2B, 0x32, 0x42);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = radius;

    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.weak_bg_fill = ACCENT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_HOVER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    visuals.widgets.active.corner_radius = radius;

    visuals.widgets.open.bg_fill = BG_ELEVATED;
    visuals.widgets.open.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.open.corner_radius = radius;

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(10.0, 10.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = Margin::same(14);
    style.spacing.indent = 16.0;
    style.spacing.scroll.bar_width = 7.0;
    style.spacing.scroll.floating = true;

    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(17.5));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.5));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.5));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(12.8));

    ctx.set_style_of(egui::Theme::Dark, style);
    ctx.set_theme(egui::Theme::Dark);
}

/// Framed card for a user message bubble.
pub fn user_card() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_USER)
        .stroke(Stroke::new(1.0, BORDER_USER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
}

/// Framed card for an assistant response bubble.
pub fn assistant_card() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
}

/// Quiet recessed card for collapsible tool-call details.
pub fn tool_card() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_TOOL)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
}

/// Elevated rounded frame for the bottom composer bar.
pub fn composer_card() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 10))
}

/// Subtle pill frame for header badges.
pub fn badge_frame(bg: Color32, border: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(10, 4))
}
