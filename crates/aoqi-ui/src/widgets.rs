//! Reusable high-craft custom painted widgets and layout primitives.

use aoqi_protocol::PerformancePreset;
use egui::{
    Align2, Button, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, Response, RichText,
    Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};

use crate::theme::ThemePalette;

/// Aoqi-style crisp royal-blue framed game panel with optional compact header bar.
pub fn card<R>(
    ui: &mut Ui,
    palette: &ThemePalette,
    title: Option<&str>,
    subtitle: Option<&str>,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    card_with_header_actions(ui, palette, title, subtitle, |_| {}, |ui, ()| add_contents(ui))
}

/// Aoqi-style game panel with inline right-aligned action controls in the title bar.
/// The return value of `header_actions` is passed into `add_contents` so header clicks
/// can cleanly mutate state without overlapping closure borrows.
pub fn card_with_header_actions<H: Default, R>(
    ui: &mut Ui,
    palette: &ThemePalette,
    title: Option<&str>,
    subtitle: Option<&str>,
    header_actions: impl FnOnce(&mut Ui) -> H,
    add_contents: impl FnOnce(&mut Ui, H) -> R,
) -> R {
    Frame::new()
        .fill(palette.card_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(9, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut header_out = H::default();
            if let Some(t) = title {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    // Subtle Aoqi gold diamond crest instead of generic SaaS vertical bar
                    let (mark_r, _) = ui.allocate_exact_size(Vec2::new(8.0, 14.0), Sense::hover());
                    let c = mark_r.center();
                    let diamond = vec![
                        Pos2::new(c.x, c.y - 3.6),
                        Pos2::new(c.x + 3.6, c.y),
                        Pos2::new(c.x, c.y + 3.6),
                        Pos2::new(c.x - 3.6, c.y),
                    ];
                    ui.painter()
                        .add(Shape::convex_polygon(diamond, palette.accent, Stroke::NONE));

                    ui.label(
                        RichText::new(t)
                            .size(12.5)
                            .strong()
                            .color(if palette.is_dark {
                                Color32::from_rgb(0xFF, 0xE6, 0xA3)
                            } else {
                                palette.text_primary
                            }),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        header_out = header_actions(ui);
                    });
                });
                if let Some(sub) = subtitle {
                    if !sub.is_empty() {
                        ui.label(RichText::new(sub).size(11.0).color(palette.text_secondary));
                    }
                }
                // Crisp hairline rule separating header from panel body
                let (line_r, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
                let y = line_r.center().y;
                ui.painter().line_segment(
                    [Pos2::new(line_r.min.x, y), Pos2::new(line_r.max.x, y)],
                    Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(
                            palette.border.r(),
                            palette.border.g(),
                            palette.border.b(),
                            150,
                        ),
                    ),
                );
                ui.add_space(2.0);
            }
            add_contents(ui, header_out)
        })
        .inner
}

/// Glowing status dot + tinted capsule badge.
pub fn status_pill(ui: &mut Ui, color: Color32, text: &str) -> Response {
    let text_galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::proportional(11.5),
        color,
    );
    let pad_x = 9.0;
    let pad_y = 4.0;
    let dot_space = 13.0;
    let desired = Vec2::new(
        pad_x * 2.0 + dot_space + text_galley.size().x,
        (text_galley.size().y + pad_y * 2.0).max(21.0),
    );
    let (rect, response) = ui.allocate_exact_size(desired, Sense::hover());

    if ui.is_rect_visible(rect) {
        let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 30);
        let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 105);
        let radius = CornerRadius::same((rect.height() * 0.5).round() as u8);
        let painter = ui.painter();
        painter.rect(
            rect,
            radius,
            bg,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );

        let dot_center = Pos2::new(rect.min.x + pad_x + 3.5, rect.center().y);
        painter.circle_filled(
            dot_center,
            5.2,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 55),
        );
        painter.circle_filled(dot_center, 3.0, color);

        let text_pos = Pos2::new(
            rect.min.x + pad_x + dot_space,
            rect.center().y - text_galley.size().y * 0.5,
        );
        painter.galley(text_pos, text_galley, color);
    }

    response
}

/// Compact tag badge without a status dot.
pub fn tag_badge(ui: &mut Ui, color: Color32, text: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(10.5), color);
    let desired = Vec2::new(galley.size().x + 12.0, (galley.size().y + 5.0).max(18.0));
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    if ui.is_rect_visible(rect) {
        let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
        let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90);
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(6),
            bg,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        painter.galley(
            Pos2::new(rect.min.x + 6.0, rect.center().y - galley.size().y * 0.5),
            galley,
            color,
        );
    }
}

