//! Adaptive 38-point game toolbar.

use aoqi_protocol::{format_mb, PerformancePreset};
use egui::{
    Align, Button, Color32, CornerRadius, Frame, Layout, Margin, Panel, Pos2, RichText, Sense,
    Shape, Stroke, StrokeKind, Ui, Vec2,
};

use crate::state::{UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{compact_name, preset_chip_compact, status_pill};

/// Fixed logical height of the slim immersive top toolbar.
pub const TOPBAR_HEIGHT: f32 = 38.0;

pub fn draw_topbar(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Borderless sides & top — only a clean subtle hairline separating the top bar from the game.
    let frame = Frame::new()
        .fill(palette.topbar_bg)
        .stroke(Stroke::NONE)
        .inner_margin(Margin::symmetric(10, 4));

    let resp = Panel::top("aoqi_topbar")
        .exact_size(TOPBAR_HEIGHT)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            let avail_w = ui.available_width();
            let is_wide = avail_w >= 1320.0;
            // Width here excludes both 10-point panel margins. Keep the core
            // actions accessible even at the supported minimum window width.
            let is_medium = avail_w >= 920.0;
            let show_theme_name = avail_w >= 1040.0;
            let show_account = is_wide || (avail_w >= 1100.0 && !state.dev_mode);

            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = if is_wide { 6.0 } else { 4.0 };

                // 1. Brand emblem (custom vector diamond crest + title)
                draw_brand_emblem(ui, palette);
                ui.label(
                    RichText::new("奥奇传说")
                        .size(14.0)
                        .strong()
                        .color(if palette.is_dark {
                            Color32::from_rgb(0xFF, 0xE6, 0xA3)
                        } else {
                            palette.text_primary
                        }),
                ).on_hover_ui(|ui| {
                    ui.strong("主窗口帧表现");
                    ui.label(pacing_text(view.telemetry));
                });

                // 2. Active account pill (auto-compacts on narrow windows to prevent collisions)
                if show_account {
                    let (acc_label, acc_logged) = active_account_display(view);
                    let acc_color = if acc_logged {
                        palette.success
                    } else {
                        palette.text_secondary
                    };
                    status_pill(ui, acc_color, &compact_name(&acc_label))
                        .on_hover_text(format!("{acc_label}\n在辅助工具的「设置」中切换账号或独立多开"));
                    draw_vertical_divider(ui, palette);
                }

                // 3. 4-mode Hardware Preset segmented switcher
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(3, 2))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for preset in PerformancePreset::ALL {
                            let selected = view.settings.performance.preset == preset;
                            if preset_chip_compact(ui, palette, preset, selected).clicked() {
                                view.settings.apply_preset(preset);
                                actions.push(UiAction::ApplyPreset(preset));
                            }
                        }
                    });

                // 4. Quick 1x..10x speed pill
                draw_speed_pill(ui, palette, view, actions);

                // 5. Right-aligned controls + live RAM & FPS micro-metrics
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = if is_wide { 5.0 } else { 4.0 };
                    let chip_min_w = if is_medium { 42.0 } else { 36.0 };

                    // Fullscreen cinema mode chip
                    if toolbar_chip_button(
                        ui,
                        palette,
                        "全屏",
                        state.fullscreen_cinema,
                        palette.secondary_accent,
                        chip_min_w,
                    )
                    .on_hover_text("切换全屏影院模式 (快捷键 F11)")
                    .clicked()
                    {
                        state.fullscreen_cinema = !state.fullscreen_cinema;
                        actions.push(UiAction::ToggleFullscreen1080p);
                    }

                    // Detached automation window / sidebar toggle (F2)
                    let (sidebar_text, sidebar_active, sidebar_tip) =
                        if state.detached_control_window {
                            if view.settings.display.sidebar_collapsed {
                                ("辅助工具", false, "打开独立分离的辅助控制窗口 (快捷键 F2)")
                            } else {
                                ("辅助已开", true, "隐藏或切换独立辅助控制窗口 (快捷键 F2)")
                            }
                        } else if view.settings.display.sidebar_collapsed {
                            (
                                if is_medium { "« 辅助面板" } else { "« 面板" },
                                true,
                                "展开或收起右侧辅助面板 (快捷键 F2)",
                            )
                        } else {
                            ("收起 »", false, "展开或收起右侧辅助面板 (快捷键 F2)")
                        };
                    if toolbar_chip_button(
                        ui,
                        palette,
                        sidebar_text,
                        sidebar_active,
                        palette.accent,
                        if state.detached_control_window {
                            58.0
                        } else {
                            chip_min_w
                        },
                    )
                    .on_hover_text(sidebar_tip)
                    .clicked()
                    {
                        view.settings.display.sidebar_collapsed =
                            !view.settings.display.sidebar_collapsed;
                        actions.push(UiAction::ToggleSidebar);
                    }

                    // Theme cycler button with live accent color swatch dot
                    let cur_theme = view.settings.display.theme;
                    let theme_label = if show_theme_name {
                        format!("   {}", cur_theme.label_zh())
                    } else {
                        "   ".to_owned()
                    };
                    let theme_resp = toolbar_chip_button(
                        ui,
                        palette,
                        &theme_label,
                        false,
                        palette.secondary_accent,
                        if show_theme_name { 44.0 } else { 28.0 },
                    )
                    .on_hover_text(format!(
                        "当前主题：{} · 点击切换 星蓝鎏金 / 晴空琉璃 / 深海星夜",
                        cur_theme.label_zh()
                    ));
                    let swatch_x = if show_theme_name {
                        theme_resp.rect.min.x + 11.0
                    } else {
                        theme_resp.rect.center().x
                    };
                    ui.painter().circle_filled(
                        Pos2::new(swatch_x, theme_resp.rect.center().y),
                        4.2,
                        palette.accent,
                    );
                    if theme_resp.clicked() {
                        let next = ThemePalette::next_theme(cur_theme);
                        view.settings.display.theme = next;
                        actions.push(UiAction::SetTheme(next));
                    }

                    // Screenshot button
                    if toolbar_chip_button(ui, palette, "截图", false, palette.accent, chip_min_w)
                        .on_hover_text(if view.settings.display.hide_launcher_windows_on_capture {
                            "仅保存游戏画面到日志目录的 screenshots 文件夹"
                        } else {
                            "保存主窗口和工具栏到日志目录的 screenshots 文件夹"
                        })
                        .clicked()
                    {
                        actions.push(UiAction::CaptureScreenshot);
                    }

                    // MyPura quick utility: Windowless 0-FPS Zen toggle ("无窗口" / "恢复窗口")
                    let is_headless = view.settings.performance.headless_grind_0fps
                        || view.telemetry.headless_render_paused;
                    if is_medium
                        && toolbar_chip_button(
                            ui,
                            palette,
                            if is_headless { "恢复窗口" } else { "无窗口" },
                            is_headless,
                            palette.warning,
                            chip_min_w,
                        )
                        .on_hover_text("暂停或恢复游戏画面渲染，后台任务仍可执行")
                        .clicked()
                    {
                        let next = !is_headless;
                        view.settings.performance.headless_grind_0fps = next;
                        actions.push(UiAction::SetHeadlessRenderPause(next));
                    }

                    // MyPura quick utility: Clear stuck loading spinner ("消除卡圈")
                    if toolbar_chip_button(
                        ui,
                        palette,
                        if is_medium { "消卡圈" } else { "消圈" },
                        false,
                        palette.warning,
                        chip_min_w,
                    )
                    .on_hover_text("尝试关闭卡住的游戏加载提示")
                    .clicked()
                    {
                        actions.push(UiAction::ClearLoadingSpinner);
                    }

                    // Quick reload SWF ("刷新")
                    if is_medium
                        && toolbar_chip_button(ui, palette, "刷新", false, palette.secondary_accent, chip_min_w)
                            .on_hover_text("刷新重登游戏画面")
                            .clicked()
                    {
                        actions.push(UiAction::ReloadMovie);
                    }

                    // Topmost pin toggle (shown when space permits; always available in settings)
                    if is_medium {
                        let topmost = view.settings.game.topmost;
                        if toolbar_chip_button(
                            ui,
                            palette,
                            if topmost { "已置顶" } else { "置顶" },
                            topmost,
                            palette.warning,
                            chip_min_w,
                        )
                        .on_hover_text("切换窗口置顶固定")
                        .clicked()
                        {
                            let next = !topmost;
                            view.settings.game.topmost = next;
                            actions.push(UiAction::SetTopmost(next));
                        }
                    }

                    // Mute toggle
                    let muted = view.settings.display.muted;
                    if toolbar_chip_button(
                        ui,
                        palette,
                        if muted { "静音" } else { "声音" },
                        muted,
                        palette.danger,
                        chip_min_w,
                    )
                    .on_hover_text("一键静音或恢复游戏音频")
                    .clicked()
                    {
                        let next = !muted;
                        view.settings.display.muted = next;
                        actions.push(UiAction::SetMuted(next));
                    }

                    // Live RAM & FPS micro-metrics capsule (developer mode only)
                    if state.dev_mode && ui.available_width() >= 124.0 {
                        draw_telemetry_pill(ui, palette, view, is_wide, is_medium);
                    }
                });
            });
        });

    // Subtle 1px bottom hairline only (no left/right/top outer UI stroke)
    let r = resp.response.rect;
    ui.painter().line_segment(
        [Pos2::new(r.min.x, r.max.y - 0.5), Pos2::new(r.max.x, r.max.y - 0.5)],
        Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(
                palette.border.r(),
                palette.border.g(),
                palette.border.b(),
                120,
            ),
        ),
    );
}

