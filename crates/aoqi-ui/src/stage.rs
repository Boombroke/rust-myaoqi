//! Central Game Stage viewport:
//! - Aspect-ratio-preserving `960:560` (or fill) embedded Flash MovieView texture
//! - Ultra-low-power **Zen 熄屏挂机仪表盘** when 0-FPS headless mode is active
//! - Non-blocking floating glass banner when SWF triggers `showWebLogin`
//! - Non-intrusive toast banner for instant action feedback

use aoqi_protocol::{format_duration_secs, format_mb, EngineState, PerformancePreset, QueueRunState};
use egui::{
    Align, Align2, Button, CentralPanel, Color32, CornerRadius, FontId, Frame, Layout, Margin,
    Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::state::{UiAction, UiFrameOutput, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    metric_tile, primary_button, progress_ring, secondary_button, status_pill,
};

/// Official Aoqi Flash stage native aspect ratio (`960 / 560`).
pub const STAGE_ASPECT_RATIO: f32 = 960.0 / 560.0;

/// Compute the centered aspect-ratio-preserving (or fill) stage rectangle inside
/// `available` with an explicit outer `padding` (use `0.0` for edge-to-edge
/// 1080p cinema fullscreen).
pub fn compute_stage_rect_with_padding(available: Rect, fill_mode: bool, padding: f32) -> Rect {
    let padded = if padding > 0.0 {
        available.shrink(padding)
    } else {
        available
    };
    if padded.width() <= 16.0 || padded.height() <= 16.0 {
        return available;
    }
    if fill_mode {
        return padded;
    }

    let avail_aspect = padded.width() / padded.height();
    let (w, h) = if avail_aspect > STAGE_ASPECT_RATIO {
        let h = padded.height();
        (h * STAGE_ASPECT_RATIO, h)
    } else {
        let w = padded.width();
        (w, w / STAGE_ASPECT_RATIO)
    };
    Rect::from_center_size(padded.center(), Vec2::new(w, h))
}

/// Compute the centered aspect-ratio-preserving (or fill) stage rectangle inside
/// `available` with standard 6px windowed padding.
pub fn compute_stage_rect(available: Rect, fill_mode: bool) -> Rect {
    compute_stage_rect_with_padding(available, fill_mode, 6.0)
}

/// Build the subtle top-left live stage resolution + enhancement indicator when
/// HD output (`stage_width >= 1280`), CAS sharpening (`enhance`), or 60-FPS
/// frame interpolation (`frame_interp > 0`) is active.
pub fn format_stage_enhance_badge(
    stage_width: u32,
    stage_height: u32,
    enhance: bool,
    frame_interp: i32,
    target_fps: u32,
) -> Option<String> {
    let hd_active = stage_width >= 1280 && stage_height > 0;
    let interp_active = frame_interp > 0;
    if !hd_active && !enhance && !interp_active {
        return None;
    }

    let mut parts: Vec<String> = Vec::with_capacity(3);
    if stage_width > 0 && stage_height > 0 {
        parts.push(format!("{stage_width}×{stage_height}"));
    } else if enhance {
        parts.push("1080P".to_owned());
    }
    if enhance {
        parts.push("CAS".to_owned());
    }
    let fps = target_fps.max(30);
    if frame_interp >= 2 {
        parts.push(format!("{fps}帧·高动态"));
    } else if frame_interp == 1 {
        parts.push(format!("{fps}帧"));
    }
    Some(parts.join(" · "))
}

/// Snaps a logical `egui::Rect` onto exact physical display pixel boundaries
/// using `pixels_per_point` so the 1:1 native Flash texture never suffers
/// sub-pixel bilinear filtering blur on HiDPI Windows 11 monitors.
pub fn snap_rect_to_physical_pixels(rect: Rect, pixels_per_point: f32) -> Rect {
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.1 {
        pixels_per_point
    } else {
        1.0
    };
    let min_x = (rect.min.x * ppp).round() / ppp;
    let min_y = (rect.min.y * ppp).round() / ppp;
    let max_x = ((rect.max.x * ppp).round() / ppp).max(min_x + 1.0 / ppp);
    let max_y = ((rect.max.y * ppp).round() / ppp).max(min_y + 1.0 / ppp);
    Rect::from_min_max(Pos2::new(min_x, min_y), Pos2::new(max_x, max_y))
}

pub fn draw_stage(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    output: &mut UiFrameOutput,
) {
    let is_headless = view.telemetry.headless_render_paused
        || view.settings.performance.headless_grind_0fps;
    // Pure seamless black backdrop during live gameplay so the game feels like a native
    // full-bleed desktop game with zero colored UI borders or margins around the stage.
    let stage_fill = if !is_headless && view.stage_texture.is_some() {
        Color32::BLACK
    } else {
        palette.stage_bg
    };
    let frame = Frame::new()
        .fill(stage_fill)
        .stroke(Stroke::NONE)
        .inner_margin(Margin::same(0));

    CentralPanel::default().frame(frame).show(ui, |ui| {
        let full_rect = ui.available_rect_before_wrap();
        // Zero outer padding/borders around the game viewport — pure edge-to-edge immersion.
        let padding = 0.0;
        let raw_stage_rect =
            compute_stage_rect_with_padding(full_rect, state.stage_fill_mode, padding);
        let stage_rect =
            snap_rect_to_physical_pixels(raw_stage_rect, ui.ctx().pixels_per_point());
        output.stage_rect = Some(stage_rect);

        if is_headless {
            draw_zen_headless_dashboard(ui, full_rect, palette, view, &mut output.actions);
        } else if let Some(tex_id) = view.stage_texture {
            // Paint live 1:1 pixel-aligned embedded wgpu Flash texture with ZERO UI stroke/outline.
            let painter = ui.painter();
            painter.image(
                tex_id,
                stage_rect,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );

            // Track accurate pointer hover over the live Flash stage
            let resp = ui.allocate_rect(stage_rect, Sense::hover());
            output.stage_hovered = resp.hovered();
        } else {
            draw_standby_stage(ui, stage_rect, palette, state, view, &mut output.actions);
        }

        // Compact translucent top-right exit chip in 1080P fullscreen cinema mode ONLY when
        // the pointer approaches the top edge (keeps the game canvas 100% unobstructed during play).
        let mut exit_chip_visible = false;
        if state.fullscreen_cinema && !is_headless && full_rect.width() > 220.0 && full_rect.height() > 80.0 {
            let pointer_pos = ui
                .ctx()
                .pointer_hover_pos()
                .or_else(|| ui.ctx().pointer_interact_pos());
            let near_top_edge = pointer_pos
                .is_some_and(|p| full_rect.contains(p) && p.y <= full_rect.min.y + 84.0);
            if near_top_edge {
                exit_chip_visible = true;
                let exit_rect = Rect::from_min_size(
                    Pos2::new(full_rect.max.x - 142.0, full_rect.min.y + 10.0),
                    Vec2::new(130.0, 26.0),
                );
                output.stage_overlay_rects.push(exit_rect);
                let near_exit = pointer_pos.is_some_and(|p| exit_rect.expand(24.0).contains(p));
                let bg_alpha = if near_exit { 228 } else { 172 };
                let border_color = if near_exit {
                    palette.secondary_accent
                } else {
                    palette.tint_border(palette.secondary_accent)
                };

                ui.scope_builder(egui::UiBuilder::new().max_rect(exit_rect), |ui| {
                    let resp = ui
                        .add(
                            Button::new(
                                RichText::new("退出全屏 (F11)")
                                    .size(11.0)
                                    .strong()
                                    .color(Color32::from_rgb(0xEE, 0xF4, 0xFF)),
                            )
                            .fill(Color32::from_rgba_unmultiplied(12, 18, 32, bg_alpha))
                            .stroke(Stroke::new(1.0, border_color))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(124.0, 24.0)),
                        )
                        .on_hover_text("退出全屏影院模式并返回控制界面 (快捷键 F11)");
                    if resp.hovered() || pointer_pos.is_some_and(|p| exit_rect.contains(p)) {
                        output.stage_hovered = false;
                    }
                    if resp.clicked() {
                        state.fullscreen_cinema = false;
                        output.actions.push(UiAction::ToggleFullscreen1080p);
                    }
                });
            }
        }

        // Floating toast notification at top-right of stage
        if let Some(toast) = view.toast_message.filter(|s| !s.trim().is_empty()) {
            let toast_y_offset = if exit_chip_visible { 44.0 } else { 12.0 };
            draw_toast_overlay(ui, full_rect, palette, toast, toast_y_offset);
        }

        // Non-blocking translucent glass banner when SWF invokes `showWebLogin`
        if let Some(login_url) = view.pending_login_url {
            let banner_rect = draw_web_login_banner(
                ui,
                full_rect,
                palette,
                login_url,
                view.login_status_text,
                &mut output.actions,
            );
            output.stage_overlay_rects.push(banner_rect);
            if ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|p| banner_rect.contains(p))
            {
                output.stage_hovered = false;
            }
        }
    });
}