/// Clean numeric KPI tile with label, prominent value, sub-caption, and accent stripe.
pub fn metric_tile(
    ui: &mut Ui,
    palette: &ThemePalette,
    label: &str,
    value: &str,
    sub: &str,
    accent: Color32,
) {
    Frame::new()
        .fill(palette.card_elevated_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 7))
        .show(ui, |ui| {
            // Always force vertical stacking so calling `metric_tile` inside any
            // horizontal container never collapses label/value/sub onto one line.
            ui.vertical(|ui| {
                ui.set_width(ui.available_width().max(64.0));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let (r, _) = ui.allocate_exact_size(Vec2::new(6.0, 6.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.0, accent);
                    ui.label(RichText::new(label).size(11.0).color(palette.text_secondary));
                });
                ui.label(
                    RichText::new(value)
                        .size(15.5)
                        .strong()
                        .color(palette.text_primary),
                );
                if !sub.is_empty() {
                    ui.label(RichText::new(sub).size(10.0).color(palette.text_muted));
                }
            });
        });
}

/// Custom `egui::Painter` smooth area + line sparkline chart with optional dashed
/// soft-limit (amber) and hard-limit (rose) threshold lines.
#[allow(clippy::too_many_arguments)]
pub fn sparkline_chart(
    ui: &mut Ui,
    palette: &ThemePalette,
    title: &str,
    values: &[f32],
    soft_line: Option<f32>,
    hard_line: Option<f32>,
    unit: &str,
    color: Color32,
) {
    Frame::new()
        .fill(palette.card_elevated_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            let latest = values.last().copied().unwrap_or(0.0);
            let peak = values
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .fold(0.0_f32, f32::max);

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(title)
                        .size(12.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("峰值 {peak:.1} {unit}"))
                            .size(10.5)
                            .color(palette.text_muted),
                    );
                    ui.label(
                        RichText::new(format!("{latest:.1} {unit}"))
                            .size(12.5)
                            .strong()
                            .color(color),
                    );
                });
            });

            ui.add_space(4.0);
            let chart_height = 68.0;
            let desired = Vec2::new(ui.available_width().max(120.0), chart_height);
            let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());

            if !ui.is_rect_visible(rect) {
                return;
            }

            let painter = ui.painter();
            let plot_bg = if palette.is_dark {
                Color32::from_rgba_unmultiplied(6, 10, 18, 170)
            } else {
                Color32::from_rgb(0xF6, 0xF9, 0xFD)
            };
            painter.rect(
                rect,
                CornerRadius::same(8),
                plot_bg,
                Stroke::new(1.0, palette.border),
                StrokeKind::Inside,
            );

            let inner = rect.shrink2(Vec2::new(6.0, 6.0));
            if inner.width() <= 4.0 || inner.height() <= 4.0 {
                return;
            }

            // Subtle horizontal guide lines
            for frac in [0.25_f32, 0.5, 0.75] {
                let y = inner.min.y + inner.height() * frac;
                painter.line_segment(
                    [Pos2::new(inner.min.x, y), Pos2::new(inner.max.x, y)],
                    Stroke::new(
                        0.6,
                        Color32::from_rgba_unmultiplied(
                            palette.border.r(),
                            palette.border.g(),
                            palette.border.b(),
                            100,
                        ),
                    ),
                );
            }

            // Determine vertical range covering data + optional soft/hard limits
            let mut y_max = peak.max(1.0);
            if let Some(s) = soft_line.filter(|v| v.is_finite() && *v > 0.0) {
                y_max = y_max.max(s * 1.05);
            }
            if let Some(h) = hard_line.filter(|v| v.is_finite() && *v > 0.0) {
                y_max = y_max.max(h * 1.08);
            }
            y_max = (y_max * 1.08).max(1.0);

            let to_y = |val: f32| -> f32 {
                let clamped = val.clamp(0.0, y_max);
                inner.max.y - (clamped / y_max) * inner.height()
            };

            // Dashed soft/hard limit lines
            if let Some(soft) = soft_line.filter(|v| v.is_finite() && *v > 0.0) {
                let y = to_y(soft);
                draw_dashed_hline(painter, inner.min.x, inner.max.x, y, palette.warning, 1.0);
                painter.text(
                    Pos2::new(inner.min.x + 2.0, (y - 2.0).max(inner.min.y + 8.0)),
                    Align2::LEFT_BOTTOM,
                    format!("软限 {soft:.0}"),
                    FontId::proportional(9.5),
                    palette.warning,
                );
            }
            if let Some(hard) = hard_line.filter(|v| v.is_finite() && *v > 0.0) {
                let y = to_y(hard);
                draw_dashed_hline(painter, inner.min.x, inner.max.x, y, palette.danger, 1.0);
                painter.text(
                    Pos2::new(inner.max.x - 2.0, (y - 2.0).max(inner.min.y + 8.0)),
                    Align2::RIGHT_BOTTOM,
                    format!("硬限 {hard:.0}"),
                    FontId::proportional(9.5),
                    palette.danger,
                );
            }

            // Collect valid finite data points
            let clean: Vec<f32> = values
                .iter()
                .copied()
                .map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 })
                .collect();

            if clean.is_empty() {
                painter.text(
                    inner.center(),
                    Align2::CENTER_CENTER,
                    "等待遥测采样...",
                    FontId::proportional(11.0),
                    palette.text_muted,
                );
                return;
            }

            let points: Vec<Pos2> = if clean.len() == 1 {
                let y = to_y(clean[0]);
                vec![Pos2::new(inner.min.x, y), Pos2::new(inner.max.x, y)]
            } else {
                let step = inner.width() / (clean.len() - 1) as f32;
                clean
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| Pos2::new(inner.min.x + step * i as f32, to_y(v)))
                    .collect()
            };

            // Soft area fill under the curve using trapezoid quads (always convex!)
            let area_fill = Color32::from_rgba_unmultiplied(
                color.r(),
                color.g(),
                color.b(),
                if palette.is_dark { 42 } else { 32 },
            );
            for pair in points.windows(2) {
                let p0 = pair[0];
                let p1 = pair[1];
                let poly = vec![
                    p0,
                    p1,
                    Pos2::new(p1.x, inner.max.y),
                    Pos2::new(p0.x, inner.max.y),
                ];
                painter.add(Shape::convex_polygon(poly, area_fill, Stroke::NONE));
            }

            // Main anti-aliased sparkline curve
            painter.add(Shape::line(points.clone(), Stroke::new(2.0, color)));

            // Glowing live end dot
            if let Some(&last_pt) = points.last() {
                painter.circle_filled(
                    last_pt,
                    5.5,
                    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 65),
                );
                painter.circle_filled(last_pt, 2.8, color);
            }
        });
}

