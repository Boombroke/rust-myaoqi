//! Tab 1 — 性能与引擎 (Performance, Hardware Auto-Tune, Live Telemetry,
//! Low-Spec Turbo, Memory Guard, Engine Backend & Quick Commands).

use aoqi_protocol::{
    format_duration_secs, format_mb, EngineBackendKind, EngineState, GraphicsBackendPref,
    PerformancePreset, StageQualityPref,
};
use egui::{
    Button, ComboBox, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Slider, Stroke, Ui,
    Vec2,
};

use crate::state::{UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, danger_button, metric_tile, preset_chip, primary_button, secondary_button,
    section_label, sparkline_chart, status_pill, toggle_row,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // 1. Hardware Auto-Detect & Engine Status Card
    card(
        ui,
        palette,
        Some("硬件自适应与运行状态"),
        Some(&view.hardware.summary_zh()),
        |ui| {
            let state_color = match view.telemetry.state {
                EngineState::Running => palette.success,
                EngineState::Starting | EngineState::Restarting => palette.warning,
                EngineState::Failed => palette.danger,
                EngineState::Stopped => palette.text_muted,
            };

            ui.horizontal_wrapped(|ui| {
                status_pill(ui, state_color, view.telemetry.state.label_zh());
                if let Some(pid) = view.telemetry.pid {
                    status_pill(ui, palette.text_secondary, &format!("PID {pid}"));
                }
                status_pill(
                    ui,
                    palette.accent,
                    &format!("运行 {}", format_duration_secs(view.telemetry.uptime_secs)),
                );
            });

            if !view.telemetry.gpu_adapter_name.is_empty() {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!(
                        "当前显卡：{} ({})",
                        view.telemetry.gpu_adapter_name, view.telemetry.gpu_backend
                    ))
                    .size(11.5)
                    .color(palette.text_secondary),
                );
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for preset in PerformancePreset::ALL {
                    let selected = view.settings.performance.preset == preset;
                    if preset_chip(ui, palette, preset, selected).clicked() {
                        view.settings.apply_preset(preset);
                        actions.push(UiAction::ApplyPreset(preset));
                    }
                }
            });

            ui.add_space(3.0);
            ui.label(
                RichText::new(view.settings.performance.preset.description_zh())
                    .size(11.5)
                    .color(palette.text_secondary),
            );

            if view.settings.performance.preset != view.hardware.recommended_preset {
                ui.add_space(4.0);
                if secondary_button(
                    ui,
                    palette,
                    &format!("一键恢复本机推荐 ({})", view.hardware.recommended_preset.label_zh()),
                )
                .clicked()
                {
                    let rec = view.hardware.recommended_preset;
                    view.settings.apply_preset(rec);
                    actions.push(UiAction::ApplyPreset(rec));
                }
            }
        },
    );

    ui.add_space(8.0);

    // 2. Live Telemetry Sparklines & KPI Tiles
    card(
        ui,
        palette,
        Some("实时资源遥测"),
        Some("低开销环形缓冲区实时监控私有内存、帧率与资源缓存命中率"),
        |ui| {
            let priv_mb = format_mb(view.telemetry.memory.private_bytes);
            let peak_mb = format_mb(view.telemetry.memory.peak_private_bytes);
            let fps_val = if view.telemetry.headless_render_paused {
                "0 (熄屏)".to_owned()
            } else {
                format!("{:.1}", view.telemetry.fps)
            };
            let total_cache = view.telemetry.cache_hits + view.telemetry.cache_misses;
            let hit_rate = if total_cache > 0 {
                format!(
                    "{:.0}%",
                    (view.telemetry.cache_hits as f64 / total_cache as f64) * 100.0
                )
            } else {
                "—".to_owned()
            };

            ui.columns(3, |cols| {
                metric_tile(
                    &mut cols[0],
                    palette,
                    "私有内存",
                    &format!("{priv_mb} MB"),
                    &format!("峰值 {peak_mb} MB"),
                    palette.accent,
                );
                metric_tile(
                    &mut cols[1],
                    palette,
                    "实时帧率",
                    &fps_val,
                    &format!(
                        "目标 {} · {}x",
                        view.settings.performance.target_fps, view.settings.performance.speed
                    ),
                    palette.success,
                );
                metric_tile(
                    &mut cols[2],
                    palette,
                    "缓存命中",
                    &hit_rate,
                    &format!("{} MB", format_mb(view.telemetry.cache_bytes)),
                    palette.secondary_accent,
                );
            });

            ui.add_space(6.0);
            draw_telemetry_submetrics(ui, palette, view);

            ui.add_space(6.0);
            sparkline_chart(
                ui,
                palette,
                "私有内存曲线",
                view.ram_series,
                Some(view.settings.memory.soft_limit_mb as f32),
                Some(view.settings.memory.hard_limit_mb as f32),
                "MB",
                palette.accent,
            );

            ui.add_space(6.0);
            sparkline_chart(
                ui,
                palette,
                "渲染帧率曲线",
                view.fps_series,
                None,
                None,
                "FPS",
                palette.success,
            );
        },
    );

    ui.add_space(8.0);

    // 3. Low-Spec Turbo & Graphics Tuning Card
    card(
        ui,
        palette,
        Some("低配加速与图形调优"),
        Some("老核显 / 4GB 内存专属减负选项，所有开关即时下发引擎"),
        |ui| {
            if toggle_row(
                ui,
                palette,
                "1080P 超分锐化 (CAS · enhance)",
                Some("开启对比度自适应锐化，显著提升 1080P 下矢量线条与精灵文字清晰度"),
                &mut view.settings.display.enhance,
            ) {
                actions.push(UiAction::SetEnhance(view.settings.display.enhance));
            }

            draw_frame_interp_selector(ui, palette, view, actions);
            ui.add_space(2.0);

            if toggle_row(
                ui,
                palette,
                "精简粒子与冗余特效 (slim_effects)",
                Some("关闭多余背景粒子与高耗滤镜，显著降低 CPU/GPU 负载"),
                &mut view.settings.performance.slim_effects,
            ) {
                actions.push(UiAction::SetSlimEffects(
                    view.settings.performance.slim_effects,
                ));
            }

            if toggle_row(
                ui,
                palette,
                "窗口后台自动休眠降帧",
                Some("窗口最小化或切到后台时自动降至低帧率，省电降温"),
                &mut view.settings.performance.background_sleep,
            ) {
                actions.push(UiAction::SetBackgroundSleep(
                    view.settings.performance.background_sleep,
                ));
            }

            if toggle_row(
                ui,
                palette,
                "舞台铺满窗口 (关闭则保持 960×560 原比例)",
                Some("开启后画面铺满整个舞台区域；关闭则以 1:1 像素对齐保持 960×560 原比例居中"),
                &mut state.stage_fill_mode,
            ) {}

            if toggle_row(
                ui,
                palette,
                "优先使用低功耗核显 (low_power_gpu)",
                Some("笔记本避免唤醒独显风扇，大幅降低整机发热（重启生效）"),
                &mut view.settings.performance.low_power_gpu,
            ) {
                actions.push(UiAction::SetLowPowerGpu(
                    view.settings.performance.low_power_gpu,
                ));
            }

            if toggle_row(
                ui,
                palette,
                "熄屏 0-FPS 零显卡挂机模式",
                Some("暂停游戏画面 GPU 提交，保持底层 Flash 逻辑与挂机全速运行"),
                &mut view.settings.performance.headless_grind_0fps,
            ) {
                actions.push(UiAction::SetHeadlessRenderPause(
                    view.settings.performance.headless_grind_0fps,
                ));
            }

            ui.add_space(4.0);
            Grid::new("aoqi_perf_grid")
                .num_columns(2)
                .spacing(Vec2::new(10.0, 6.0))
                .show(ui, |ui| {
                    ui.label("画面质量");
                    let cur_q = view.settings.performance.quality;
                    ComboBox::from_id_salt("combo_stage_quality")
                        .width(152.0)
                        .selected_text(cur_q.label_zh())
                        .show_ui(ui, |ui| {
                            for q in StageQualityPref::ALL {
                                if ui
                                    .selectable_value(
                                        &mut view.settings.performance.quality,
                                        q,
                                        q.label_zh(),
                                    )
                                    .changed()
                                {
                                    actions.push(UiAction::SetQuality(q));
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("图形渲染后端");
                    let cur_g = view.settings.performance.graphics_backend;
                    ComboBox::from_id_salt("combo_graphics_backend")
                        .width(152.0)
                        .selected_text(cur_g.label_zh())
                        .show_ui(ui, |ui| {
                            for g in GraphicsBackendPref::ALL {
                                if ui
                                    .selectable_value(
                                        &mut view.settings.performance.graphics_backend,
                                        g,
                                        g.label_zh(),
                                    )
                                    .changed()
                                {
                                    actions.push(UiAction::SetGraphicsBackend(g));
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("目标帧率 (FPS)");
                    if ui
                        .add(
                            Slider::new(&mut view.settings.performance.target_fps, 0..=120)
                                .suffix(" FPS"),
                        )
                        .changed()
                    {
                        actions.push(UiAction::SetTargetFps(
                            view.settings.performance.target_fps,
                        ));
                    }
                    ui.end_row();

                    ui.label("后台降帧上限");
                    ui.add(
                        Slider::new(&mut view.settings.performance.background_fps, 0..=60)
                            .suffix(" FPS"),
                    );
                    ui.end_row();

                    ui.label("定期 GC 间隔");
                    ui.add(
                        DragValue::new(&mut view.settings.performance.gc_interval_secs)
                            .range(5..=600)
                            .suffix(" 秒"),
                    );
                    ui.end_row();

                    ui.label("游戏音量");
                    ui.horizontal(|ui| {
                        let mut vol_pct = (view.settings.display.volume * 100.0).round() as i32;
                        if ui
                            .add(Slider::new(&mut vol_pct, 0..=100).suffix("%"))
                            .changed()
                        {
                            let v = (vol_pct as f32 / 100.0).clamp(0.0, 1.0);
                            view.settings.display.volume = v;
                            actions.push(UiAction::SetVolume(v));
                        }
                    });
                    ui.end_row();
                });
        },
    );

    ui.add_space(8.0);

    // 4. Memory Guard & Engine Controls Card
    card(
        ui,
        palette,
        Some("内存守护与引擎控制"),
        Some("超过软限自动整理工作集与触发 GC，超过硬限自动平滑熔断重启"),
        |ui| {
            Grid::new("aoqi_mem_guard_grid")
                .num_columns(2)
                .spacing(Vec2::new(10.0, 6.0))
                .show(ui, |ui| {
                    ui.label("内存软限 (清理)");
                    ui.add(
                        Slider::new(&mut view.settings.memory.soft_limit_mb, 256..=8192)
                            .suffix(" MB"),
                    );
                    ui.end_row();

                    ui.label("内存硬限 (重启)");
                    let min_hard = view.settings.memory.soft_limit_mb.saturating_add(128);
                    if view.settings.memory.hard_limit_mb < min_hard {
                        view.settings.memory.hard_limit_mb = min_hard;
                    }
                    ui.add(
                        Slider::new(&mut view.settings.memory.hard_limit_mb, min_hard..=12288)
                            .suffix(" MB"),
                    );
                    ui.end_row();
                });

            toggle_row(
                ui,
                palette,
                "超软限自动整理内存",
                Some("调用 Windows 工作集裁剪并通知 AVM2 垃圾回收"),
                &mut view.settings.memory.trim_on_soft,
            );
            toggle_row(
                ui,
                palette,
                "超硬限自动熔断重启",
                Some("防止长时间挂机内存泄漏卡死整机"),
                &mut view.settings.memory.auto_restart,
            );

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if primary_button(ui, palette, "整理内存 / 触发GC").clicked() {
                    actions.push(UiAction::TriggerGcAndTrim);
                }
                if secondary_button(ui, palette, "重启引擎").clicked() {
                    actions.push(UiAction::RestartEngine);
                }
                if secondary_button(ui, palette, "重载 SWF").clicked() {
                    actions.push(UiAction::ReloadMovie);
                }
                if view.telemetry.state == EngineState::Stopped {
                    if secondary_button(ui, palette, "启动引擎").clicked() {
                        actions.push(UiAction::StartEngine);
                    }
                } else if danger_button(ui, palette, "停止引擎").clicked() {
                    actions.push(UiAction::StopEngine);
                }
            });

            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "累计恢复重启：{} 次（当前窗口 {} 次）",
                    view.telemetry.total_restarts, view.telemetry.restarts_in_window
                ))
                .size(11.0)
                .color(palette.text_muted),
            );
        },
    );

    ui.add_space(8.0);

    // 5. Engine Backend & Quick Automation Commands Card
    card(
        ui,
        palette,
        Some("引擎后端与快捷指令"),
        Some("默认采用纯 Rust Flash 引擎，亦支持一键切换官方 H5 备用后端"),
        |ui| {
            ui.horizontal(|ui| {
                ui.label("运行后端");
                let cur_b = view.settings.engine.backend;
                ComboBox::from_id_salt("combo_engine_backend")
                    .selected_text(cur_b.label_zh())
                    .show_ui(ui, |ui| {
                        for b in [
                            EngineBackendKind::RustFlash,
                            EngineBackendKind::H5Fallback,
                            EngineBackendKind::Mock,
                        ] {
                            if ui
                                .selectable_value(&mut view.settings.engine.backend, b, b.label_zh())
                                .changed()
                            {
                                actions.push(UiAction::SwitchEngineBackend(b));
                            }
                        }
                    });
            });

            section_label(ui, palette, "快捷指令直发");
            let quick_cmds = [
                ("daily.rewards", "领取活跃奖励"),
                ("daily.tree", "一键收果树"),
                ("mail.claim_all", "领取全部邮件"),
                ("task.refresh", "刷新任务列表"),
                ("arena.refresh", "刷新竞技场"),
            ];
            ui.horizontal_wrapped(|ui| {
                for (kind, label) in quick_cmds {
                    if secondary_button(ui, palette, label).clicked() {
                        actions.push(UiAction::SubmitQuickCommand {
                            kind: kind.to_owned(),
                            label: label.to_owned(),
                        });
                    }
                }
            });

            if view.automation.queued > 0 || view.automation.busy {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "指令队列：{} 条待执行 · 已完成 {} / 失败 {}",
                            view.automation.queued,
                            view.automation.completed,
                            view.automation.failed
                        ))
                        .size(11.5)
                        .color(palette.text_secondary),
                    );
                    if danger_button(ui, palette, "清空队列").clicked() {
                        actions.push(UiAction::CancelQueuedCommands);
                    }
                });
            }
        },
    );
}