fn draw_zen_headless_dashboard(
    ui: &mut Ui,
    area: Rect,
    palette: &ThemePalette,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Subtle radial glow rings in the serene obsidian background
    let painter = ui.painter();
    let c = area.center();
    painter.circle_filled(
        c,
        190.0,
        Color32::from_rgba_unmultiplied(palette.accent.r(), palette.accent.g(), palette.accent.b(), 14),
    );
    painter.circle_stroke(
        c,
        190.0,
        Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(palette.border.r(), palette.border.g(), palette.border.b(), 90),
        ),
    );

    let card_w = area.width().min(500.0).max(260.0);
    let card_h = area.height().min(410.0).max(240.0);
    let card_rect = Rect::from_center_size(c, Vec2::new(card_w, card_h));

    ui.scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                palette.card_bg.r(),
                palette.card_bg.g(),
                palette.card_bg.b(),
                238,
            ))
            .stroke(Stroke::new(1.2, palette.border_strong))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    status_pill(
                        ui,
                        palette.success,
                        "Zen 熄屏挂机模式 · 0% GPU 画面渲染",
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("游戏画面渲染已安全暂停")
                            .size(18.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new("AVM2 引擎、网络心跳与自动化任务仍在后台全速稳定运行")
                            .size(12.0)
                            .color(palette.text_secondary),
                    );

                    ui.add_space(12.0);

                    // Compute live Daily or Queue progress for the central ring
                    let (ring_frac, ring_title, ring_sub, ring_color) =
                        compute_zen_progress(palette, view);

                    let (ring_rect, _) =
                        ui.allocate_exact_size(Vec2::new(112.0, 112.0), Sense::hover());
                    if ui.is_rect_visible(ring_rect) {
                        let p = ui.painter();
                        let rc = ring_rect.center();
                        progress_ring(
                            p,
                            rc,
                            46.0,
                            7.0,
                            ring_frac,
                            palette.card_elevated_bg,
                            ring_color,
                        );
                        p.text(
                            Pos2::new(rc.x, rc.y - 7.0),
                            Align2::CENTER_CENTER,
                            format!("{:.0}%", ring_frac * 100.0),
                            FontId::proportional(20.0),
                            palette.text_primary,
                        );
                        p.text(
                            Pos2::new(rc.x, rc.y + 13.0),
                            Align2::CENTER_CENTER,
                            &ring_title,
                            FontId::proportional(10.5),
                            palette.text_secondary,
                        );
                    }

                    if !ring_sub.is_empty() {
                        ui.label(
                            RichText::new(ring_sub)
                                .size(11.5)
                                .color(palette.text_secondary),
                        );
                    }

                    ui.add_space(12.0);

                    // Live 3-KPI telemetry strip
                    ui.columns(3, |cols| {
                        let mem_str = format!("{} MB", format_mb(view.telemetry.memory.private_bytes));
                        let uptime_str = format_duration_secs(view.telemetry.uptime_secs);
                        let runs_str = format!(
                            "{} 胜 / {} 场",
                            view.automation.queue.total_wins, view.automation.queue.total_runs
                        );

                        metric_tile(&mut cols[0], palette, "实时内存", &mem_str, "私有提交", palette.success);
                        metric_tile(&mut cols[1], palette, "已运行时长", &uptime_str, "稳定挂机", palette.accent);
                        metric_tile(&mut cols[2], palette, "刷关统计", &runs_str, "队列累计", palette.warning);
                    });

                    ui.add_space(14.0);

                    if ui
                        .add(
                            Button::new(
                                RichText::new("恢复画面渲染")
                                    .size(14.0)
                                    .strong()
                                    .color(palette.on_accent),
                            )
                            .fill(palette.accent)
                            .stroke(Stroke::new(1.0, palette.accent_hover))
                            .corner_radius(CornerRadius::same(10))
                            .min_size(Vec2::new(200.0, 36.0)),
                        )
                        .clicked()
                    {
                        view.settings.performance.headless_grind_0fps = false;
                        if view.settings.performance.preset == PerformancePreset::HeadlessGrind {
                            view.settings.apply_preset(PerformancePreset::Balanced);
                        }
                        actions.push(UiAction::SetHeadlessRenderPause(false));
                    }
                });
            });
    });
}

