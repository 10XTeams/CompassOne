//! Design system: colors, font sizes, spacing, and corner radii all come from here. All colors are derived from the current terminal theme,
//! so switching themes (Dark / Light / Solarized / Dracula) changes the whole UI, never "purple terminal, gray frame".
//!
//! Layers (dark to light in dark themes): chrome (tab bar, status bar) < terminal background < surface (popups) < hover.
//! The terminal is the star, so the frame is half a step darker. The current tab is a step lighter than the terminal (`tab_active`) so it's easy to spot; no line is drawn between it and the terminal, so they still read as one.

use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Vec2};

use vg_core::{Rgb, Theme};

/// All colors derived from one theme. Stored in the egui Context; any widget gets them via `palette(ctx)`
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// Terminal background
    pub term: Color32,
    /// Tab bar, status bar
    pub chrome: Color32,
    /// Current tab background: a step lighter than the terminal, contrasting with the darkened tab bar
    pub tab_active: Color32,
    /// Popups, menus, cards around input fields
    pub surface: Color32,
    /// Button at rest
    pub control: Color32,
    /// Hover
    pub hover: Color32,
    /// Pressed / selected segment
    pub pressed: Color32,
    /// Thin dividers, popup outlines
    pub border: Color32,
    /// Input field background
    pub field: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub text3: Color32,
    pub accent: Color32,
    /// Recording
    pub rec: Color32,
    /// Status light: running (red fan)
    pub busy: Color32,
    /// Status light: seen / idle (green)
    pub done: Color32,
    /// Status light: needs you (yellow): fast blink when awaiting input, slow blink when done but unseen
    pub waiting: Color32,
    pub warn: Color32,
    pub error: Color32,
}

fn c(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.0, rgb.1, rgb.2)
}

