//! Reusable, touch-friendly, professionally styled custom `egui` widgets.

use crate::ui::icons::{Icon, paint_icon};
use crate::ui::theme;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Id, Margin, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, Vec2, pos2, vec2,
};

/// Visual tone for buttons, chips, and badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warn,
    Danger,
}

impl Tone {
    fn soft_fill(self) -> Color32 {
        match self {
            Self::Neutral => theme::SURFACE_ELEVATED,
            Self::Accent => theme::ACCENT_SOFT,
            Self::Success => theme::SUCCESS_SOFT,
            Self::Warn => theme::WARN_SOFT,
            Self::Danger => theme::DANGER_SOFT,
        }
    }

    fn solid_fill(self) -> Color32 {
        match self {
            Self::Neutral => theme::SURFACE_ELEVATED,
            Self::Accent => theme::ACCENT,
            Self::Success => theme::SUCCESS,
            Self::Warn => theme::WARN,
            Self::Danger => theme::DANGER,
        }
    }

    fn border(self) -> Color32 {
        match self {
            Self::Neutral => theme::BORDER_SUBTLE,
            Self::Accent => theme::ACCENT_BORDER,
            Self::Success => theme::SUCCESS_BORDER,
            Self::Warn => theme::with_alpha(theme::WARN, 115),
            Self::Danger => theme::DANGER_BORDER,
        }
    }

    fn fg(self) -> Color32 {
        match self {
            Self::Neutral => theme::TEXT_PRIMARY,
            Self::Accent => theme::ACCENT_BRIGHT,
            Self::Success => theme::SUCCESS,
            Self::Warn => theme::WARN,
            Self::Danger => theme::DANGER,
        }
    }
}

/// Compact pill badge (e.g. `HF`, `ML`, `5G`, `Connected`).
pub fn badge_pill(ui: &mut Ui, text: &str, tone: Tone, opacity: f32) {
    let font = FontId::proportional(11.0);
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        font,
        theme::scale_alpha(tone.fg(), opacity),
    );
    let size = vec2(galley.size().x + 12.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect(
        rect,
        CornerRadius::same(10),
        theme::scale_alpha(tone.soft_fill(), opacity),
        Stroke::new(1.0, theme::scale_alpha(tone.border(), opacity)),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        Color32::WHITE,
    );
}

/// Full-featured rounded CTA button with optional leading vector icon, centered content,
/// and consistent press/hover polish.
pub fn action_button(
    ui: &mut Ui,
    icon: Option<Icon>,
    label: &str,
    tone: Tone,
    solid: bool,
    min_size: Vec2,
) -> Response {
    let font = FontId::proportional(13.5);
    let text_galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let icon_w = if icon.is_some() { 15.0 } else { 0.0 };
    let gap = if icon.is_some() && !label.is_empty() {
        7.0
    } else {
        0.0
    };
    let content_w = icon_w + gap + text_galley.size().x;
    let desired = vec2((content_w + 18.0).max(min_size.x), min_size.y.max(36.0));
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let (fill, border, fg) = if !enabled {
            (theme::SURFACE_CARD, theme::BORDER_SUBTLE, theme::TEXT_MUTED)
        } else if solid {
            let base = tone.solid_fill();
            let fill = if resp.is_pointer_button_down_on() {
                theme::with_alpha(base, 210)
            } else if resp.hovered() {
                lighten(base, 14)
            } else {
                base
            };
            let fg = match tone {
                Tone::Accent | Tone::Success | Tone::Warn => theme::TEXT_ON_ACCENT,
                Tone::Danger | Tone::Neutral => Color32::WHITE,
            };
            (fill, theme::with_alpha(Color32::WHITE, 45), fg)
        } else {
            let base = tone.soft_fill();
            let fill = if resp.is_pointer_button_down_on() {
                theme::SURFACE_ACTIVE
            } else if resp.hovered() {
                if tone == Tone::Neutral {
                    theme::SURFACE_HOVER
                } else {
                    theme::with_alpha(tone.solid_fill(), 54)
                }
            } else {
                base
            };
            let border = if resp.hovered() {
                if tone == Tone::Neutral {
                    theme::BORDER_HIGHLIGHT
                } else {
                    tone.border()
                }
            } else {
                tone.border()
            };
            (fill, border, tone.fg())
        };

        let radius = CornerRadius::same(10);
        ui.painter().rect(
            rect,
            radius,
            fill,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );

        let start_x = rect.center().x - content_w * 0.5;
        if let Some(ic) = icon {
            let ic_rect = Rect::from_center_size(
                pos2(start_x + icon_w * 0.5, rect.center().y),
                Vec2::splat(icon_w),
            );
            paint_icon(ui.painter(), ic_rect, ic, fg);
        }
        if !label.is_empty() {
            let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
            let tx = start_x + icon_w + gap;
            let ty = rect.center().y - galley.size().y * 0.5;
            ui.painter().galley(pos2(tx, ty), galley, fg);
        }
    }

    resp
}