fn draw_dashed_hline(
    painter: &egui::Painter,
    x0: f32,
    x1: f32,
    y: f32,
    color: Color32,
    width: f32,
) {
    let dash = 5.0_f32;
    let gap = 4.0_f32;
    let mut x = x0;
    let stroke = Stroke::new(width, color);
    while x < x1 {
        let seg_end = (x + dash).min(x1);
        painter.line_segment([Pos2::new(x, y), Pos2::new(seg_end, y)], stroke);
        x += dash + gap;
    }
}

/// Sleek segmented preset chip (`土豆机省电` / `轻薄本流畅` / `高清画质` / `熄屏挂机`).
pub fn preset_chip(
    ui: &mut Ui,
    palette: &ThemePalette,
    preset: PerformancePreset,
    selected: bool,
) -> Response {
    preset_chip_inner(ui, palette, preset, selected, false)
}

/// Compact topbar variant of [`preset_chip`] (`土豆机` / `流畅` / `高清` / `熄屏`).
pub fn preset_chip_compact(
    ui: &mut Ui,
    palette: &ThemePalette,
    preset: PerformancePreset,
    selected: bool,
) -> Response {
    preset_chip_inner(ui, palette, preset, selected, true)
}

fn preset_chip_inner(
    ui: &mut Ui,
    palette: &ThemePalette,
    preset: PerformancePreset,
    selected: bool,
    short_label: bool,
) -> Response {
    let label = if short_label {
        match preset {
            PerformancePreset::Potato => "省电",
            PerformancePreset::Balanced => "流畅",
            PerformancePreset::HighQuality => "高清",
            PerformancePreset::HeadlessGrind => "熄屏",
        }
    } else {
        preset.label_zh()
    };

    let accent = preset_accent(palette, preset);
    let fill = if selected {
        palette.tint_bg(accent)
    } else {
        palette.card_elevated_bg
    };
    let stroke = if selected {
        Stroke::new(1.2, accent)
    } else {
        Stroke::new(1.0, palette.border)
    };
    let text_color = if selected {
        accent
    } else {
        palette.text_secondary
    };

    let btn = Button::new(RichText::new(label).size(12.0).strong().color(text_color))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(if short_label { 46.0 } else { 68.0 }, 26.0));

    ui.add(btn).on_hover_text(preset.description_zh())
}

/// Semantic accent color associated with each performance preset.
pub fn preset_accent(palette: &ThemePalette, preset: PerformancePreset) -> Color32 {
    match preset {
        PerformancePreset::Potato => palette.success,
        PerformancePreset::Balanced => palette.accent,
        PerformancePreset::HighQuality => palette.secondary_accent,
        PerformancePreset::HeadlessGrind => palette.warning,
    }
}

