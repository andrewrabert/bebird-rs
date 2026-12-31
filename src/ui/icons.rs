//! Crisp geometric vector iconography rendered directly via `egui::Painter`.
//!
//! Zero external font/asset dependencies, pixel-sharp at any DPI on desktop and Android.

use crate::ui::theme;
use eframe::egui::{
    Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2,
};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// All vector icons used across the `bebird-rs` interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    // Navigation tabs
    Live,
    Controls,
    Wifi,
    Gallery,

    // Camera & viewport controls
    Camera,
    Video,
    Tweezers,
    Mirror,
    Sun,
    Zoom,
    Gyro,
    CircleMask,
    RotateCw,
    Power,

    // Actions & utility
    Scan,
    Close,
    Refresh,
    Copy,
    Trash,
    Check,
    ChevronRight,
    ChevronDown,
    ChevronLeft,
    Photo,
    Film,
    Sliders,
    Cpu,
    Radio,
    Wrench,
    Download,
    Bluetooth,
    Terminal,
}

/// Paints `icon` centered inside `rect` using `color`.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let r = s * 0.5;
    let sw = (s * 0.095).clamp(1.3, 2.4);
    let stroke = Stroke::new(sw, color);

    match icon {
        Icon::Live => {
            // Optical viewfinder corners + inner aperture lens
            let d = r * 0.78;
            let arm = r * 0.36;
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let corner = pos2(c.x + sx * d, c.y + sy * d);
                painter.line_segment([corner, pos2(corner.x - sx * arm, corner.y)], stroke);
                painter.line_segment([corner, pos2(corner.x, corner.y - sy * arm)], stroke);
            }
            painter.circle_stroke(c, r * 0.32, stroke);
            painter.circle_filled(c, r * 0.11, color);
        }

        Icon::Controls | Icon::Sliders => {
            // Three horizontal mixer tracks with circular knobs
            let half_w = r * 0.76;
            let rows = [(-0.46, -0.22), (0.0, 0.30), (0.46, -0.05)];
            for (ry, kx) in rows {
                let y = c.y + ry * r;
                let knob_x = c.x + kx * r;
                let kr = r * 0.16;
                if knob_x - kr > c.x - half_w {
                    painter.line_segment([pos2(c.x - half_w, y), pos2(knob_x - kr, y)], stroke);
                }
                if knob_x + kr < c.x + half_w {
                    painter.line_segment([pos2(knob_x + kr, y), pos2(c.x + half_w, y)], stroke);
                }
                painter.circle_stroke(pos2(knob_x, y), kr, stroke);
            }
        }

        Icon::Wifi | Icon::Radio => {
            // Concentric wireless arcs + base dot
            let origin = pos2(c.x, c.y + r * 0.56);
            painter.circle_filled(origin, r * 0.13, color);
            for (rad_f, span) in [(0.44, 0.72_f32), (0.78, 0.76), (1.12, 0.80)] {
                paint_arc(
                    painter,
                    origin,
                    r * rad_f,
                    -FRAC_PI_2 - span,
                    -FRAC_PI_2 + span,
                    14,
                    stroke,
                );
            }
        }

        Icon::Gallery | Icon::Photo => {
            // Framed picture with mountain ridge + sun dot
            let frame = Rect::from_center_size(c, vec2(s * 0.80, s * 0.68));
            painter.rect_stroke(frame, CornerRadius::same(3), stroke, StrokeKind::Middle);
            painter.circle_filled(
                pos2(
                    frame.min.x + frame.width() * 0.30,
                    frame.min.y + frame.height() * 0.32,
                ),
                r * 0.11,
                color,
            );
            let pts = vec![
                pos2(
                    frame.min.x + frame.width() * 0.12,
                    frame.max.y - frame.height() * 0.16,
                ),
                pos2(
                    frame.min.x + frame.width() * 0.42,
                    frame.min.y + frame.height() * 0.54,
                ),
                pos2(
                    frame.min.x + frame.width() * 0.56,
                    frame.min.y + frame.height() * 0.68,
                ),
                pos2(
                    frame.min.x + frame.width() * 0.74,
                    frame.min.y + frame.height() * 0.42,
                ),
                pos2(
                    frame.max.x - frame.width() * 0.10,
                    frame.max.y - frame.height() * 0.16,
                ),
            ];
            painter.add(eframe::egui::Shape::line(pts, stroke));
        }

        Icon::Camera => {
            let body = Rect::from_center_size(pos2(c.x, c.y + r * 0.10), vec2(s * 0.82, s * 0.58));
            painter.rect_stroke(body, CornerRadius::same(3), stroke, StrokeKind::Middle);
            // Top prism hump
            let hump = vec![
                pos2(c.x - r * 0.34, body.min.y),
                pos2(c.x - r * 0.20, body.min.y - r * 0.20),
                pos2(c.x + r * 0.20, body.min.y - r * 0.20),
                pos2(c.x + r * 0.34, body.min.y),
            ];
            painter.add(eframe::egui::Shape::line(hump, stroke));
            painter.circle_stroke(body.center(), r * 0.24, stroke);
        }

        Icon::Video | Icon::Film => {
            let body = Rect::from_center_size(pos2(c.x - r * 0.14, c.y), vec2(s * 0.58, s * 0.54));
            painter.rect_stroke(body, CornerRadius::same(3), stroke, StrokeKind::Middle);
            let lens = vec![
                pos2(body.max.x + r * 0.04, c.y - r * 0.12),
                pos2(c.x + r * 0.78, c.y - r * 0.34),
                pos2(c.x + r * 0.78, c.y + r * 0.34),
                pos2(body.max.x + r * 0.04, c.y + r * 0.12),
            ];
            painter.add(eframe::egui::Shape::closed_line(lens, stroke));
        }

        Icon::Tweezers => {
            // Precision curved forceps / tweezer prongs meeting at bottom stem
            let stem = pos2(c.x, c.y + r * 0.72);
            let left_mid = pos2(c.x - r * 0.42, c.y + r * 0.05);
            let left_tip = pos2(c.x - r * 0.26, c.y - r * 0.68);
            let right_mid = pos2(c.x + r * 0.42, c.y + r * 0.05);
            let right_tip = pos2(c.x + r * 0.26, c.y - r * 0.68);
            painter.add(eframe::egui::Shape::line(
                vec![left_tip, left_mid, stem, right_mid, right_tip],
                stroke,
            ));
            // Small grip ticks
            painter.line_segment(
                [
                    pos2(c.x - r * 0.14, c.y + r * 0.32),
                    pos2(c.x + r * 0.14, c.y + r * 0.32),
                ],
                Stroke::new((sw * 0.8).max(1.1), color),
            );
        }

        Icon::Mirror => {
            // Vertical flip axis + two mirrored triangles
            painter.line_segment(
                [pos2(c.x, c.y - r * 0.76), pos2(c.x, c.y + r * 0.76)],
                Stroke::new(sw * 0.85, theme::with_alpha(color, 180)),
            );
            let left_tri = vec![
                pos2(c.x - r * 0.24, c.y - r * 0.50),
                pos2(c.x - r * 0.76, c.y + r * 0.46),
                pos2(c.x - r * 0.24, c.y + r * 0.46),
            ];
            let right_tri = vec![
                pos2(c.x + r * 0.24, c.y - r * 0.50),
                pos2(c.x + r * 0.76, c.y + r * 0.46),
                pos2(c.x + r * 0.24, c.y + r * 0.46),
            ];
            painter.add(eframe::egui::Shape::closed_line(left_tri, stroke));
            painter.add(eframe::egui::Shape::convex_polygon(
                right_tri,
                theme::with_alpha(color, 150),
                stroke,
            ));
        }

        Icon::Sun => {
            // Optical LED sun core + 8 crisp rays
            painter.circle_stroke(c, r * 0.34, stroke);
            for i in 0u8..8 {
                let a = f32::from(i) * TAU / 8.0;
                let (sa, ca) = a.sin_cos();
                painter.line_segment(
                    [
                        pos2(c.x + ca * r * 0.56, c.y + sa * r * 0.56),
                        pos2(c.x + ca * r * 0.84, c.y + sa * r * 0.84),
                    ],
                    stroke,
                );
            }
        }

        Icon::Zoom => {
            // Magnifying lens + handle + subtle plus
            let lens_c = pos2(c.x - r * 0.14, c.y - r * 0.14);
            let lens_r = r * 0.50;
            painter.circle_stroke(lens_c, lens_r, stroke);
            let d = 0.707;
            painter.line_segment(
                [
                    pos2(lens_c.x + d * lens_r, lens_c.y + d * lens_r),
                    pos2(c.x + r * 0.76, c.y + r * 0.76),
                ],
                Stroke::new(sw * 1.15, color),
            );
            let p = lens_r * 0.42;
            painter.line_segment(
                [pos2(lens_c.x - p, lens_c.y), pos2(lens_c.x + p, lens_c.y)],
                Stroke::new(sw * 0.85, color),
            );
            painter.line_segment(
                [pos2(lens_c.x, lens_c.y - p), pos2(lens_c.x, lens_c.y + p)],
                Stroke::new(sw * 0.85, color),
            );
        }

        Icon::Gyro => {
            // Horizon circle with inner level bar & cardinal ticks
            painter.circle_stroke(c, r * 0.66, stroke);
            painter.line_segment(
                [pos2(c.x - r * 0.40, c.y), pos2(c.x - r * 0.14, c.y)],
                stroke,
            );
            painter.line_segment(
                [pos2(c.x + r * 0.14, c.y), pos2(c.x + r * 0.40, c.y)],
                stroke,
            );
            painter.circle_filled(c, r * 0.10, color);
            for a in [0.0_f32, FRAC_PI_2, PI, -FRAC_PI_2] {
                let (sa, ca) = a.sin_cos();
                painter.line_segment(
                    [
                        pos2(c.x + ca * r * 0.66, c.y + sa * r * 0.66),
                        pos2(c.x + ca * r * 0.88, c.y + sa * r * 0.88),
                    ],
                    stroke,
                );
            }
        }

        Icon::CircleMask => {
            // Optical aperture circle inside subtle square frame
            let box_rect = Rect::from_center_size(c, Vec2::splat(s * 0.78));
            painter.rect_stroke(
                box_rect,
                CornerRadius::same(3),
                Stroke::new(sw * 0.8, theme::with_alpha(color, 130)),
                StrokeKind::Middle,
            );
            painter.circle_stroke(c, r * 0.48, stroke);
        }

        Icon::RotateCw | Icon::Refresh => {
            // Circular arrow sweeping 270 deg
            let rad = r * 0.64;
            paint_arc(painter, c, rad, -FRAC_PI_2, PI * 0.95, 18, stroke);
            // Arrowhead at top-right (-FRAC_PI_2)
            let tip = pos2(c.x + r * 0.08, c.y - rad);
            painter.line_segment([tip, pos2(tip.x - r * 0.30, tip.y - r * 0.18)], stroke);
            painter.line_segment([tip, pos2(tip.x - r * 0.24, tip.y + r * 0.24)], stroke);
        }

        Icon::Power => {
            // Classic power symbol (open ring + top stem)
            paint_arc(
                painter,
                c,
                r * 0.64,
                -FRAC_PI_2 + 0.55,
                TAU - FRAC_PI_2 - 0.55,
                18,
                stroke,
            );
            painter.line_segment(
                [pos2(c.x, c.y - r * 0.82), pos2(c.x, c.y - r * 0.12)],
                stroke,
            );
        }

        Icon::Scan => {
            // Radar concentric rings + sweep line
            painter.circle_stroke(c, r * 0.76, stroke);
            painter.circle_stroke(
                c,
                r * 0.38,
                Stroke::new(sw * 0.8, theme::with_alpha(color, 170)),
            );
            painter.line_segment([c, pos2(c.x + r * 0.56, c.y - r * 0.52)], stroke);
            painter.circle_filled(c, r * 0.12, color);
        }

        Icon::Close => {
            let d = r * 0.56;
            painter.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], stroke);
            painter.line_segment([pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)], stroke);
        }

        Icon::Copy => {
            let front =
                Rect::from_center_size(pos2(c.x + r * 0.14, c.y + r * 0.14), Vec2::splat(s * 0.52));
            painter.rect_stroke(front, CornerRadius::same(2), stroke, StrokeKind::Middle);
            let back_min = pos2(front.min.x - r * 0.32, front.min.y - r * 0.32);
            let pts = vec![
                pos2(back_min.x, front.max.y - r * 0.32),
                back_min,
                pos2(front.max.x - r * 0.32, back_min.y),
            ];
            painter.add(eframe::egui::Shape::line(pts, stroke));
        }

        Icon::Trash => {
            // Lid
            painter.line_segment(
                [
                    pos2(c.x - r * 0.64, c.y - r * 0.44),
                    pos2(c.x + r * 0.64, c.y - r * 0.44),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.24, c.y - r * 0.68),
                    pos2(c.x + r * 0.24, c.y - r * 0.68),
                ],
                stroke,
            );
            // Bin
            let bin = vec![
                pos2(c.x - r * 0.48, c.y - r * 0.44),
                pos2(c.x - r * 0.38, c.y + r * 0.70),
                pos2(c.x + r * 0.38, c.y + r * 0.70),
                pos2(c.x + r * 0.48, c.y - r * 0.44),
            ];
            painter.add(eframe::egui::Shape::line(bin, stroke));
            painter.line_segment(
                [
                    pos2(c.x - r * 0.14, c.y - r * 0.14),
                    pos2(c.x - r * 0.12, c.y + r * 0.42),
                ],
                Stroke::new(sw * 0.85, color),
            );
            painter.line_segment(
                [
                    pos2(c.x + r * 0.14, c.y - r * 0.14),
                    pos2(c.x + r * 0.12, c.y + r * 0.42),
                ],
                Stroke::new(sw * 0.85, color),
            );
        }

        Icon::Check => {
            let pts = vec![
                pos2(c.x - r * 0.60, c.y + r * 0.04),
                pos2(c.x - r * 0.14, c.y + r * 0.48),
                pos2(c.x + r * 0.64, c.y - r * 0.46),
            ];
            painter.add(eframe::egui::Shape::line(pts, Stroke::new(sw * 1.1, color)));
        }

        Icon::ChevronRight => {
            let pts = vec![
                pos2(c.x - r * 0.26, c.y - r * 0.50),
                pos2(c.x + r * 0.30, c.y),
                pos2(c.x - r * 0.26, c.y + r * 0.50),
            ];
            painter.add(eframe::egui::Shape::line(pts, stroke));
        }

        Icon::ChevronLeft => {
            let pts = vec![
                pos2(c.x + r * 0.26, c.y - r * 0.50),
                pos2(c.x - r * 0.30, c.y),
                pos2(c.x + r * 0.26, c.y + r * 0.50),
            ];
            painter.add(eframe::egui::Shape::line(pts, stroke));
        }

        Icon::ChevronDown => {
            let pts = vec![
                pos2(c.x - r * 0.50, c.y - r * 0.24),
                pos2(c.x, c.y + r * 0.30),
                pos2(c.x + r * 0.50, c.y - r * 0.24),
            ];
            painter.add(eframe::egui::Shape::line(pts, stroke));
        }

        Icon::Cpu => {
            let core = Rect::from_center_size(c, Vec2::splat(s * 0.52));
            painter.rect_stroke(core, CornerRadius::same(2), stroke, StrokeKind::Middle);
            for off in [-0.26_f32, 0.26] {
                let d = r * off;
                painter.line_segment(
                    [pos2(c.x + d, core.min.y), pos2(c.x + d, c.y - r * 0.80)],
                    stroke,
                );
                painter.line_segment(
                    [pos2(c.x + d, core.max.y), pos2(c.x + d, c.y + r * 0.80)],
                    stroke,
                );
                painter.line_segment(
                    [pos2(core.min.x, c.y + d), pos2(c.x - r * 0.80, c.y + d)],
                    stroke,
                );
                painter.line_segment(
                    [pos2(core.max.x, c.y + d), pos2(c.x + r * 0.80, c.y + d)],
                    stroke,
                );
            }
        }

        Icon::Wrench => {
            // Simple precision gear/circle + diagonal arm
            painter.circle_stroke(pos2(c.x - r * 0.26, c.y - r * 0.26), r * 0.36, stroke);
            painter.line_segment(
                [
                    pos2(c.x + r * 0.02, c.y + r * 0.02),
                    pos2(c.x + r * 0.68, c.y + r * 0.68),
                ],
                Stroke::new(sw * 1.2, color),
            );
        }

        Icon::Download => {
            painter.line_segment(
                [pos2(c.x, c.y - r * 0.68), pos2(c.x, c.y + r * 0.32)],
                stroke,
            );
            let arrow = vec![
                pos2(c.x - r * 0.38, c.y - r * 0.04),
                pos2(c.x, c.y + r * 0.36),
                pos2(c.x + r * 0.38, c.y - r * 0.04),
            ];
            painter.add(eframe::egui::Shape::line(arrow, stroke));
            painter.line_segment(
                [
                    pos2(c.x - r * 0.64, c.y + r * 0.68),
                    pos2(c.x + r * 0.64, c.y + r * 0.68),
                ],
                stroke,
            );
        }

        Icon::Bluetooth => {
            let pts = vec![
                pos2(c.x - r * 0.34, c.y - r * 0.34),
                pos2(c.x + r * 0.36, c.y + r * 0.34),
                pos2(c.x, c.y + r * 0.72),
                pos2(c.x, c.y - r * 0.72),
                pos2(c.x + r * 0.36, c.y - r * 0.34),
                pos2(c.x - r * 0.34, c.y + r * 0.34),
            ];
            painter.add(eframe::egui::Shape::line(pts, stroke));
        }

        Icon::Terminal => {
            let box_rect = Rect::from_center_size(c, vec2(s * 0.82, s * 0.68));
            painter.rect_stroke(box_rect, CornerRadius::same(3), stroke, StrokeKind::Middle);
            let prompt = vec![
                pos2(c.x - r * 0.44, c.y - r * 0.22),
                pos2(c.x - r * 0.14, c.y + r * 0.02),
                pos2(c.x - r * 0.44, c.y + r * 0.26),
            ];
            painter.add(eframe::egui::Shape::line(prompt, stroke));
            painter.line_segment(
                [
                    pos2(c.x + r * 0.04, c.y + r * 0.26),
                    pos2(c.x + r * 0.46, c.y + r * 0.26),
                ],
                stroke,
            );
        }
    }
}