/// Interpolates a -> b by t (0 = a, 1 = b)
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Adds transparency to an opaque color (egui uses premultiplied alpha, so the a channel can't be changed directly)
pub fn alpha(color: Color32, a: f32) -> Color32 {
    color.gamma_multiply(a)
}

impl Palette {
    pub fn of(theme: &Theme) -> Palette {
        let term = c(theme.background);
        let fg = c(theme.foreground);
        let lum = 0.299 * term.r() as f32 + 0.587 * term.g() as f32 + 0.114 * term.b() as f32;
        let dark = lum < 128.0;
        let (black, white) = (Color32::BLACK, Color32::WHITE);
        if dark {
            Palette {
                dark,
                term,
                chrome: mix(term, black, 0.22),
                tab_active: mix(term, white, 0.10),
                surface: mix(term, white, 0.045),
                control: mix(term, white, 0.075),
                hover: mix(term, white, 0.11),
                pressed: mix(term, white, 0.15),
                border: mix(term, white, 0.10),
                field: mix(term, black, 0.30),
                text: mix(fg, white, 0.25),
                text2: mix(fg, term, 0.36),
                text3: mix(fg, term, 0.58),
                accent: Color32::from_rgb(0x5C, 0xC8, 0xFF),
                rec: Color32::from_rgb(0xFF, 0x5A, 0x52),
                busy: Color32::from_rgb(0xFF, 0x5F, 0x57),
                done: Color32::from_rgb(0x3C, 0xCB, 0x7F),
                waiting: Color32::from_rgb(0xF5, 0xC5, 0x42),
                warn: Color32::from_rgb(0xF0, 0xA2, 0x3B),
                error: Color32::from_rgb(0xFF, 0x6B, 0x6B),
            }
        } else {
            Palette {
                dark,
                term,
                chrome: mix(term, black, 0.045),
                tab_active: mix(term, white, 0.6),
                surface: term,
                control: mix(term, black, 0.055),
                hover: mix(term, black, 0.085),
                pressed: mix(term, black, 0.12),
                border: mix(term, black, 0.12),
                field: mix(term, black, 0.03),
                text: mix(fg, black, 0.2),
                text2: mix(fg, term, 0.40),
                text3: mix(fg, term, 0.60),
                accent: Color32::from_rgb(0x0A, 0x76, 0xCC),
                rec: Color32::from_rgb(0xE5, 0x3B, 0x33),
                busy: Color32::from_rgb(0xD9, 0x3A, 0x32),
                done: Color32::from_rgb(0x1F, 0x9D, 0x5A),
                waiting: Color32::from_rgb(0xC9, 0x96, 0x00),
                warn: Color32::from_rgb(0xC2, 0x6D, 0x0A),
                error: Color32::from_rgb(0xD1, 0x34, 0x34),
            }
        }
    }
}

pub fn palette(ctx: &egui::Context) -> Palette {
    ctx.data(|d| d.get_temp::<Palette>(egui::Id::NULL)).unwrap_or_else(|| Palette::of(&Theme::DARK))
}

// MARK: Sizes

/// Height of the tab bar and status bar
pub const BAR_H: f32 = 40.0;
pub const STATUS_H: f32 = 34.0;
/// Width of the pane list sidebar
pub const SIDEBAR_W: f32 = 220.0;
/// Distance from terminal text to the pane edge
pub const TERM_PAD: Vec2 = Vec2::new(10.0, 6.0);
pub const RADIUS: u8 = 7;
pub const RADIUS_LG: u8 = 12;

pub const BODY: f32 = 13.0;
pub const SMALL: f32 = 11.5;
pub const TITLE: f32 = 15.0;
/// Tab title, same size as the window title; the tab itself is 28 high, matching the native macOS title bar
pub const TAB: f32 = 15.0;

pub fn body() -> FontId {
    FontId::proportional(BODY)
}

pub fn small() -> FontId {
    FontId::proportional(SMALL)
}

pub fn apply(ctx: &egui::Context, theme: &Theme) {
    let p = Palette::of(theme);
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, p));

    let mut visuals = if p.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    visuals.panel_fill = p.chrome;
    visuals.window_fill = p.surface;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = CornerRadius::same(RADIUS_LG);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.window_shadow = Shadow { offset: [0, 12], blur: 36, spread: 0, color: Color32::from_black_alpha(if p.dark { 120 } else { 40 }) };
    visuals.popup_shadow = Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(if p.dark { 90 } else { 28 }) };
    visuals.extreme_bg_color = p.field;
    visuals.text_edit_bg_color = Some(p.field);
    visuals.faint_bg_color = p.control;
    visuals.code_bg_color = p.control;
    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.warn;
    visuals.error_fg_color = p.error;
    visuals.selection.bg_fill = alpha(p.accent, 0.32);
    visuals.selection.stroke = Stroke::new(1.0, p.accent);
    visuals.text_cursor.stroke = Stroke::new(1.5, p.accent);
    visuals.window_highlight_topmost = false;
    visuals.striped = false;
    visuals.indent_has_left_vline = false;

    let radius = CornerRadius::same(RADIUS);
    let w = &mut visuals.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text2);
    w.noninteractive.corner_radius = radius;
    for (state, fill, fg) in [
        (&mut w.inactive, p.control, p.text),
        (&mut w.hovered, p.hover, p.text),
        (&mut w.active, p.pressed, p.text),
        (&mut w.open, p.hover, p.text),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.5, fg);
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    // Checkbox and radio button outlines must be visible
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);

    // egui keeps a dark and a light style and picks one by the OS theme by default; `set_visuals` only writes the one
    // active right now. Before the first frame the OS theme is unknown (falls back to dark), so on a light-mode Windows
    // egui later switched to the untouched light style: menus and buttons got egui's default colors instead of ours.
    // Pin the theme to the palette and write the same visuals into both styles, so the OS theme can't change anything.
    ctx.set_theme(if p.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.text_styles = [
            (TextStyle::Heading, FontId::new(TITLE, FontFamily::Name(crate::fonts::SEMIBOLD.into()))),
            (TextStyle::Body, body()),
            (TextStyle::Button, body()),
            (TextStyle::Small, small()),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = Vec2::new(8.0, 6.0);
        s.button_padding = Vec2::new(10.0, 4.0);
        s.interact_size = Vec2::new(28.0, 26.0);
        s.window_margin = Margin::same(18);
        s.menu_margin = Margin::same(6);
        s.icon_width = 15.0;
        s.icon_width_inner = 9.0;
        s.icon_spacing = 8.0;
        s.combo_width = 180.0;
        s.tooltip_width = 360.0;
        style.interaction.tooltip_delay = 0.35;
    });
}

#[cfg(test)]
mod theme_pin_tests {
    use super::*;

    /// A light-mode OS (e.g. Windows) must not swap our visuals for egui's default light style
    #[test]
    fn os_theme_does_not_change_visuals() {
        let ctx = egui::Context::default();
        apply(&ctx, &Theme::DARK);
        let p = Palette::of(&Theme::DARK);
        // Before the fix this flipped the active style to egui's default light one
        ctx.options_mut(|o| o.fallback_theme = egui::Theme::Light);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        for t in [egui::Theme::Dark, egui::Theme::Light] {
            let s = ctx.style_of(t);
            assert_eq!(s.visuals.window_fill, p.surface);
            assert_eq!(s.visuals.widgets.inactive.fg_stroke.color, p.text);
        }
    }
}
