//! Visual theme tokens and styling for `ai-studio-agent` (egui).
//!
//! Slate-Obsidian workbench palette: deep slate surfaces, crisp cobalt accent,
//! generous spacing, and readable typography.

use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, Stroke, TextStyle, Visuals};

/// Core color tokens.
pub const BG_CANVAS: Color32 = Color32::from_rgb(0x14, 0x17, 0x1D);
pub const BG_SURFACE: Color32 = Color32::from_rgb(0x1C, 0x20, 0x29);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(0x23, 0x28, 0x34);
pub const BG_USER: Color32 = Color32::from_rgb(0x1F, 0x2D, 0x45);
pub const BG_TOOL: Color32 = Color32::from_rgb(0x17, 0x1B, 0x22);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x2A, 0x31, 0x40);
pub const BORDER_USER: Color32 = Color32::from_rgb(0x36, 0x52, 0x80);

pub const ACCENT: Color32 = Color32::from_rgb(0x4E, 0x8D, 0xF5);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x66, 0x9E, 0xFA);
pub const SUCCESS: Color32 = Color32::from_rgb(0x42, 0xB8, 0x83);
pub const WARNING: Color32 = Color32::from_rgb(0xE5, 0xA9, 0x3C);
pub const DANGER: Color32 = Color32::from_rgb(0xE0, 0x5A, 0x5A);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xE6, 0xEA, 0xF2);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x8B, 0x95, 0xA7);

/// Apply the Slate-Obsidian theme once to the egui context.
pub fn apply(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_SURFACE;
    visuals.extreme_bg_color = BG_TOOL;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(0x4E, 0x8D, 0xF5, 0x55);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = WARNING;
    visuals.error_fg_color = DANGER;

    let radius = CornerRadius::same(7);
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