fn draw_brand_emblem(ui: &mut Ui, palette: &ThemePalette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let c = rect.center();
    let r = 9.5;
    painter.circle_filled(c, r, palette.tint_bg(palette.accent));
    painter.circle_stroke(c, r, Stroke::new(1.2, palette.accent));

    // Crisp inner diamond star emblem
    let diamond = vec![
        Pos2::new(c.x, c.y - 5.2),
        Pos2::new(c.x + 5.2, c.y),
        Pos2::new(c.x, c.y + 5.2),
        Pos2::new(c.x - 5.2, c.y),
    ];
    painter.add(Shape::convex_polygon(diamond, palette.accent, Stroke::NONE));
    painter.circle_filled(c, 2.0, palette.on_accent);
}

fn draw_vertical_divider(ui: &mut Ui, palette: &ThemePalette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(4.0, 20.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let x = rect.center().x;
        ui.painter().line_segment(
            [Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)],
            Stroke::new(1.0, palette.border),
        );
    }
}

fn draw_speed_pill(
    ui: &mut Ui,
    palette: &ThemePalette,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let speed = view.settings.performance.speed.clamp(1, 10);
    let accent = if speed > 1 {
        palette.secondary_accent
    } else {
        palette.text_secondary
    };

    Frame::new()
        .fill(palette.card_elevated_bg)
        .stroke(Stroke::new(
            1.0,
            if speed > 1 {
                palette.tint_border(accent)
            } else {
                palette.border
            },
        ))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(4, 2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;

            if ui
                .add(
                    Button::new(RichText::new("-").size(12.0).strong().color(palette.text_secondary))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .min_size(Vec2::new(18.0, 22.0)),
                )
                .on_hover_text("降低游戏倍速")
                .clicked()
                && speed > 1
            {
                let next = speed - 1;
                view.settings.performance.speed = next;
                actions.push(UiAction::SetSpeed(next));
            }

            if ui
                .add(
                    Button::new(RichText::new(format!("{speed}x")).size(12.0).strong().color(accent))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .min_size(Vec2::new(30.0, 22.0)),
                )
                .on_hover_text("点击循环切换常用倍速 (1x / 2x / 3x / 5x / 8x / 10x)")
                .clicked()
            {
                let next = match speed {
                    1 => 2,
                    2 => 3,
                    3..=4 => 5,
                    5..=7 => 8,
                    8..=9 => 10,
                    _ => 1,
                };
                view.settings.performance.speed = next;
                actions.push(UiAction::SetSpeed(next));
            }

            if ui
                .add(
                    Button::new(RichText::new("+").size(12.0).strong().color(palette.text_secondary))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .min_size(Vec2::new(18.0, 22.0)),
                )
                .on_hover_text("提高游戏倍速 (最高 10x)")
                .clicked()
                && speed < 10
            {
                let next = speed + 1;
                view.settings.performance.speed = next;
                actions.push(UiAction::SetSpeed(next));
            }
        });
}