fn compute_zen_progress(palette: &ThemePalette, view: &UiViewData<'_>) -> (f32, String, String, Color32) {
    let q = &view.automation.queue;
    if q.state == QueueRunState::Running || q.state == QueueRunState::Paused {
        let frac = if q.target_repeat > 0 {
            q.current_repeat as f32 / q.target_repeat as f32
        } else {
            0.0
        };
        let stage = q
            .current_stage_name
            .as_deref()
            .unwrap_or("刷关队列执行中");
        return (
            frac,
            format!("{}/{} 次", q.current_repeat, q.target_repeat),
            format!("当前阶段：{stage} · {}", q.last_message),
            palette.warning,
        );
    }

    let d = &view.automation.daily;
    if d.active || d.total > 0 {
        let frac = if d.total > 0 {
            d.completed as f32 / d.total as f32
        } else {
            0.0
        };
        return (
            frac,
            format!("{}/{} 项", d.completed, d.total),
            if d.paused {
                "一键日常已暂停".to_owned()
            } else if d.active {
                "一键日常正在后台执行".to_owned()
            } else {
                "一键日常已完成".to_owned()
            },
            palette.success,
        );
    }

    (
        1.0,
        "节能待命".to_owned(),
        "可随时在右侧启动「一键日常」或「刷关队列」".to_owned(),
        palette.accent,
    )
}