fn draw_telemetry_submetrics(ui: &mut Ui, palette: &ThemePalette, view: &UiViewData<'_>) {
    let t = view.telemetry;
    let slope = t.ram_slope_mb_per_min;
    let (slope_color, slope_badge, slope_hint) = if slope <= 2.0 && slope >= -2.0 {
        (
            palette.success,
            "稳态零泄漏",
            "内存斜率处于稳态零泄漏区间 (|斜率| ≤ 2.0 MB/分)",
        )
    } else if slope < -2.0 {
        (
            palette.success,
            "回落释放中",
            "内存正在平稳回收下降，无增长泄漏风险",
        )
    } else {
        (
            palette.warning,
            "斜率偏高",
            "内存增长斜率超过 2.0 MB/分，建议留意或触发 GC 整理",
        )
    };
    let gpu_mb = format_mb(t.gpu_texture_bytes);

    Frame::new()
        .fill(palette.card_elevated_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 3.0;

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(format!(
                        "帧耗时 Avg {:.1} / P95 {:.1} / P99 {:.1} ms",
                        t.frame_time_avg_ms, t.frame_time_p95_ms, t.frame_time_p99_ms
                    ))
                    .size(11.0)
                    .monospace()
                    .color(palette.text_secondary),
                );
                if t.stage_width > 0 && t.stage_height > 0 {
                    ui.label(
                        RichText::new(format!("· {}×{}", t.stage_width, t.stage_height))
                            .size(10.5)
                            .color(palette.text_muted),
                    );
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(
                    RichText::new(format!("SWF {:.0} FPS ·", t.swf_fps))
                        .size(11.0)
                        .color(palette.text_secondary),
                );
                ui.label(
                    RichText::new(if t.ram_slope_samples < 10 { "内存斜率采样中".to_owned() } else { format!("内存斜率 {slope:+.1} MB/分 ({slope_badge})") })
                        .size(11.0)
                        .strong()
                        .color(slope_color),
                )
                .on_hover_text(slope_hint);
                ui.label(
                    RichText::new(format!("· GPU 纹理 {} ({gpu_mb} MB)", t.gpu_textures))
                        .size(11.0)
                        .color(palette.text_secondary),
                );
            });
        });
}