/// Compact pill toggle/action chip with vector icon + crisp label (ideal for HUD toolbars).
pub fn pill_chip(
    ui: &mut Ui,
    icon: Option<Icon>,
    label: &str,
    active: bool,
    tone: Tone,
    opacity: f32,
) -> Response {
    let font = FontId::proportional(12.0);
    let text_galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let icon_w = if icon.is_some() { 13.5 } else { 0.0 };
    let gap = if icon.is_some() && !label.is_empty() {
        5.5
    } else {
        0.0
    };
    let content_w = icon_w + gap + text_galley.size().x;
    let size = vec2(content_w + 20.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());

    if ui.is_rect_visible(rect) {
        let (fill, stroke_col, fg) = if active {
            (tone.soft_fill(), tone.border(), tone.fg())
        } else if resp.is_pointer_button_down_on() {
            (
                theme::SURFACE_ACTIVE,
                theme::BORDER_HIGHLIGHT,
                Color32::WHITE,
            )
        } else if resp.hovered() {
            (
                theme::SURFACE_HOVER,
                theme::BORDER_HIGHLIGHT,
                theme::TEXT_PRIMARY,
            )
        } else {
            (
                Color32::from_rgba_unmultiplied(30, 40, 54, 175),
                theme::BORDER_GLASS,
                theme::TEXT_SECONDARY,
            )
        };

        ui.painter().rect(
            rect,
            CornerRadius::same(15),
            theme::scale_alpha(fill, opacity),
            Stroke::new(1.0, theme::scale_alpha(stroke_col, opacity)),
            StrokeKind::Inside,
        );

        let fg = theme::scale_alpha(fg, opacity);
        let start_x = rect.center().x - content_w * 0.5;
        if let Some(ic) = icon {
            let ic_rect = Rect::from_center_size(
                pos2(start_x + icon_w * 0.5, rect.center().y),
                Vec2::splat(icon_w),
            );
            paint_icon(ui.painter(), ic_rect, ic, fg);
        }
        if !label.is_empty() {
            let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
            ui.painter().galley(
                pos2(
                    start_x + icon_w + gap,
                    rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                fg,
            );
        }
    }

    resp
}

/// Circular icon-only button (close `×`, refresh, copy, disconnect, gallery arrows).
pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    diameter: f32,
    tone: Tone,
    tooltip: &str,
    opacity: f32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    if ui.is_rect_visible(rect) {
        let (fill, stroke_col, fg) = if resp.is_pointer_button_down_on() {
            (theme::SURFACE_ACTIVE, tone.border(), Color32::WHITE)
        } else if resp.hovered() {
            (
                if tone == Tone::Neutral {
                    theme::SURFACE_HOVER
                } else {
                    theme::with_alpha(tone.solid_fill(), 54)
                },
                if tone == Tone::Neutral {
                    theme::BORDER_HIGHLIGHT
                } else {
                    tone.border()
                },
                if tone == Tone::Neutral {
                    Color32::WHITE
                } else {
                    tone.fg()
                },
            )
        } else {
            (
                if tone == Tone::Neutral {
                    Color32::from_rgba_unmultiplied(30, 40, 54, 180)
                } else {
                    tone.soft_fill()
                },
                if tone == Tone::Neutral {
                    theme::BORDER_GLASS
                } else {
                    tone.border()
                },
                if tone == Tone::Neutral {
                    theme::TEXT_SECONDARY
                } else {
                    tone.fg()
                },
            )
        };

        let c = rect.center();
        let r = diameter * 0.5;
        ui.painter()
            .circle_filled(c, r, theme::scale_alpha(fill, opacity));
        ui.painter().circle_stroke(
            c,
            r - 0.5,
            Stroke::new(1.0, theme::scale_alpha(stroke_col, opacity)),
        );
        let ic_rect = Rect::from_center_size(c, Vec2::splat(diameter * 0.48));
        paint_icon(ui.painter(), ic_rect, icon, theme::scale_alpha(fg, opacity));
    }
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Iconic double-ring circular camera shutter trigger.
pub fn shutter_button(ui: &mut Ui, diameter: f32, opacity: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    if ui.is_rect_visible(rect) {
        let c = rect.center();
        let r = diameter * 0.5;
        let pressed = resp.is_pointer_button_down_on();
        let inner_r = if pressed {
            r * 0.66
        } else if resp.hovered() {
            r * 0.76
        } else {
            r * 0.73
        };

        // Outer metallic optical ring
        ui.painter().circle_stroke(
            c,
            r - 1.5,
            Stroke::new(
                2.5,
                theme::scale_alpha(
                    if resp.hovered() {
                        theme::ACCENT_BRIGHT
                    } else {
                        Color32::from_rgb(220, 232, 242)
                    },
                    opacity,
                ),
            ),
        );
        // Dark gap ring
        ui.painter().circle_filled(
            c,
            r - 3.2,
            theme::scale_alpha(Color32::from_rgba_unmultiplied(12, 18, 26, 175), opacity),
        );
        // Crisp white shutter disc
        ui.painter().circle_filled(
            c,
            inner_r,
            theme::scale_alpha(
                if pressed {
                    theme::ACCENT_BRIGHT
                } else {
                    Color32::from_rgb(245, 250, 255)
                },
                opacity,
            ),
        );
    }
    resp.on_hover_text("Capture Photo (Space)")
}

/// Circular video record trigger that morphs smoothly between a red record dot
/// and a pulsing rounded red stop square while recording.
pub fn record_button(ui: &mut Ui, recording: bool, diameter: f32, opacity: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let t = ui.ctx().animate_bool_responsive(resp.id, recording);
    if ui.is_rect_visible(rect) {
        let c = rect.center();
        let r = diameter * 0.5;

        // Subtle red glow halo when recording
        if t > 0.01 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let glow_a = (45.0 * t * opacity) as u8;
            ui.painter().circle_filled(
                c,
                r + 3.0,
                Color32::from_rgba_unmultiplied(244, 88, 96, glow_a),
            );
        }

        let ring_col = if recording {
            theme::DANGER
        } else if resp.hovered() {
            Color32::from_rgb(248, 160, 165)
        } else {
            Color32::from_rgb(165, 180, 198)
        };
        ui.painter().circle_stroke(
            c,
            r - 1.5,
            Stroke::new(2.2, theme::scale_alpha(ring_col, opacity)),
        );
        ui.painter().circle_filled(
            c,
            r - 3.0,
            theme::scale_alpha(Color32::from_rgba_unmultiplied(12, 18, 26, 175), opacity),
        );

        let pressed = resp.is_pointer_button_down_on();
        let scale = if pressed { 0.88 } else { 1.0 };
        let inner_side = egui::lerp(r * 1.10..=r * 0.78, t) * scale;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rounding = egui::lerp((inner_side * 0.5)..=4.5, t).round() as u8;
        let inner_rect = Rect::from_center_size(c, Vec2::splat(inner_side));
        ui.painter().rect_filled(
            inner_rect,
            CornerRadius::same(rounding),
            theme::scale_alpha(theme::DANGER, opacity),
        );
    }
    resp.on_hover_text(if recording {
        "Stop Recording (R)"
    } else {
        "Record AVI Video (R)"
    })
}