fn draw_standby_stage(
    ui: &mut Ui,
    stage_rect: Rect,
    palette: &ThemePalette,
    _state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let painter = ui.painter();
    painter.rect(
        stage_rect,
        CornerRadius::same(10),
        Color32::from_rgb(0x09, 0x0F, 0x1D),
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );

    let card_w = stage_rect.width().min(460.0).max(240.0);
    let card_h = stage_rect.height().min(290.0).max(200.0);
    let box_rect = Rect::from_center_size(stage_rect.center(), Vec2::new(card_w, card_h));

    ui.scope_builder(egui::UiBuilder::new().max_rect(box_rect), |ui| {
        Frame::new()
            .fill(palette.card_bg)
            .stroke(Stroke::new(1.0, palette.border_strong))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let state_color = match view.telemetry.state {
                        EngineState::Running => palette.success,
                        EngineState::Starting | EngineState::Restarting => palette.warning,
                        EngineState::Failed => palette.danger,
                        EngineState::Stopped => palette.text_secondary,
                    };
                    status_pill(
                        ui,
                        state_color,
                        &format!("引擎状态：{}", view.telemetry.state.label_zh()),
                    );

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("奥奇传说 · 纯 Rust 轻量化客户端")
                            .size(17.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(view.hardware.summary_zh())
                            .size(11.5)
                            .color(palette.text_secondary),
                    );

                    if !view.telemetry.gpu_adapter_name.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "图形后端：{} · {}",
                                view.telemetry.gpu_backend, view.telemetry.gpu_adapter_name
                            ))
                            .size(11.0)
                            .color(palette.text_muted),
                        );
                    }

                    if !view.telemetry.last_message.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(&view.telemetry.last_message)
                                .size(11.5)
                                .color(palette.accent),
                        );
                    }
                    if let Some(err) = view.telemetry.last_error.as_deref() {
                        ui.label(RichText::new(err).size(11.5).color(palette.danger));
                    }

                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        let start_label = match view.telemetry.state {
                            EngineState::Running => "重载游戏画面",
                            _ => "启动纯 Rust 引擎",
                        };
                        if primary_button(ui, palette, start_label).clicked() {
                            if view.telemetry.state == EngineState::Running {
                                actions.push(UiAction::ReloadMovie);
                            } else {
                                actions.push(UiAction::StartEngine);
                            }
                        }

                        if secondary_button(ui, palette, "一键官方登录").clicked() {
                            actions.push(UiAction::OpenWebLogin(None));
                        }

                        if secondary_button(ui, palette, "重启引擎").clicked() {
                            actions.push(UiAction::RestartEngine);
                        }
                    });
                });
            });
    });
}