/// Paints a battery glyph with proportional fill level and optional charging lightning bolt.
pub fn paint_battery_glyph(
    painter: &Painter,
    rect: Rect,
    percent: u8,
    charging: bool,
    color: Color32,
) {
    let body_w = rect.width() - 3.5;
    let body = Rect::from_min_size(rect.min, vec2(body_w, rect.height()));
    painter.rect_stroke(
        body,
        CornerRadius::same(3),
        Stroke::new(1.3, theme::with_alpha(color, 210)),
        StrokeKind::Inside,
    );

    // Positive terminal nub on right
    let nub_h = rect.height() * 0.44;
    let nub = Rect::from_min_size(
        pos2(body.max.x + 0.5, rect.center().y - nub_h * 0.5),
        vec2(2.5, nub_h),
    );
    painter.rect_filled(nub, CornerRadius::same(1), theme::with_alpha(color, 210));

    // Proportional fill bar
    let pad = 2.2;
    let inner_w = (body.width() - pad * 2.0).max(0.0);
    let fill_frac = f32::from(percent.min(100)) / 100.0;
    let fill_w = (inner_w * fill_frac).max(if percent > 0 { 2.0 } else { 0.0 });
    if fill_w > 0.0 {
        let fill_rect = Rect::from_min_size(
            pos2(body.min.x + pad, body.min.y + pad),
            vec2(fill_w, (body.height() - pad * 2.0).max(1.0)),
        );
        painter.rect_filled(fill_rect, CornerRadius::same(1), color);
    }

    // Crisp lightning bolt overlay when charging
    if charging {
        let c = body.center();
        let h = body.height() * 0.42;
        let bolt = vec![
            pos2(c.x + 1.5, c.y - h),
            pos2(c.x - 2.0, c.y + 0.5),
            pos2(c.x + 0.4, c.y + 0.5),
            pos2(c.x - 1.5, c.y + h),
        ];
        painter.add(eframe::egui::Shape::line(
            bolt,
            Stroke::new(1.6, Color32::WHITE),
        ));
    }
}