/// Smooth animated toggle switch with label row.
pub fn toggle_switch_row(ui: &mut Ui, label: &str, value: &mut bool) -> Response {
    let mut resp_out = None;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).color(theme::TEXT_PRIMARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            resp_out = Some(toggle_switch(ui, value));
        });
    });
    resp_out.expect("horizontal always runs")
}

/// Standalone animated pill toggle switch (`40x22`).
pub fn toggle_switch(ui: &mut Ui, value: &mut bool) -> Response {
    let desired = vec2(40.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *value = !*value;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *value);
    if ui.is_rect_visible(rect) {
        let radius = rect.height() * 0.5;
        let bg = lerp_color(theme::SURFACE_ELEVATED, theme::ACCENT, t);
        let stroke_col = lerp_color(theme::BORDER_SUBTLE, theme::ACCENT_BRIGHT, t);
        ui.painter().rect(
            rect,
            CornerRadius::same(11),
            bg,
            Stroke::new(1.0, stroke_col),
            StrokeKind::Inside,
        );
        let knob_x = egui::lerp((rect.min.x + radius)..=(rect.max.x - radius), t);
        let knob_c = pos2(knob_x, rect.center().y);
        ui.painter()
            .circle_filled(knob_c, radius - 3.0, Color32::WHITE);
    }
    resp
}