fn draw_toast_overlay(
    ui: &mut Ui,
    area: Rect,
    palette: &ThemePalette,
    message: &str,
    top_offset: f32,
) {
    let w = area.width().min(360.0).max(160.0);
    let toast_rect = Rect::from_min_size(
        Pos2::new(area.max.x - w - 14.0, area.min.y + top_offset),
        Vec2::new(w, 34.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(toast_rect), |ui| {
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                palette.card_bg.r(),
                palette.card_bg.g(),
                palette.card_bg.b(),
                242,
            ))
            .stroke(Stroke::new(1.0, palette.accent))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 7))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.5, palette.accent);
                    ui.label(
                        RichText::new(message)
                            .size(12.0)
                            .color(palette.text_primary),
                    );
                });
            });
    });
}

fn draw_web_login_banner(
    ui: &mut Ui,
    area: Rect,
    palette: &ThemePalette,
    login_url: &str,
    status_text: &str,
    actions: &mut Vec<UiAction>,
) -> Rect {
    let banner_w = (area.width() - 28.0).clamp(260.0, 680.0);
    let banner_h = 84.0;
    let banner_rect = Rect::from_center_size(
        Pos2::new(area.center().x, area.max.y - banner_h * 0.5 - 14.0),
        Vec2::new(banner_w, banner_h),
    );

    ui.scope_builder(egui::UiBuilder::new().max_rect(banner_rect), |ui| {
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                palette.card_bg.r(),
                palette.card_bg.g(),
                palette.card_bg.b(),
                244,
            ))
            .stroke(Stroke::new(1.4, palette.accent))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        status_pill(ui, palette.accent, "官方登录请求");
                        ui.label(
                            RichText::new(
                                "官方登录窗口已触发 · 点击一键完成百田/QQ/微信登录（登完自动销毁浏览器释放内存）",
                            )
                            .size(12.0)
                            .strong()
                            .color(palette.text_primary),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let caption = if !status_text.trim().is_empty() {
                            status_text.to_owned()
                        } else {
                            format!("目标地址：{login_url}")
                        };
                        ui.label(
                            RichText::new(caption)
                                .size(11.0)
                                .color(palette.text_secondary),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if secondary_button(ui, palette, "取消登录").clicked() {
                                actions.push(UiAction::CancelWebLogin);
                            }
                            if primary_button(ui, palette, "一键打开官方登录").clicked() {
                                actions.push(UiAction::OpenWebLogin(Some(login_url.to_owned())));
                            }
                        });
                    });
                });
            });
    });

    banner_rect
}
