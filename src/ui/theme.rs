//! Color palette, elevation surfaces, typography helpers, and `egui` theme setup
//! with pure neutral dark/light grays and optical cyan accents.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Shadow, Stroke, TextStyle};

// ── Core Canvas & Surface Elevation ──────────────────────────────────────────

/// Deep neutral dark app background.
pub const BG_BASE: Color32 = Color32::from_gray(14);
/// Pure dark optical viewport backdrop behind the live camera feed.
pub const VIEWPORT_BG: Color32 = Color32::from_gray(7);
/// Anchored bar / non-floating header & footer surface.
pub const SURFACE_BAR: Color32 = Color32::from_gray(20);
/// Primary card surface on Connect / Gallery tabs.
pub const SURFACE_CARD: Color32 = Color32::from_gray(26);
/// Elevated sub-card / input field / button resting surface.
pub const SURFACE_ELEVATED: Color32 = Color32::from_gray(34);
/// Hover surface for interactive items.
pub const SURFACE_HOVER: Color32 = Color32::from_gray(46);
/// Pressed / active dark surface.
pub const SURFACE_ACTIVE: Color32 = Color32::from_gray(56);

// ── Translucent Frosted HUD Surfaces ─────────────────────────────────────────

/// Floating HUD glass backdrop (unpremultiplied alpha helper applied at draw time).
pub const HUD_GLASS_RGB: (u8, u8, u8) = (20, 20, 20);
pub const HUD_GLASS_ALPHA: u8 = 224;
/// Floating sheet (Controls drawer) glass backdrop.
pub const SHEET_GLASS_ALPHA: u8 = 236;
/// `const` helper computing premultiplied sRGB alpha for static palette tokens.
#[allow(clippy::cast_possible_truncation)]
const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let af = a as u16;
    Color32::from_rgba_premultiplied(
        ((r as u16 * af + 127) / 255) as u8,
        ((g as u16 * af + 127) / 255) as u8,
        ((b as u16 * af + 127) / 255) as u8,
        a,
    )
}

/// Subtle neutral specular borders for cards and frosted glass panels.
pub const BORDER_SUBTLE: Color32 = Color32::from_gray(48);
pub const BORDER_GLASS: Color32 = rgba(180, 180, 180, 46);
pub const BORDER_HIGHLIGHT: Color32 = rgba(214, 214, 214, 75);

// ── Brand & Semantic Accents ─────────────────────────────────────────────────

/// Signature luminous optical cyan (matches icon LED beam).
pub const ACCENT: Color32 = Color32::from_rgb(56, 189, 248);
/// Bright cyan highlight for active glyphs / slider fills.
pub const ACCENT_BRIGHT: Color32 = Color32::from_rgb(125, 232, 248);
/// Soft translucent cyan tint for active pill / tab backgrounds.
pub const ACCENT_SOFT: Color32 = rgba(56, 189, 248, 36);
/// Border for active accent pills.
pub const ACCENT_BORDER: Color32 = rgba(103, 232, 249, 115);

/// Healthy / connected / Wi-Fi active emerald.
pub const SUCCESS: Color32 = Color32::from_rgb(52, 211, 153);
pub const SUCCESS_SOFT: Color32 = rgba(52, 211, 153, 34);
pub const SUCCESS_BORDER: Color32 = rgba(52, 211, 153, 110);

/// Medium battery / caution amber.
pub const WARN: Color32 = Color32::from_rgb(251, 191, 36);
pub const WARN_SOFT: Color32 = rgba(251, 191, 36, 34);

/// Recording / low battery / destructive coral-red.
pub const DANGER: Color32 = Color32::from_rgb(244, 88, 96);
pub const DANGER_SOFT: Color32 = rgba(244, 88, 96, 34);
pub const DANGER_BORDER: Color32 = rgba(244, 88, 96, 115);

// ── Typography Colors ────────────────────────────────────────────────────────

pub const TEXT_PRIMARY: Color32 = Color32::from_gray(245);
pub const TEXT_SECONDARY: Color32 = Color32::from_gray(169);
pub const TEXT_MUTED: Color32 = Color32::from_gray(116);
pub const TEXT_ON_ACCENT: Color32 = Color32::from_gray(15);

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Scales a color's alpha channel by `factor` (`0.0..=1.0`).
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Multiplies a color's existing alpha by `opacity` (`0.0..=1.0`).
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn scale_alpha(color: Color32, opacity: f32) -> Color32 {
    let a = (f32::from(color.a()) * opacity.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Frosted floating HUD panel frame with subtle elevation shadow and neutral rim stroke.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn hud_glass_frame(opacity: f32, radius: u8, margin: Margin) -> Frame {
    let fill_a = (f32::from(HUD_GLASS_ALPHA) * opacity.clamp(0.0, 1.0)).round() as u8;
    let shadow_a = (95.0 * opacity.clamp(0.0, 1.0)).round() as u8;
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            HUD_GLASS_RGB.0,
            HUD_GLASS_RGB.1,
            HUD_GLASS_RGB.2,
            fill_a,
        ))
        .corner_radius(CornerRadius::same(radius))
        .stroke(Stroke::new(1.0, scale_alpha(BORDER_GLASS, opacity)))
        .shadow(Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(shadow_a),
        })
        .inner_margin(margin)
}