/// Horizontal segmented control inside a sleek pill track.
/// Returns `true` if `selected` changed.
pub fn segmented_control<T: Copy + PartialEq>(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    selected: &mut T,
    options: &[(T, &str)],
    height: f32,
    opacity: f32,
) -> bool {
    let mut changed = false;
    let total_w = ui.available_width().max(80.0);
    let (outer, _) = ui.allocate_exact_size(vec2(total_w, height), Sense::hover());

    ui.painter().rect(
        outer,
        CornerRadius::same(10),
        theme::scale_alpha(Color32::from_rgba_unmultiplied(15, 21, 30, 210), opacity),
        Stroke::new(1.0, theme::scale_alpha(theme::BORDER_SUBTLE, opacity)),
        StrokeKind::Inside,
    );

    if options.is_empty() {
        return false;
    }

    let pad = 3.0;
    let inner = outer.shrink(pad);
    #[allow(clippy::cast_precision_loss)]
    let seg_w = inner.width() / options.len() as f32;
    let font = FontId::proportional(12.5);

    for (i, &(val, label)) in options.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let seg_rect = Rect::from_min_size(
            pos2(inner.min.x + i as f32 * seg_w, inner.min.y),
            vec2(seg_w, inner.height()),
        );
        let seg_id = ui.make_persistent_id((&id_salt, i));
        let resp = ui.interact(seg_rect, seg_id, Sense::click());
        let active = *selected == val;
        if resp.clicked() && !active {
            *selected = val;
            changed = true;
        }
        if ui.is_rect_visible(seg_rect) {
            if active {
                ui.painter().rect(
                    seg_rect,
                    CornerRadius::same(8),
                    theme::scale_alpha(theme::ACCENT_SOFT, opacity),
                    Stroke::new(1.0, theme::scale_alpha(theme::ACCENT_BORDER, opacity)),
                    StrokeKind::Inside,
                );
            } else if resp.hovered() {
                ui.painter().rect_filled(
                    seg_rect,
                    CornerRadius::same(8),
                    theme::scale_alpha(theme::SURFACE_HOVER, opacity * 0.7),
                );
            }
            let fg = if active {
                theme::ACCENT_BRIGHT
            } else if resp.hovered() {
                theme::TEXT_PRIMARY
            } else {
                theme::TEXT_SECONDARY
            };
            ui.painter().text(
                seg_rect.center(),
                Align2::CENTER_CENTER,
                label,
                font.clone(),
                theme::scale_alpha(fg, opacity),
            );
        }
    }

    changed
}