/// Compact Aoqi-style beveled energy progress bar.
pub fn progress_bar_rounded(
    ui: &mut Ui,
    palette: &ThemePalette,
    fraction: f32,
    label: &str,
    color: Color32,
) {
    let frac = fraction.clamp(0.0, 1.0);
    let desired = Vec2::new(ui.available_width().max(80.0), 17.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());

    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter();
    let radius = CornerRadius::same(4);
    painter.rect(
        rect,
        radius,
        palette.canvas_bg,
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );

    if frac > 0.005 {
        let fill_w = (rect.width() * frac).max(6.0).min(rect.width());
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(
            fill_rect,
            radius,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 225),
        );
    }

    if !label.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.5),
            if frac > 0.52 {
                palette.on_accent
            } else {
                palette.text_primary
            },
        );
    }
}

/// Custom painted circular progress ring (used in Zen headless dashboard).
pub fn progress_ring(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    thickness: f32,
    fraction: f32,
    track_color: Color32,
    fill_color: Color32,
) {
    painter.circle_stroke(center, radius, Stroke::new(thickness, track_color));

    let frac = fraction.clamp(0.0, 1.0);
    if frac <= 0.001 {
        return;
    }

    let segments = ((frac * 64.0).ceil() as usize).max(4);
    let start_angle = -std::f32::consts::FRAC_PI_2;
    let total_angle = frac * std::f32::consts::TAU;
    let mut pts = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let a = start_angle + total_angle * t;
        pts.push(Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin()));
    }
    painter.add(Shape::line(pts, Stroke::new(thickness, fill_color)));
}

/// Primary Aoqi warm-gold action button.
pub fn primary_button(ui: &mut Ui, palette: &ThemePalette, text: &str) -> Response {
    ui.add(
        Button::new(RichText::new(text).size(12.0).strong().color(palette.on_accent))
            .fill(palette.accent)
            .stroke(Stroke::new(1.0, palette.accent_hover))
            .corner_radius(CornerRadius::same(5))
            .min_size(Vec2::new(66.0, 26.0)),
    )
}

/// Secondary Aoqi crystal-blue button.
pub fn secondary_button(ui: &mut Ui, palette: &ThemePalette, text: &str) -> Response {
    let fill = if palette.is_dark {
        Color32::from_rgb(0x1D, 0x42, 0x7A)
    } else {
        palette.card_elevated_bg
    };
    let stroke = if palette.is_dark {
        Color32::from_rgb(0x3D, 0x76, 0xC4)
    } else {
        palette.border
    };
    ui.add(
        Button::new(RichText::new(text).size(11.5).color(palette.text_primary))
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke))
            .corner_radius(CornerRadius::same(5))
            .min_size(Vec2::new(50.0, 24.0)),
    )
}

/// Compact inline header button (`全选`, `清空`, `+ 添加`).
pub fn mini_action_button(ui: &mut Ui, palette: &ThemePalette, text: &str) -> Response {
    let fill = if palette.is_dark {
        Color32::from_rgb(0x1C, 0x40, 0x76)
    } else {
        palette.card_elevated_bg
    };
    ui.add(
        Button::new(RichText::new(text).size(11.0).color(palette.text_primary))
            .fill(fill)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(36.0, 20.0)),
    )
}

/// Danger / stop button.
pub fn danger_button(ui: &mut Ui, palette: &ThemePalette, text: &str) -> Response {
    ui.add(
        Button::new(RichText::new(text).size(11.5).strong().color(palette.danger))
            .fill(palette.tint_bg(palette.danger))
            .stroke(Stroke::new(1.0, palette.tint_border(palette.danger)))
            .corner_radius(CornerRadius::same(5))
            .min_size(Vec2::new(52.0, 24.0)),
    )
}

/// Subtle uppercase/accented section subheader inside a card.
pub fn section_label(ui: &mut Ui, palette: &ThemePalette, text: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(text)
            .size(11.5)
            .strong()
            .color(palette.text_secondary),
    );
}

/// Ergonomic checkbox row with optional muted hover hint.
pub fn toggle_row(
    ui: &mut Ui,
    palette: &ThemePalette,
    label: &str,
    hint: Option<&str>,
    value: &mut bool,
) -> bool {
    let mut resp = ui.checkbox(
        value,
        RichText::new(label).size(12.5).color(palette.text_primary),
    );
    if let Some(h) = hint {
        resp = resp.on_hover_text(h);
    }
    resp.changed()
}

/// Format large Aoqi battle damage numbers cleanly for Chinese readability.
pub fn format_damage_zh(val: i64) -> String {
    let abs = val.unsigned_abs();
    if abs >= 100_000_000 {
        format!("{:.2}亿", val as f64 / 100_000_000.0)
    } else if abs >= 10_000 {
        format!("{:.1}万", val as f64 / 10_000.0)
    } else {
        val.to_string()
    }
}