/// Frosted Controls sheet frame (slightly higher opacity for crisp legibility over bright feeds).
pub fn sheet_glass_frame(radius: u8, margin: Margin) -> Frame {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            HUD_GLASS_RGB.0,
            HUD_GLASS_RGB.1,
            HUD_GLASS_RGB.2,
            SHEET_GLASS_ALPHA,
        ))
        .corner_radius(CornerRadius::same(radius))
        .stroke(Stroke::new(1.0, BORDER_GLASS))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(125),
        })
        .inner_margin(margin)
}

/// Elevated rounded card frame for Connect & Gallery sections.
pub fn card_frame(margin: Margin) -> Frame {
    Frame::new()
        .fill(SURFACE_CARD)
        .corner_radius(CornerRadius::same(14))
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .inner_margin(margin)
}

/// Sub-card / list item frame.
pub fn item_card_frame(highlighted: bool) -> Frame {
    Frame::new()
        .fill(if highlighted {
            Color32::from_gray(38)
        } else {
            SURFACE_ELEVATED
        })
        .corner_radius(CornerRadius::same(12))
        .stroke(Stroke::new(
            1.0,
            if highlighted {
                ACCENT_BORDER
            } else {
                BORDER_SUBTLE
            },
        ))
        .inner_margin(Margin::symmetric(12, 10))
}

/// Configures global `egui` visuals, spacing, corner radii, and text hierarchy.
pub fn configure_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.panel_fill = BG_BASE;
    visuals.window_fill = SURFACE_CARD;
    visuals.extreme_bg_color = Color32::from_gray(18);
    visuals.faint_bg_color = SURFACE_ELEVATED;

    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.hyperlink_color = ACCENT_BRIGHT;
    visuals.warn_fg_color = WARN;
    visuals.error_fg_color = DANGER;

    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);

    visuals.widgets.noninteractive.bg_fill = SURFACE_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = SURFACE_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(10);

    visuals.widgets.inactive.bg_fill = SURFACE_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = SURFACE_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    visuals.widgets.hovered.bg_fill = SURFACE_HOVER;
    visuals.widgets.hovered.weak_bg_fill = SURFACE_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_HIGHLIGHT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = SURFACE_ACTIVE;
    visuals.widgets.active.weak_bg_fill = SURFACE_ACTIVE;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = SURFACE_ELEVATED;
    visuals.widgets.open.weak_bg_fill = SURFACE_ELEVATED;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT_BORDER);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = CornerRadius::same(10);

    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.window_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };

    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.scroll.bar_width = 5.0;
        style.spacing.scroll.floating = true;
        style.spacing.scroll.foreground_color = false;

        style
            .text_styles
            .insert(TextStyle::Heading, egui::FontId::proportional(20.0));
        style
            .text_styles
            .insert(TextStyle::Body, egui::FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Button, egui::FontId::proportional(13.5));
        style
            .text_styles
            .insert(TextStyle::Small, egui::FontId::proportional(11.5));
        style
            .text_styles
            .insert(TextStyle::Monospace, egui::FontId::monospace(12.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_neutral(name: &str, color: Color32) {
        assert!(
            color.r() == color.g() && color.g() == color.b(),
            "{name} is not pure neutral: rgb=({}, {}, {})",
            color.r(),
            color.g(),
            color.b()
        );
    }

    #[test]
    fn light_and_dark_theme_colors_are_pure_neutral() {
        for (name, color) in [
            ("BG_BASE", BG_BASE),
            ("VIEWPORT_BG", VIEWPORT_BG),
            ("SURFACE_BAR", SURFACE_BAR),
            ("SURFACE_CARD", SURFACE_CARD),
            ("SURFACE_ELEVATED", SURFACE_ELEVATED),
            ("SURFACE_HOVER", SURFACE_HOVER),
            ("SURFACE_ACTIVE", SURFACE_ACTIVE),
            ("BORDER_SUBTLE", BORDER_SUBTLE),
            ("BORDER_GLASS", BORDER_GLASS),
            ("BORDER_HIGHLIGHT", BORDER_HIGHLIGHT),
            ("TEXT_PRIMARY", TEXT_PRIMARY),
            ("TEXT_SECONDARY", TEXT_SECONDARY),
            ("TEXT_MUTED", TEXT_MUTED),
            ("TEXT_ON_ACCENT", TEXT_ON_ACCENT),
        ] {
            assert_neutral(name, color);
        }
        assert_eq!(HUD_GLASS_RGB.0, HUD_GLASS_RGB.1);
        assert_eq!(HUD_GLASS_RGB.1, HUD_GLASS_RGB.2);
        assert_neutral("item_card_frame(false)", item_card_frame(false).fill);
        assert_neutral("item_card_frame(true)", item_card_frame(true).fill);

        let ctx = egui::Context::default();
        configure_theme(&ctx);
        let visuals = ctx.style_of(egui::Theme::Dark).visuals.clone();
        assert_neutral("panel_fill", visuals.panel_fill);
        assert_neutral("window_fill", visuals.window_fill);
        assert_neutral("extreme_bg_color", visuals.extreme_bg_color);
        assert_neutral("faint_bg_color", visuals.faint_bg_color);
    }
}