/// Custom precision pill slider with leading vector icon, luminous filled track,
/// crisp thumb halo, and monospace readout badge on the right.
///
/// Returns `(slider_response, value_pill_clicked)` so callers can offer 1-tap reset
/// (e.g. tapping `2.4x` resets Zoom to `1.0x`).
#[allow(clippy::too_many_arguments)]
pub fn precision_slider(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    icon: Option<Icon>,
    label: Option<&str>,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    value_text: &str,
    reset_tooltip: Option<&str>,
    opacity: f32,
) -> (Response, bool) {
    let min = *range.start();
    let max = *range.end();
    let span = (max - min).max(f32::EPSILON);
    let height = 28.0;
    let total_w = ui.available_width().max(120.0);
    let (row_rect, _) = ui.allocate_exact_size(vec2(total_w, height), Sense::hover());

    let mut x = row_rect.min.x;
    let cy = row_rect.center().y;

    // Optional icon
    if let Some(ic) = icon {
        let ic_rect = Rect::from_center_size(pos2(x + 8.0, cy), Vec2::splat(15.0));
        paint_icon(
            ui.painter(),
            ic_rect,
            ic,
            theme::scale_alpha(theme::ACCENT_BRIGHT, opacity),
        );
        x += 22.0;
    }

    // Optional short text label
    if let Some(lbl) = label {
        let font = FontId::proportional(12.0);
        let g = ui.painter().layout_no_wrap(
            lbl.to_string(),
            font,
            theme::scale_alpha(theme::TEXT_SECONDARY, opacity),
        );
        let w = g.size().x;
        ui.painter()
            .galley(pos2(x, cy - g.size().y * 0.5), g, Color32::WHITE);
        x += w + 8.0;
    }

    // Monospace readout badge on the right
    let badge_w = 50.0;
    let badge_rect = Rect::from_min_size(
        pos2(row_rect.max.x - badge_w, cy - 11.0),
        vec2(badge_w, 22.0),
    );
    let badge_id = ui.make_persistent_id((&id_salt, "val"));
    let mut badge_resp = ui.interact(
        badge_rect,
        badge_id,
        if reset_tooltip.is_some() {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if let Some(tip) = reset_tooltip {
        badge_resp = badge_resp.on_hover_text(tip);
    }

    // Track rect between label and badge
    let track_min_x = x + 6.0;
    let track_max_x = (badge_rect.min.x - 10.0).max(track_min_x + 24.0);
    let interact_rect = Rect::from_min_max(
        pos2(track_min_x - 6.0, row_rect.min.y),
        pos2(track_max_x + 6.0, row_rect.max.y),
    );
    let slider_id = ui.make_persistent_id((&id_salt, "track"));
    let mut resp = ui.interact(interact_rect, slider_id, Sense::click_and_drag());

    if let Some(pointer) = resp.interact_pointer_pos()
        && (resp.clicked() || resp.dragged())
    {
        let t = ((pointer.x - track_min_x) / (track_max_x - track_min_x)).clamp(0.0, 1.0);
        let next = min + t * span;
        if (next - *value).abs() > f32::EPSILON {
            *value = next;
            resp.mark_changed();
        }
    }

    if ui.is_rect_visible(row_rect) {
        let t = ((*value - min) / span).clamp(0.0, 1.0);
        let knob_x = egui::lerp(track_min_x..=track_max_x, t);
        let track_h = 5.0;

        // Background track
        let track_rect = Rect::from_min_max(
            pos2(track_min_x, cy - track_h * 0.5),
            pos2(track_max_x, cy + track_h * 0.5),
        );
        ui.painter().rect_filled(
            track_rect,
            CornerRadius::same(3),
            theme::scale_alpha(Color32::from_rgb(36, 48, 64), opacity),
        );

        // Filled luminous track
        if knob_x > track_min_x + 1.0 {
            let fill_rect = Rect::from_min_max(
                pos2(track_min_x, cy - track_h * 0.5),
                pos2(knob_x, cy + track_h * 0.5),
            );
            ui.painter().rect_filled(
                fill_rect,
                CornerRadius::same(3),
                theme::scale_alpha(theme::ACCENT, opacity),
            );
        }

        // Thumb halo when hovered/dragged
        let active = resp.hovered() || resp.dragged();
        if active {
            ui.painter().circle_filled(
                pos2(knob_x, cy),
                11.0,
                theme::scale_alpha(Color32::from_rgba_unmultiplied(56, 189, 248, 52), opacity),
            );
        }
        let thumb_r = if resp.dragged() { 7.5 } else { 6.5 };
        ui.painter().circle_filled(
            pos2(knob_x, cy),
            thumb_r,
            theme::scale_alpha(Color32::WHITE, opacity),
        );
        ui.painter().circle_stroke(
            pos2(knob_x, cy),
            thumb_r,
            Stroke::new(1.5, theme::scale_alpha(theme::ACCENT, opacity)),
        );

        // Value readout pill
        let badge_fill = if reset_tooltip.is_some() && badge_resp.hovered() {
            theme::ACCENT_SOFT
        } else {
            Color32::from_rgba_unmultiplied(24, 33, 46, 200)
        };
        let badge_stroke = if reset_tooltip.is_some() && badge_resp.hovered() {
            theme::ACCENT_BORDER
        } else {
            theme::BORDER_SUBTLE
        };
        ui.painter().rect(
            badge_rect,
            CornerRadius::same(7),
            theme::scale_alpha(badge_fill, opacity),
            Stroke::new(1.0, theme::scale_alpha(badge_stroke, opacity)),
            StrokeKind::Inside,
        );
        ui.painter().text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            value_text,
            FontId::monospace(11.5),
            theme::scale_alpha(theme::TEXT_PRIMARY, opacity),
        );
    }

    (resp, badge_resp.clicked())
}

/// Styled collapsible accordion card with leading vector icon, title, optional badge,
/// and smooth rounded elevation.
pub fn accordion_card(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    icon: Icon,
    title: &str,
    badge: Option<&str>,
    default_open: bool,
    body: impl FnOnce(&mut Ui),
) {
    let id = ui.make_persistent_id(id_salt);
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        id,
        default_open,
    );

    theme::card_frame(Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let header_h = 26.0;
        let (hdr_rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), header_h), Sense::click());
        if resp.clicked() {
            state.toggle(ui);
        }

        let open = state.is_open();
        let ic_col = if open {
            theme::ACCENT_BRIGHT
        } else {
            theme::TEXT_SECONDARY
        };
        let title_col = if resp.hovered() || open {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        };

        // Icon
        let ic_rect = Rect::from_center_size(
            pos2(hdr_rect.min.x + 10.0, hdr_rect.center().y),
            Vec2::splat(16.0),
        );
        paint_icon(ui.painter(), ic_rect, icon, ic_col);

        // Title
        ui.painter().text(
            pos2(hdr_rect.min.x + 28.0, hdr_rect.center().y),
            Align2::LEFT_CENTER,
            title,
            FontId::proportional(14.0),
            title_col,
        );

        // Right-side chevron + optional badge
        let chev_rect = Rect::from_center_size(
            pos2(hdr_rect.max.x - 9.0, hdr_rect.center().y),
            Vec2::splat(12.0),
        );
        paint_icon(
            ui.painter(),
            chev_rect,
            if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            theme::TEXT_MUTED,
        );

        if let Some(b) = badge {
            let font = FontId::proportional(11.0);
            let g = ui
                .painter()
                .layout_no_wrap(b.to_string(), font, theme::ACCENT_BRIGHT);
            let pill_w = g.size().x + 12.0;
            let pill_rect = Rect::from_center_size(
                pos2(chev_rect.min.x - 10.0 - pill_w * 0.5, hdr_rect.center().y),
                vec2(pill_w, 19.0),
            );
            ui.painter().rect(
                pill_rect,
                CornerRadius::same(9),
                theme::ACCENT_SOFT,
                Stroke::new(1.0, theme::ACCENT_BORDER),
                StrokeKind::Inside,
            );
            ui.painter().galley(
                pos2(
                    pill_rect.center().x - g.size().x * 0.5,
                    pill_rect.center().y - g.size().y * 0.5,
                ),
                g,
                Color32::WHITE,
            );
        }

        state.show_body_unindented(ui, |ui| {
            ui.add_space(8.0);
            // Subtle divider line
            let (div_rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter()
                .rect_filled(div_rect, 0.0, theme::with_alpha(theme::BORDER_SUBTLE, 150));
            ui.add_space(8.0);
            body(ui);
        });
    });

    state.store(ui.ctx());
}