fn draw_frame_interp_selector(
    ui: &mut Ui,
    palette: &ThemePalette,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    const OPTIONS: [(i32, &str, &str); 3] = [
        (0, "0 · 关闭", "关闭插帧，严格按 SWF 原生帧率输出"),
        (
            1,
            "1 · 丝滑 60 帧 (推荐)",
            "运动保护 60 FPS 插帧，丝滑流畅且避免画面重影",
        ),
        (
            2,
            "2 · 高动态平滑",
            "加强高动态平滑权重，适合高速战斗动画与场景切换",
        ),
    ];

    let current = view.settings.display.frame_interp.clamp(0, 2);
    ui.add_space(2.0);
    ui.label(
        RichText::new("60 帧丝滑插帧 (frame_interp)")
            .size(12.0)
            .color(palette.text_secondary),
    )
    .on_hover_text("基于运动保护的帧插值技术，将原生低帧动画平滑提升至 60 FPS");

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for (mode, label, hint) in OPTIONS {
            let selected = current == mode;
            let accent = if mode == 0 {
                palette.accent
            } else {
                palette.secondary_accent
            };
            let fill = if selected {
                palette.tint_bg(accent)
            } else {
                palette.card_elevated_bg
            };
            let stroke = if selected {
                Stroke::new(1.1, accent)
            } else {
                Stroke::new(1.0, palette.border)
            };
            let text_color = if selected {
                accent
            } else {
                palette.text_secondary
            };

            let resp = ui
                .add(
                    Button::new(RichText::new(label).size(11.5).strong().color(text_color))
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(56.0, 24.0)),
                )
                .on_hover_text(hint);
            if resp.clicked() && current != mode {
                view.settings.display.frame_interp = mode;
                actions.push(UiAction::SetFrameInterp(mode));
            }
        }
    });
}