fn pacing_text(t: &aoqi_protocol::TelemetrySnapshot) -> String {
    let p = &t.present;
    if p.interval_count == 0 {
        return "等待游戏窗口呈现连续帧".to_owned();
    }
    format!(
        "近 {:.1} 秒 · {} 个呈现间隔\n主窗口提交 {:.1} FPS · 舞台更新 {:.1} FPS · SWF 重绘 {:.1} FPS\n呈现间隔 P95 {:.1} / P99 {:.1} / 最长 {:.1} ms\n超过 50 ms 共 {} 次，其中超过 100 ms 共 {} 次\n按主窗口提交时间统计，包含重复帧，无法测量显示器实际刷新",
        p.elapsed_ms / 1000.0, p.interval_count, p.present_fps, p.output_fps, p.swf_fps,
        p.p95_ms, p.p99_ms, p.max_ms, p.over_50_ms, p.over_100_ms
    )
}

fn draw_telemetry_pill(
    ui: &mut Ui,
    palette: &ThemePalette,
    view: &UiViewData<'_>,
    is_wide: bool,
    is_medium: bool,
) {
    let mem_bytes = view.telemetry.memory.private_bytes;
    let soft_bytes = view.settings.soft_bytes();
    let hard_bytes = view.settings.hard_bytes();

    let health_color = if mem_bytes >= hard_bytes && hard_bytes > 0 {
        palette.danger
    } else if mem_bytes >= soft_bytes && soft_bytes > 0 {
        palette.warning
    } else {
        palette.success
    };

    let mem_str = format_mb(mem_bytes);
    let mem_mb_f = mem_bytes as f64 / (1024.0 * 1024.0);
    let is_paused =
        view.telemetry.headless_render_paused || view.settings.performance.headless_grind_0fps;
    let (text, pill_w) = if is_wide {
        let fps_str = if is_paused {
            "熄屏 0 FPS".to_owned()
        } else {
            format!("{:.0} FPS", view.telemetry.fps)
        };
        (format!("{mem_str} MB · {fps_str}"), 164.0)
    } else if is_medium {
        let fps_str = if is_paused {
            "0 FPS".to_owned()
        } else {
            format!("{:.0} FPS", view.telemetry.fps)
        };
        (format!("{:.0}M · {fps_str}", mem_mb_f), 118.0)
    } else {
        let mem_short = if mem_mb_f >= 1000.0 {
            format!("{:.1}G", mem_mb_f / 1024.0)
        } else {
            format!("{:.0}M", mem_mb_f)
        };
        let fps_short = if is_paused {
            "0F".to_owned()
        } else {
            format!("{:.0}F", view.telemetry.fps)
        };
        (format!("{mem_short}·{fps_short}"), 90.0)
    };

    let t = view.telemetry;
    let res_str = if t.stage_width > 0 && t.stage_height > 0 {
        format!("{}×{}", t.stage_width, t.stage_height)
    } else {
        "未初始化".to_owned()
    };
    let slope_tag = if t.ram_slope_mb_per_min.abs() <= 2.0 {
        "稳态"
    } else if t.ram_slope_mb_per_min > 2.0 {
        "偏高"
    } else {
        "回落"
    };

    let tooltip = format!(
        "私有内存 {} MB (软限 {} MB / 硬限 {} MB)\n工作集 {} MB · 内存斜率 {}\n{}\n最近 120 帧内的引擎耗时 Avg {:.1} / P95 {:.1} / P99 {:.1} ms\n输出分辨率 {}\nGPU 纹理 {} 张 ({} MB)\n状态 {}",
        mem_str,
        view.settings.memory.soft_limit_mb,
        view.settings.memory.hard_limit_mb,
        format_mb(t.memory.working_set_bytes),
        if t.ram_slope_samples < 10 { "采样中".to_owned() }
        else { format!("{:+.1} MB/min ({slope_tag})", t.ram_slope_mb_per_min) },
        pacing_text(t),
        t.frame_time_avg_ms,
        t.frame_time_p95_ms,
        t.frame_time_p99_ms,
        res_str,
        t.gpu_textures,
        format_mb(t.gpu_texture_bytes),
        t.state.label_zh(),
    );

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(pill_w, 24.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(12),
            palette.tint_bg(health_color),
            Stroke::new(1.0, palette.tint_border(health_color)),
            StrokeKind::Inside,
        );
        let dot = Pos2::new(rect.min.x + 10.0, rect.center().y);
        painter.circle_filled(dot, 3.2, health_color);
        painter.text(
            Pos2::new(rect.min.x + 18.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::monospace(11.0),
            palette.text_primary,
        );
    }
    resp.on_hover_text(tooltip);
}

fn toolbar_chip_button(
    ui: &mut Ui,
    palette: &ThemePalette,
    label: &str,
    active: bool,
    active_color: Color32,
    min_width: f32,
) -> egui::Response {
    let fill = if active {
        palette.tint_bg(active_color)
    } else {
        palette.card_elevated_bg
    };
    let stroke = if active {
        Stroke::new(1.0, palette.tint_border(active_color))
    } else {
        Stroke::new(1.0, palette.border)
    };
    let text_color = if active {
        active_color
    } else {
        palette.text_primary
    };

    ui.add(
        Button::new(RichText::new(label).size(12.5).color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(7))
            .min_size(Vec2::new(min_width, 25.0)),
    )
}

fn active_account_display(view: &UiViewData<'_>) -> (String, bool) {
    if let Some(nick) = view
        .world
        .player
        .nickname
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return (nick.to_owned(), view.world.player.logged_in && view.automation.socket_connected);
    }
    if let Some(acc) = view
        .settings
        .accounts
        .iter()
        .find(|a| a.id == view.settings.active_account_id)
    {
        return (
            acc.display_name.clone(),
            view.world.player.logged_in && view.automation.socket_connected,
        );
    }
    ("默认账号".to_owned(), view.world.player.logged_in)
}