/// Bottom navigation bar tab item with icon above label, soft active pill highlight,
/// and optional numeric badge.
pub fn nav_tab_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    badge_count: usize,
    opacity: f32,
) -> Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 46.0), Sense::click());

    if ui.is_rect_visible(rect) {
        if active {
            ui.painter().rect(
                rect,
                CornerRadius::same(11),
                theme::scale_alpha(theme::ACCENT_SOFT, opacity),
                Stroke::new(1.0, theme::scale_alpha(theme::ACCENT_BORDER, opacity)),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(11),
                theme::scale_alpha(theme::SURFACE_HOVER, opacity * 0.65),
            );
        }

        let fg = if active {
            theme::ACCENT_BRIGHT
        } else if resp.hovered() {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_MUTED
        };
        let fg = theme::scale_alpha(fg, opacity);

        let ic_rect =
            Rect::from_center_size(pos2(rect.center().x, rect.min.y + 16.0), Vec2::splat(17.5));
        paint_icon(ui.painter(), ic_rect, icon, fg);

        ui.painter().text(
            pos2(rect.center().x, rect.max.y - 10.5),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(11.0),
            fg,
        );

        if badge_count > 0 {
            let text = if badge_count > 99 {
                "99+".to_string()
            } else {
                badge_count.to_string()
            };
            let bc = pos2(ic_rect.max.x + 6.0, ic_rect.min.y + 1.0);
            let bw = if badge_count > 9 { 20.0 } else { 15.0 };
            let b_rect = Rect::from_center_size(bc, vec2(bw, 14.0));
            ui.painter().rect_filled(
                b_rect,
                CornerRadius::same(7),
                theme::scale_alpha(theme::ACCENT, opacity),
            );
            ui.painter().text(
                b_rect.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(9.5),
                theme::scale_alpha(theme::TEXT_ON_ACCENT, opacity),
            );
        }
    }

    resp
}

