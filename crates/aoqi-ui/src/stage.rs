//! Central Game Stage viewport:
//! - Aspect-ratio-preserving `960:560` (or fill) embedded Flash MovieView texture
//! - Ultra-low-power **Zen 熄屏挂机仪表盘** when 0-FPS headless mode is active
//! - Loading, login and retry states driven by the root movie and browser events
//! - Non-intrusive toast banner for instant action feedback

use aoqi_protocol::{format_duration_secs, format_mb, PerformancePreset, QueueRunState};
use egui::{
    Align2, Button, CentralPanel, Color32, CornerRadius, FontId, Frame, Margin, Mesh, Painter,
    Pos2, Rect, RichText, Sense, Shape, Stroke, Ui, Vec2,
};

use crate::state::{LoginPhase, StageLoad, UiAction, UiFrameOutput, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{metric_tile, progress_ring, status_pill};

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
    let is_headless =
        view.telemetry.headless_render_paused || view.settings.performance.headless_grind_0fps;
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
        let stage_rect = snap_rect_to_physical_pixels(raw_stage_rect, ui.ctx().pixels_per_point());
        output.stage_rect = Some(stage_rect);

        if view.login_phase == LoginPhase::InProgress {
            let painter = ui.painter_at(full_rect);
            draw_sky(&painter, full_rect, palette.accent);
            if let Some(id) = state.login_backdrop {
                painter.image(id, stage_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)), Color32::WHITE);
                painter.rect_filled(stage_rect, 0., Color32::from_black_alpha(70));
            }
            let (header, content) = login_panel(stage_rect, state.login_full_page);
            painter.rect_filled(header.union(content).expand(3.), 6., palette.card_bg);
            painter.text(header.left_center() + Vec2::new(16., 0.), Align2::LEFT_CENTER,
                "百田账号登录", FontId::proportional(15.), palette.text_primary);
            painter.text(content.center(), Align2::CENTER_CENTER,
                view.login_status_text, FontId::proportional(14.), palette.text_primary);
            let toggle = if state.login_full_page { "居中显示" } else { "完整页面" };
            if welcome_button(ui, header.right_center() - Vec2::new(174., 0.), 104., toggle, palette, false) {
                state.login_full_page = !state.login_full_page;
                ui.ctx().request_repaint();
            }
            if welcome_button(ui, header.right_center() - Vec2::new(62., 0.), 108., "取消登录", palette, false) {
                output.actions.push(UiAction::CancelWebLogin);
            }
            output.stage_overlay_rects.push(full_rect);
            output.stage_hovered = false;
            return;
        }

        let login = view.login_phase != LoginPhase::Idle;
        let playing = view.world.player.logged_in
            && view.automation.socket_connected
            && view.stage_texture.is_some();
        let live_title = !playing && !is_headless && view.stage_load == StageLoad::Ready
            && state.login_backdrop.is_some()
            && matches!(view.login_phase, LoginPhase::Requested | LoginPhase::Cancelled);
        let show_welcome = !playing && login && !live_title;
        if let Some(id) = state.login_backdrop.filter(|_| live_title) {
            draw_sky(&ui.painter_at(full_rect), full_rect, palette.accent);
            ui.painter().image(id, stage_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)), Color32::WHITE);
            output.stage_overlay_rects.push(stage_rect);
        } else if show_welcome || matches!(view.stage_load, StageLoad::Failed | StageLoad::Stopped) {
            draw_welcome(ui, full_rect, palette, view, &mut output.actions);
            output.stage_overlay_rects.push(full_rect);
        } else if is_headless {
            draw_zen_headless_dashboard(ui, full_rect, palette, view, &mut output.actions);
        } else if view.stage_load == StageLoad::Loading || view.stage_texture.is_none() {
            draw_welcome(ui, full_rect, palette, view, &mut output.actions);
            output.stage_overlay_rects.push(full_rect);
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
        }

        if let Some((until, images, title)) = &state.battle_card {
            if *until > std::time::Instant::now() {
                let size = Vec2::new(stage_rect.width().min(680.) * 0.86, stage_rect.height().min(350.) * 0.84);
                let rect = Rect::from_center_size(stage_rect.center(),size);
                let p = ui.painter().with_clip_rect(rect);
                let game = &view.settings.game;
                let accent = match game.card_surface {
                    1=>Color32::from_rgb(134,214,255), 2=>Color32::from_rgb(255,175,191),
                    3=>Color32::from_rgb(255,207,121), 4=>Color32::from_rgb(100,242,186),
                    5=>Color32::from_rgb(218,179,255), 6=>Color32::from_rgb(255,125,104),
                    7=>Color32::from_rgb(225,236,255), 8=>Color32::from_rgb(255,177,232),
                    9=>Color32::from_rgb(248,238,120), _=>palette.accent,
                };
                p.rect_filled(rect, 12, Color32::from_rgb(15,30,55));
                let uv=Rect::from_min_max(Pos2::ZERO,Pos2::new(1.,1.));
                if let Some((id,dim))=images[0] {
                    let scale = (rect.size() / dim).max_elem();
                    p.image(id,Rect::from_center_size(rect.center(), dim*scale),uv,Color32::from_gray(125));
                }
                let text_area=Rect::from_min_max(rect.min,rect.right_bottom()-Vec2::new(rect.width()*0.34,0.));
                if let Some((id,dim))=images[1] {
                    let area = Rect::from_min_max(text_area.right_top(),rect.max);
                    let scale = (area.size() / dim).min_elem();
                    p.image(id,Rect::from_center_size(area.center(),dim*scale),uv,Color32::WHITE);
                } else {
                    let area = Rect::from_min_max(text_area.right_top(),rect.max);
                    let mark = p.with_clip_rect(area);
                    for radius in [72., 83., 124.] {
                        mark.circle_stroke(area.center(), radius, Stroke::new(1.,accent.gamma_multiply(0.15)));
                    }
                    for i in 0..18 {
                        let direction = Vec2::angled(i as f32 * 2.4);
                        let pos = area.center() + direction * (56. + 4.1 * i as f32);
                        mark.circle_filled(pos, if i%3==0 { 1.8 } else { 1. }, accent.gamma_multiply(0.65));
                    }
                    draw_compass(&mark,area.center(),accent);
                }
                p.rect_filled(text_area, 8, Color32::from_black_alpha(115));
                let text=p.with_clip_rect(text_area.shrink(12.));
                let base=rect.left_center()+Vec2::new(24.,0.);
                let skin=aoqi_protocol::USER_SKIN_PRESETS.iter().find(|(i,_)|*i==game.user_skin && *i>0)
                    .map_or("我的队伍",|(_,name)|*name);
                let rank=if game.ranking>0 {format!(" · 自定义段位 {}",game.ranking)}else{String::new()};
                text.text(base-Vec2::new(0.,65.),Align2::LEFT_CENTER,format!("本地名片   /   {skin}{rank}"),FontId::proportional(15.),accent);
                text.text(base-Vec2::new(0.,16.),Align2::LEFT_CENTER,title,FontId::proportional(26.),Color32::WHITE);
                text.text(base+Vec2::new(0.,23.),Align2::LEFT_CENTER,view.world.player.nickname.as_deref().unwrap_or("奥奇传说"),FontId::proportional(16.),Color32::LIGHT_GRAY);
                text.text(base+Vec2::new(0.,76.),Align2::LEFT_CENTER,"点击收起",FontId::proportional(13.),accent);
                output.stage_overlay_rects.push(rect);
                if ui.ctx().pointer_hover_pos().is_some_and(|pos| rect.contains(pos)) {
                    output.stage_hovered = false;
                }
                if ui.interact(rect,ui.scope_id().with("queue-card"),Sense::click()).clicked() {
                    state.battle_card=None;
                }
            }
        }

        // Compact translucent top-right exit chip in 1080P fullscreen cinema mode ONLY when
        // the pointer approaches the top edge (keeps the game canvas 100% unobstructed during play).
        let mut exit_chip_visible = false;
        if state.fullscreen_cinema
            && !is_headless
            && full_rect.width() > 220.0
            && full_rect.height() > 80.0
        {
            let pointer_pos = ui
                .ctx()
                .pointer_hover_pos()
                .or_else(|| ui.ctx().pointer_interact_pos());
            let near_top_edge =
                pointer_pos.is_some_and(|p| full_rect.contains(p) && p.y <= full_rect.min.y + 84.0);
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

        if let Some(page) = view.external_page {
            let top = if exit_chip_visible || view.toast_message.is_some() {
                84.0
            } else {
                12.0
            };
            let width = (full_rect.width() - 16.0).min(492.0);
            let rect = Rect::from_center_size(
                full_rect.center_top() + Vec2::new(0.0, top + 34.0),
                Vec2::new(width, 68.0),
            );
            ui.painter().rect_filled(rect, 12, palette.card_bg);
            ui.painter().rect_stroke(
                rect,
                12,
                Stroke::new(1.0, palette.border_strong),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                rect.min + Vec2::new(14.0, 18.0),
                Align2::LEFT_CENTER,
                format!("{} · 请求打开网页", page.label),
                FontId::proportional(14.0),
                palette.text_primary,
            );
            ui.push_id(("external-page", page.id), |ui| {
                let source = Rect::from_min_max(
                    rect.min + Vec2::new(14.0, 32.0),
                    rect.max - Vec2::new(218.0, 8.0),
                );
                ui.put(
                    source,
                    egui::Label::new(
                        RichText::new(page.origin)
                            .size(13.0)
                            .color(palette.text_secondary),
                    )
                    .truncate(),
                )
                .on_hover_text(page.origin);
                let right = rect.right_center();
                for (x, w, label, accept) in [
                    (150.0, 118.0, "浏览器打开", true),
                    (46.0, 68.0, "忽略", false),
                ] {
                    if welcome_button(ui, right - Vec2::new(x, 0.0), w, label, palette, accept) {
                        output.actions.push(UiAction::RespondToExternalPage {
                            id: page.id,
                            accept,
                        });
                    }
                }
            });
            output.stage_overlay_rects.push(rect);
            if ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|p| rect.contains(p))
            {
                output.stage_hovered = false;
            }
        }

        if view.stage_load == StageLoad::Closed && !playing && !login && !is_headless {
            let rect = Rect::from_min_size(
                full_rect.left_bottom() + Vec2::new(12., -56.),
                Vec2::new(310., 42.),
            );
            ui.painter().rect_filled(rect, 12, palette.card_bg);
            ui.painter().text(rect.left_center() + Vec2::new(14., 0.), Align2::LEFT_CENTER,
                "游戏暂未开放 · 请稍后刷新", FontId::proportional(14.), palette.text_primary);
            let button = Rect::from_center_size(rect.right_center() - Vec2::new(54., 0.), Vec2::new(92., 28.));
            if ui.put(button, Button::new("重新检查")).clicked() {
                output.actions.push(UiAction::ReloadMovie);
            }
            output.stage_overlay_rects.push(rect);
            if ui.ctx().pointer_hover_pos().is_some_and(|pos| rect.contains(pos)) {
                output.stage_hovered = false;
            }
        }

        // The web-login movie renders a blank stage. Its cached loader artwork
        // stays local and is never used after login.
        if live_title {
            let cancelled = view.login_phase == LoginPhase::Cancelled;
            // Keep the baked-in update headline and weekly event text readable.
            let center = stage_rect.center_bottom() - Vec2::new(0., stage_rect.height() * 0.21);
            let width = if cancelled { 156. } else { 296. };
            let strip = Rect::from_center_size(center, Vec2::new(width, 52.));
            ui.painter().rect_filled(strip, 13, Color32::from_rgba_unmultiplied(9, 23, 45, 238));
            if cancelled {
                if welcome_button(ui, center, 138., "重新登录", palette, false) {
                    output.actions.push(UiAction::OpenWebLogin(view.pending_login_url.map(str::to_owned)));
                }
            } else {
                draw_login_buttons(ui, center, palette, view, &mut output.actions);
            }
            output.stage_overlay_rects.push(strip);
            if ui.ctx().pointer_hover_pos().is_some_and(|pos| strip.contains(pos)) {
                output.stage_hovered = false;
            }
        }

        // Keep an active player's view unobstructed when switching browser sessions.
        if playing
            && view.stage_load == StageLoad::Ready
            && login
            && view.login_phase != LoginPhase::Cancelled
        {
            let rect = Rect::from_center_size(
                full_rect.center_bottom() - Vec2::new(0.0, 32.0),
                Vec2::new(300.0, 44.0),
            );
            ui.painter().rect_filled(rect, 10, palette.card_bg);
            draw_login_buttons(ui, rect.center(), palette, view, &mut output.actions);
            output.stage_overlay_rects.push(rect);
            if ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|p| rect.contains(p))
            {
                output.stage_hovered = false;
            }
        }
    });
}