/// Paints a mini live gyro compass ring whose indicator tick rotates with `angle_deg`.
pub fn paint_gyro_dial(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    angle_deg: f32,
    color: Color32,
) {
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(1.2, theme::with_alpha(color, 110)),
    );
    let rad = (angle_deg - 90.0).to_radians();
    let (sa, ca) = rad.sin_cos();
    painter.line_segment(
        [
            pos2(center.x + ca * radius * 0.25, center.y + sa * radius * 0.25),
            pos2(center.x + ca * radius * 0.95, center.y + sa * radius * 0.95),
        ],
        Stroke::new(1.7, color),
    );
    painter.circle_filled(center, 1.5, color);
}

/// Paints the official `assets/icon.svg` logo clipped inside a circular medallion
/// with soft ambient optical glow and optional pulsing radar rings when scanning/connecting.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn paint_otoscope_emblem(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    pulse_t: f32,
    active: bool,
    logo_tex: Option<&eframe::egui::TextureHandle>,
) {
    // Soft ambient radial glow
    for (scale, alpha) in [(1.35, 10_u8), (1.08, 18), (0.85, 24)] {
        painter.circle_filled(
            center,
            radius * scale,
            Color32::from_rgba_unmultiplied(103, 232, 249, alpha),
        );
    }

    // Animated radar/pulse rings when scanning or connecting
    if active {
        for phase in [0.0_f32, 0.5] {
            let t = (pulse_t + phase).fract();
            let ring_r = radius * (0.95 + t * 0.65);
            let a = ((1.0 - t) * 130.0) as u8;
            painter.circle_stroke(
                center,
                ring_r,
                Stroke::new(1.5, Color32::from_rgba_unmultiplied(103, 232, 249, a)),
            );
        }
    }

    if let Some(tex) = logo_tex {
        // Textured circular medallion rendering the exact SVG artwork
        let mut mesh = eframe::egui::Mesh::with_texture(tex.id());
        let segments: u32 = 64;
        mesh.vertices.push(eframe::egui::epaint::Vertex {
            pos: center,
            uv: pos2(0.5, 0.5),
            color: Color32::WHITE,
        });
        for i in 0..=segments {
            let theta = (i as f32 / segments as f32) * TAU;
            let (s, c) = theta.sin_cos();
            mesh.vertices.push(eframe::egui::epaint::Vertex {
                pos: pos2(center.x + c * radius, center.y + s * radius),
                uv: pos2(0.5 + c * 0.5, 0.5 + s * 0.5),
                color: Color32::WHITE,
            });
            if i > 0 {
                mesh.indices.extend_from_slice(&[0, i, i + 1]);
            }
        }
        painter.add(eframe::egui::Shape::mesh(mesh));
    } else {
        painter.circle_filled(center, radius, Color32::from_rgb(42, 58, 74));
    }

    // Subtle crisp optical rim stroke
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(1.5, Color32::from_rgba_unmultiplied(140, 224, 246, 110)),
    );
}

/// Paints a smooth circular arc from `start_angle` to `end_angle` (radians).
#[allow(clippy::cast_precision_loss)]
pub fn paint_arc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    segments: usize,
    stroke: Stroke,
) {
    let segs = segments.max(2);
    let mut pts = Vec::with_capacity(segs + 1);
    for i in 0..=segs {
        let t = i as f32 / segs as f32;
        let a = start_angle + (end_angle - start_angle) * t;
        let (sa, ca) = a.sin_cos();
        pts.push(pos2(center.x + ca * radius, center.y + sa * radius));
    }
    painter.add(eframe::egui::Shape::line(pts, stroke));
}