/// Small key-value metadata tile for Hardware Specs grids.
pub fn spec_tile(ui: &mut Ui, label: &str, value: &str) {
    egui::Frame::new()
        .fill(theme::SURFACE_ELEVATED)
        .corner_radius(CornerRadius::same(9))
        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
        .inner_margin(Margin::symmetric(9, 6))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(label)
                        .size(10.5)
                        .color(theme::TEXT_MUTED),
                );
                ui.label(
                    egui::RichText::new(value)
                        .size(12.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
            });
        });
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mix =
        |x: u8, y: u8| -> u8 { (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8 };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

fn lighten(c: Color32, delta: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(
        c.r().saturating_add(delta),
        c.g().saturating_add(delta),
        c.b().saturating_add(delta),
        c.a(),
    )
}

/// Helper to create a clean styled `TextEdit` hint/box with consistent padding.
pub fn styled_text_input<'a>(
    text: &'a mut String,
    hint: &'a str,
    password: bool,
) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(text)
        .hint_text(hint)
        .password(password)
        .margin(Margin::symmetric(10, 7))
        .desired_width(f32::INFINITY)
}

/// Paint a sleek toast notification pill centered at `center`.
pub fn paint_toast(
    painter: &egui::Painter,
    center: egui::Pos2,
    max_width: f32,
    msg: &str,
    opacity: f32,
) {
    let font = FontId::proportional(13.0);
    let galley = painter.layout_no_wrap(
        msg.to_string(),
        font,
        theme::scale_alpha(theme::TEXT_PRIMARY, opacity),
    );
    let w = (galley.size().x + 42.0).clamp(140.0, max_width);
    let rect = Rect::from_center_size(center, vec2(w, 34.0));
    painter.rect(
        rect,
        CornerRadius::same(17),
        theme::scale_alpha(Color32::from_rgba_unmultiplied(14, 21, 31, 238), opacity),
        Stroke::new(1.0, theme::scale_alpha(theme::ACCENT_BORDER, opacity)),
        StrokeKind::Inside,
    );
    let dot_c = pos2(rect.min.x + 16.0, rect.center().y);
    painter.circle_filled(
        dot_c,
        3.5,
        theme::scale_alpha(theme::ACCENT_BRIGHT, opacity),
    );
    painter.galley(
        pos2(rect.min.x + 28.0, rect.center().y - galley.size().y * 0.5),
        galley,
        Color32::WHITE,
    );
}

/// Formats a Unix epoch timestamp into a compact human-readable UTC string (`YYYY-MM-DD HH:MM`).
#[must_use]
pub fn format_epoch_short(secs: u64) -> String {
    if secs == 0 {
        return "Unknown date".to_string();
    }
    // Howard Hinnant civil-from-days algorithm (zero chrono dependency)
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;

    #[allow(clippy::cast_possible_wrap)]
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned();
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    #[allow(clippy::cast_possible_wrap)]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

/// Formats byte counts cleanly (`42.1 KB`, `1.8 MB`).
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Returns a globally unique `Id` for UI animations.
#[must_use]
pub fn anim_id(label: &str) -> Id {
    Id::unique(("bebird_anim", label))
}