/// The WebView2 HWND occupies only this region. Keep the Rust cancel button accessible.
pub fn login_panel(stage: Rect, full: bool) -> (Rect, Rect) {
    let (w, h) = if full { (960., 560.) } else { (520., 400.) };
    let scale = (stage.width() / w).min((stage.height() - 44.).max(0.) / h).min(if full { 1.5 } else { 1. });
    let width = w * scale;
    let height = stage.height().min(h * scale + 44.);
    let panel = Rect::from_center_size(stage.center(), Vec2::new(width, height));
    let split = panel.top() + 44_f32.min(height);
    let mut header = panel;
    header.max.y = split;
    let mut content = panel;
    content.min.y = split;
    (header, content)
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
        Color32::from_rgba_unmultiplied(
            palette.accent.r(),
            palette.accent.g(),
            palette.accent.b(),
            14,
        ),
    );
    painter.circle_stroke(
        c,
        190.0,
        Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(
                palette.border.r(),
                palette.border.g(),
                palette.border.b(),
                90,
            ),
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
                    status_pill(ui, palette.success, "熄屏模式 · 游戏画面暂停");
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("游戏画面渲染已安全暂停")
                            .size(18.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(if view.automation.socket_connected {
                            "已连接游戏服务器，可在辅助工具中查看任务进度"
                        } else {
                            "未连接游戏服务器，请恢复画面并检查登录状态"
                        })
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
                        let mem_str =
                            format!("{} MB", format_mb(view.telemetry.memory.private_bytes));
                        let uptime_str = format_duration_secs(view.telemetry.uptime_secs);
                        let runs_str = format!(
                            "{} 胜 / {} 场",
                            view.automation.queue.total_wins, view.automation.queue.total_runs
                        );

                        metric_tile(
                            &mut cols[0],
                            palette,
                            "实时内存",
                            &mem_str,
                            "私有提交",
                            palette.success,
                        );
                        metric_tile(
                            &mut cols[1],
                            palette,
                            "已运行时长",
                            &uptime_str,
                            "客户端",
                            palette.accent,
                        );
                        metric_tile(
                            &mut cols[2],
                            palette,
                            "刷关统计",
                            &runs_str,
                            "队列累计",
                            palette.warning,
                        );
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

fn compute_zen_progress(
    palette: &ThemePalette,
    view: &UiViewData<'_>,
) -> (f32, String, String, Color32) {
    let q = &view.automation.queue;
    if q.state == QueueRunState::Running || q.state == QueueRunState::Paused {
        let frac = if q.target_repeat > 0 {
            q.current_repeat as f32 / q.target_repeat as f32
        } else {
            0.0
        };
        let stage = q.current_stage_name.as_deref().unwrap_or("刷关队列执行中");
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
            } else if d.completed == d.total && d.failed == 0 {
                "一键日常已完成".to_owned()
            } else {
                format!("日常已停止，成功 {} 项，失败 {} 项", d.completed, d.failed)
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

/// No game assets are required before the first successful load. Paint a static sky
/// and layered ridges, keeping the center clear for the current action and status.
fn draw_sky(painter: &Painter, area: Rect, accent: Color32) {
    let at = |x: f32, y: f32| area.min + area.size() * Vec2::new(x, y);
    let mut sky = Mesh::default();
    for (y, color) in [
        (0.0, Color32::from_rgb(6, 13, 35)),
        (0.48, Color32::from_rgb(21, 48, 91)),
        (0.82, Color32::from_rgb(43, 100, 147)),
        (1.0, Color32::from_rgb(95, 156, 184)),
    ] {
        let i = sky.vertices.len() as u32;
        sky.colored_vertex(at(0.0, y), color);
        sky.colored_vertex(at(1.0, y), color);
        if i > 0 {
            sky.add_triangle(i - 2, i - 1, i);
            sky.add_triangle(i - 1, i + 1, i);
        }
    }
    painter.add(sky);
    // Deterministic positions avoid flicker and never require an animation timer.
    for i in 1..=88 {
        let x = (i * 71 % 97) as f32 / 97.0;
        let y = ((i * i * 13 + i * 5) % 83) as f32 / 100.0;
        if (x - 0.5).abs() < 0.22 && y > 0.12 {
            continue;
        }
        let star = at(x, y);
        painter.circle_filled(
            star,
            0.6 + 0.3 * (i % 4) as f32,
            Color32::from_white_alpha(105),
        );
        if i % 9 == 0 {
            for d in [Vec2::new(4.0, 0.0), Vec2::new(0.0, 6.0)] {
                painter.line_segment(
                    [star - d, star + d],
                    Stroke::new(1.0, accent.gamma_multiply(0.7)),
                );
            }
        }
    }
    for (layer, color) in [
        Color32::from_rgb(27, 63, 107),
        Color32::from_rgb(17, 41, 78),
        Color32::from_rgb(9, 24, 52),
    ]
    .into_iter()
    .enumerate()
    {
        let mut ridge = Mesh::default();
        for i in 0..=20 {
            let x = i as f32 / 20.0;
            let noise = ((i * 17 + layer * 11 + i * layer * 7) % 13) as f32 / 120.0;
            let y = 0.90 - (x - 0.5).abs() * 0.50 - noise + layer as f32 * 0.085;
            let j = ridge.vertices.len() as u32;
            ridge.colored_vertex(at(x, y.min(1.0)), color);
            ridge.colored_vertex(at(x, 1.0), color);
            if j > 0 {
                ridge.add_triangle(j - 2, j, j - 1);
                ridge.add_triangle(j, j + 1, j - 1);
            }
        }
        painter.add(ridge);
    }
}

fn draw_compass(painter: &Painter, center: Pos2, accent: Color32) {
    let line = Stroke::new(1.0, accent.gamma_multiply(0.6));
    painter.circle_filled(center, 47.0, accent.gamma_multiply(0.08));
    painter.circle_stroke(center, 47.0, line);
    painter.circle_stroke(center, 39.0, line);
    for i in 0..16 {
        let dir = Vec2::angled(i as f32 * std::f32::consts::TAU / 16.0);
        painter.line_segment([center + dir * 44.0, center + dir * 47.0], line);
        if i % 2 == 0 {
            let length = if i % 4 == 0 { 35.0 } else { 21.0 };
            let side = dir.rot90() * 8.0;
            painter.add(Shape::convex_polygon(
                vec![center + dir * length, center + side, center - side],
                accent,
                Stroke::NONE,
            ));
        }
    }
    painter.circle_filled(center, 6.0, Color32::from_rgb(13, 34, 70));
    painter.circle_filled(center, 3.0, Color32::WHITE);
}

fn draw_welcome(
    ui: &mut Ui,
    area: Rect,
    palette: &ThemePalette,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let painter = ui.painter_at(area);
    draw_sky(&painter, area, palette.accent);
    let center = area.center();
    let compact = area.height() < 420.0;
    let title_y = if compact { -64.0 } else { -12.0 };
    if !compact {
        draw_compass(&painter, center - Vec2::new(0.0, 106.0), palette.accent);
    }
    let (title, description, retry) = match view.stage_load {
        StageLoad::Failed => (
            "游戏加载失败",
            "请检查网络连接，或在日志中查看错误详情",
            Some(("重新加载", UiAction::ReloadMovie)),
        ),
        StageLoad::Stopped => (
            "游戏已停止",
            "启动游戏后可继续登录",
            Some(("启动游戏", UiAction::StartEngine)),
        ),
        _ => match view.login_phase {
            LoginPhase::Requested => ("奥奇传说", "通过百田、QQ 或微信登录，完成后返回游戏", None),
            LoginPhase::InProgress => ("等待登录", view.login_status_text, None),
            LoginPhase::Cancelled => ("登录已取消", "可以重新登录或重新加载游戏", None),
            LoginPhase::Failed if view.login_status_text == "登录等待超时" => (
                "登录等待超时", "请重新登录，并在 10 分钟内完成认证", None,
            ),
            LoginPhase::Failed => ("登录未完成", view.login_status_text, None),
            LoginPhase::Idle => (
                "奥奇传说",
                "正在加载游戏资源…",
                Some(("重新加载", UiAction::ReloadMovie)),
            ),
        },
    };
    let title_center = center + Vec2::new(0.0, title_y);
    painter.text(
        title_center,
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(32.0),
        Color32::WHITE,
    );
    painter.text(
        title_center + Vec2::new(0.0, 44.0),
        Align2::CENTER_CENTER,
        description,
        FontId::proportional(14.0),
        Color32::from_rgb(208, 228, 255),
    );
    let buttons = title_center + Vec2::new(0.0, 100.0);
    if let Some((label, action)) = retry {
        if welcome_button(
            ui,
            buttons,
            154.0,
            label,
            palette,
            view.stage_load != StageLoad::Loading,
        ) {
            actions.push(action);
        }
    } else {
        draw_login_buttons(ui, buttons, palette, view, actions);
    }
}

fn draw_login_buttons(
    ui: &mut Ui,
    center: Pos2,
    palette: &ThemePalette,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let cancelled = view.login_phase == LoginPhase::Cancelled;
    let retry = cancelled || view.login_phase == LoginPhase::Failed;
    let label = if retry {
        "重新登录"
    } else {
        "账号登录"
    };
    if welcome_button(
        ui,
        center - Vec2::new(60.0, 0.0),
        154.0,
        label,
        palette,
        true,
    ) {
        actions.push(UiAction::OpenWebLogin(
            view.pending_login_url.map(str::to_owned),
        ));
    }
    let label = if cancelled {
        "重新加载"
    } else {
        "取消登录"
    };
    if welcome_button(
        ui,
        center + Vec2::new(83.0, 0.0),
        108.0,
        label,
        palette,
        false,
    ) {
        actions.push(if cancelled {
            UiAction::ReloadMovie
        } else {
            UiAction::CancelWebLogin
        });
    }
}

fn welcome_button(
    ui: &mut Ui,
    center: Pos2,
    width: f32,
    label: &str,
    palette: &ThemePalette,
    primary: bool,
) -> bool {
    let fill = if primary {
        palette.accent
    } else {
        Color32::from_rgb(17, 40, 74)
    };
    let border = if primary {
        palette.accent_hover
    } else {
        Color32::from_rgb(88, 132, 183)
    };
    let text = if primary {
        palette.on_accent
    } else {
        Color32::WHITE
    };
    ui.put(
        Rect::from_center_size(center, Vec2::new(width, 38.0)),
        Button::new(RichText::new(label).size(14.0).strong().color(text))
            .fill(fill)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(8),
    )
    .clicked()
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
