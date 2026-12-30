//! Tab 1 — 设置 (1:1 aligned with MyPura 2.0.1:
//! 「画面与帧率」多显卡自适应 720P-4K / 30-120FPS · 「战斗设置」· 「进化设置」· 「窗口与其它设置」· 「缓存与账号管理」).

use aoqi_protocol::{
    BattleMode, FrameRateTarget, GraphicsBackendPref, ResolutionTarget, StageQualityPref,
    ThemeKind, CARD_SURFACE_PRESETS, USER_SKIN_PRESETS,
};
use egui::{
    Button, ComboBox, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Slider, Stroke, Ui,
    Vec2,
};

use crate::state::{UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, danger_button, primary_button, secondary_button, section_label, status_pill, tag_badge,
    toggle_row,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // 1. 画面与帧率（硬件自适应 · Intel/AMD/NVIDIA 核显独显 · 720P-4K · 30-120FPS）— 置顶可见
    card(ui, palette, Some("画面与帧率"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(view.hardware.gpu_display_summary_zh())
                    .size(11.0)
                    .color(palette.text_secondary),
            );
            if secondary_button(ui, palette, "按配置自动优化")
                .on_hover_text(format!(
                    "根据当前显卡与显示器自动匹配最佳画质与帧率（{}）",
                    view.hardware.summary_zh()
                ))
                .clicked()
            {
                actions.push(UiAction::AutoTuneForHardware);
            }
        });

        ui.add_space(5.0);
        let resolved_res = view
            .hardware
            .resolve_resolution(view.settings.performance.resolution);
        let res_hint = if view.settings.performance.resolution == ResolutionTarget::Auto {
            format!("当前自动：{}", resolved_res.label_zh())
        } else {
            view.settings.performance.resolution.label_zh().to_owned()
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("渲染分辨率").size(11.5).strong().color(palette.text_primary));
            ui.label(RichText::new(format!("· {res_hint}")).size(10.5).color(palette.text_muted));
        });
        ui.add_space(2.0);
        ui.columns(ResolutionTarget::ALL.len(), |cols| {
            for (idx, target) in ResolutionTarget::ALL.iter().copied().enumerate() {
                let selected = view.settings.performance.resolution == target;
                let tip = match target.stage_dimensions_12_7() {
                    Some((w, h)) => format!("{}（舞台内部分辨率 {w}×{h}）", target.label_zh()),
                    None => format!(
                        "根据显卡与屏幕自动选择（当前推荐 {}）",
                        view.hardware.recommended_resolution.short_label()
                    ),
                };
                if segmented_option_button(&mut cols[idx], palette, target.short_label(), selected)
                    .on_hover_text(tip)
                    .clicked()
                {
                    view.settings.performance.resolution = target;
                    actions.push(UiAction::SetResolutionTarget(target));
                }
            }
        });

        ui.add_space(5.0);
        let resolved_fps = view.hardware.resolve_fps(
            view.settings.performance.fps_target,
            view.settings.performance.preset,
        );
        let fps_hint = if view.settings.performance.fps_target == FrameRateTarget::Auto {
            format!("当前自动：{resolved_fps} 帧")
        } else {
            view.settings.performance.fps_target.label_zh().to_owned()
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("帧率上限").size(11.5).strong().color(palette.text_primary));
            ui.label(RichText::new(format!("· {fps_hint}")).size(10.5).color(palette.text_muted));
        });
        ui.add_space(2.0);
        ui.columns(FrameRateTarget::ALL.len(), |cols| {
            for (idx, target) in FrameRateTarget::ALL.iter().copied().enumerate() {
                let selected = view.settings.performance.fps_target == target;
                let tip = match target.as_fps() {
                    Some(fps) => format!("锁定目标 {fps} FPS 刷新节奏（{}）", target.label_zh()),
                    None => format!(
                        "根据显卡与显示器刷新率自动匹配（当前推荐 {}）",
                        view.hardware.recommended_fps.label_zh()
                    ),
                };
                if segmented_option_button(&mut cols[idx], palette, target.short_label(), selected)
                    .on_hover_text(tip)
                    .clicked()
                {
                    view.settings.performance.fps_target = target;
                    actions.push(UiAction::SetFrameRateTarget(target));
                }
            }
        });

        ui.add_space(5.0);
        let combo_w = (ui.available_width() - 96.0).clamp(110.0, 220.0);
        Grid::new("aoqi_settings_gpu_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("画质抗锯齿").size(11.0).color(palette.text_secondary));
                let mut cur_q = view.settings.performance.quality;
                ComboBox::from_id_salt("aoqi_set_quality")
                    .width(combo_w)
                    .selected_text(cur_q.label_zh())
                    .show_ui(ui, |ui| {
                        for q in StageQualityPref::ALL {
                            if ui.selectable_value(&mut cur_q, q, q.label_zh()).clicked() {
                                view.settings.performance.quality = q;
                                actions.push(UiAction::SetQuality(q));
                            }
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("图形后端").size(11.0).color(palette.text_secondary));
                let mut cur_b = view.settings.performance.graphics_backend;
                ComboBox::from_id_salt("aoqi_set_backend")
                    .width(combo_w)
                    .selected_text(cur_b.label_zh())
                    .show_ui(ui, |ui| {
                        for b in GraphicsBackendPref::ALL {
                            if ui.selectable_value(&mut cur_b, b, b.label_zh()).clicked() {
                                view.settings.performance.graphics_backend = b;
                                actions.push(UiAction::SetGraphicsBackend(b));
                            }
                        }
                    });
                ui.end_row();
            });

        ui.add_space(4.0);
        if toggle_row(
            ui,
            palette,
            "智能防掉帧自适应",
            Some("核显或高负载场景自动动态缩放护帧，负载回落后自动恢复原生清晰度"),
            &mut view.settings.performance.auto_adapt,
        ) {
            actions.push(UiAction::SetAutoAdapt(view.settings.performance.auto_adapt));
        }
        if toggle_row(
            ui,
            palette,
            "挂机自动化智能省电降帧",
            Some("运行日常/刷关时切后台自动降帧省电，低配机零卡顿且不影响刷关速度"),
            &mut view.settings.performance.automation_eco_throttle,
        ) {
            actions.push(UiAction::SetAutomationEcoThrottle(
                view.settings.performance.automation_eco_throttle,
            ));
        }
        if toggle_row(
            ui,
            palette,
            "画质超分锐化 (CAS)",
            None,
            &mut view.settings.display.enhance,
        ) {
            actions.push(UiAction::SetEnhance(view.settings.display.enhance));
        }
        if toggle_row(
            ui,
            palette,
            "精简特效",
            Some("跳过高开销多通滤镜，显著降低核显占用与显存波动"),
            &mut view.settings.performance.slim_effects,
        ) {
            actions.push(UiAction::SetSlimEffects(view.settings.performance.slim_effects));
        }
        let mut interp_on = view.settings.display.frame_interp > 0;
        if toggle_row(
            ui,
            palette,
            "高刷平滑插帧 (60/90/120帧)",
            Some("在原生 25 帧游戏画面间生成无拖影过渡帧"),
            &mut interp_on,
        ) {
            let next_mode = if interp_on { 1 } else { 0 };
            view.settings.display.frame_interp = next_mode;
            actions.push(UiAction::SetFrameInterp(next_mode));
        }
    });

    ui.add_space(6.0);

    // 2. 战斗设置 (Exact MyPura 2.0.1 copy)
    card(ui, palette, Some("战斗设置"), None, |ui| {
        ui.columns(3, |cols| {
            for (idx, mode) in BattleMode::ALL.iter().copied().enumerate() {
                let selected = view.settings.game.battle_mode == mode;
                let short_label = match mode {
                    BattleMode::Full => "完整动画",
                    BattleMode::Simplified => "精简加速",
                    BattleMode::UltraFast => "极速跳过",
                };
                if segmented_option_button(&mut cols[idx], palette, short_label, selected)
                    .on_hover_text(mode.label_zh())
                    .clicked()
                {
                    view.settings.game.battle_mode = mode;
                    actions.push(UiAction::SetBattleMode(mode));
                }
            }
        });

        ui.add_space(4.0);
        ui.spacing_mut().slider_width = (ui.available_width() - 150.0).clamp(90.0, 180.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("超级变速倍率").size(11.0).color(palette.text_secondary));
            if ui
                .add(Slider::new(&mut view.settings.performance.speed, 1..=10).suffix("x"))
                .changed()
            {
                actions.push(UiAction::SetSpeed(view.settings.performance.speed));
            }
        });

        let g = &mut view.settings.game;
        toggle_row(
            ui,
            palette,
            "自动回血设置",
            Some("*手动和刷关战斗自动回血请在此设置"),
            &mut g.auto_recovery,
        );
        toggle_row(
            ui,
            palette,
            "完整战斗特效",
            None,
            &mut g.full_battle_effects,
        );

        let sel_w = (ui.available_width() - 106.0).clamp(110.0, 220.0);
        Grid::new("aoqi_settings_cosmetics_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("自定义荣誉卡面").size(11.0).color(palette.text_secondary));
                let cur_card = CARD_SURFACE_PRESETS
                    .iter()
                    .find(|&&(id, _)| id == g.card_surface)
                    .map(|&(_, n)| n)
                    .unwrap_or("维持原样");
                ComboBox::from_id_salt("set_card_surface")
                    .width(sel_w)
                    .selected_text(cur_card)
                    .show_ui(ui, |ui| {
                        for &(id, label) in CARD_SURFACE_PRESETS {
                            ui.selectable_value(&mut g.card_surface, id, label);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("自定义形象卡").size(11.0).color(palette.text_secondary));
                let cur_skin = USER_SKIN_PRESETS
                    .iter()
                    .find(|&&(id, _)| id == g.user_skin)
                    .map(|&(_, n)| n)
                    .unwrap_or("维持原样");
                ComboBox::from_id_salt("set_user_skin")
                    .width(sel_w)
                    .selected_text(cur_skin)
                    .show_ui(ui, |ui| {
                        for &(id, label) in USER_SKIN_PRESETS {
                            ui.selectable_value(&mut g.user_skin, id, label);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("自定义段位").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut g.ranking).range(0..=9999));
                ui.end_row();

                ui.label(RichText::new("自定义战前海报").size(11.0).color(palette.text_secondary));
                ui.add(
                    egui::TextEdit::singleline(&mut g.poster_path)
                        .desired_width(sel_w)
                        .hint_text("建议 960×560 图片路径"),
                );
                ui.end_row();

                ui.label(RichText::new("自定义战斗背景").size(11.0).color(palette.text_secondary));
                ui.add(
                    egui::TextEdit::singleline(&mut g.background_path)
                        .desired_width(sel_w)
                        .hint_text("可选本地背景图路径"),
                );
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    // 3. 进化设置 (Exact MyPura 2.0.1 copy)
    card(ui, palette, Some("进化设置"), None, |ui| {
        let g = &mut view.settings.game;
        toggle_row(
            ui,
            palette,
            "自动回溯原位",
            Some("*精灵选择继承进化时保持背包顺序"),
            &mut g.restore,
        );
        toggle_row(
            ui,
            palette,
            "自动设置精英",
            Some("*精灵选择领取或进化时自动设置为精英"),
            &mut g.auto_elite,
        );
        toggle_row(
            ui,
            palette,
            "继承后同步背包码",
            Some("*精灵选择继承进化时同步更新背包码"),
            &mut g.sync_evolved_packages,
        );
    });

    ui.add_space(6.0);

    // 4. 外观、窗口与其它设置 (Exact MyPura 2.0.1 copy)
    card(ui, palette, Some("外观与其它设置"), None, |ui| {
        ui.columns(3, |cols| {
            for (idx, t) in ThemeKind::ALL.iter().copied().enumerate() {
                let tp = ThemePalette::for_theme(t);
                let selected = view.settings.display.theme == t;
                let resp = cols[idx].add_sized(
                    Vec2::new(cols[idx].available_width(), 24.0),
                    Button::new(
                        RichText::new(format!("   {}", t.label_zh()))
                            .size(11.0)
                            .strong()
                            .color(if selected {
                                palette.on_accent
                            } else {
                                palette.text_primary
                            }),
                    )
                    .fill(if selected {
                        palette.accent
                    } else {
                        palette.card_elevated_bg
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if selected { palette.accent_hover } else { palette.border },
                    ))
                    .corner_radius(CornerRadius::same(5)),
                );
                let dot_pos = egui::Pos2::new(resp.rect.min.x + 10.0, resp.rect.center().y);
                cols[idx].painter().circle_filled(dot_pos, 3.8, tp.accent);
                if resp.clicked() {
                    view.settings.display.theme = t;
                    actions.push(UiAction::SetTheme(t));
                }
            }
        });

        ui.add_space(5.0);
        ui.spacing_mut().slider_width = (ui.available_width() - 170.0).clamp(80.0, 170.0);
        Grid::new("aoqi_settings_scale_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("游戏窗口缩放比例").size(11.0).color(palette.text_secondary));
                ui.add(Slider::new(&mut view.settings.game.window_scale, 50..=200).suffix("%"));
                ui.end_row();
                ui.label(RichText::new("功能窗口缩放比例").size(11.0).color(palette.text_secondary));
                ui.add(
                    Slider::new(&mut view.settings.game.function_window_scale, 50..=200)
                        .suffix("%"),
                );
                ui.end_row();
            });

        ui.add_space(3.0);
        if toggle_row(ui, palette, "游戏窗口置顶", None, &mut view.settings.game.topmost) {
            actions.push(UiAction::SetTopmost(view.settings.game.topmost));
        }
        toggle_row(ui, palette, "防误点关闭", None, &mut view.settings.game.confirm_close);
        toggle_row(
            ui,
            palette,
            "滚轮调整控件",
            Some("兼容 Pro 滚轮操作"),
            &mut view.settings.game.wheel_adjust_controls,
        );
        toggle_row(
            ui,
            palette,
            "稀有源兽提醒",
            Some("*执行日常期间获得稀有源兽将会通知"),
            &mut view.settings.game.rare_reminder,
        );
        toggle_row(
            ui,
            palette,
            "背包 H5 宠物模型",
            Some("即时切换，缺少资源时使用原模型"),
            &mut view.settings.game.backpack_hd,
        );
        toggle_row(
            ui,
            palette,
            "截图时隐藏登录器所有窗口",
            None,
            &mut view.settings.display.hide_launcher_windows_on_capture,
        );
        toggle_row(
            ui,
            palette,
            "自动保存刷关达标回放",
            None,
            &mut view.settings.strategy.auto_save_matched_replays,
        );
        toggle_row(
            ui,
            palette,
            "舞台铺满窗口（关闭则保持原比例）",
            None,
            &mut state.stage_fill_mode,
        );
        if toggle_row(
            ui,
            palette,
            "最小化后后台省电休眠",
            None,
            &mut view.settings.performance.background_sleep,
        ) {
            actions.push(UiAction::SetBackgroundSleep(
                view.settings.performance.background_sleep,
            ));
        }
        toggle_row(ui, palette, "桌宠", None, &mut view.settings.display.pet_enabled);
        if view.settings.display.pet_enabled {
            ui.horizontal(|ui| {
                ui.label(RichText::new("桌宠缩放").size(11.0).color(palette.text_secondary));
                ui.add(
                    Slider::new(&mut view.settings.display.pet_scale_percent, 50..=200)
                        .suffix("%"),
                );
            });
        }
    });

    ui.add_space(6.0);

    // 5. 缓存与账号管理 + 导入旧版配置
    card(ui, palette, Some("缓存与账号管理"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            if primary_button(ui, palette, "官方登录").clicked() {
                actions.push(UiAction::OpenWebLogin(None));
            }
            if secondary_button(ui, palette, "刷新重登").clicked() {
                actions.push(UiAction::ReloadMovie);
            }
            if danger_button(ui, palette, "清除会话").clicked() {
                actions.push(UiAction::ClearSavedSession);
            }
            if secondary_button(
                ui,
                palette,
                if state.show_add_account_form { "收起" } else { "+ 多开账号" },
            )
            .clicked()
            {
                state.show_add_account_form = !state.show_add_account_form;
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let cache_mb = view.telemetry.cache_bytes as f64 / (1024.0 * 1024.0);
            ui.label(
                RichText::new(format!("缓存占用：{cache_mb:.1} MB"))
                    .size(11.0)
                    .color(palette.text_secondary),
            );
            if secondary_button(ui, palette, "清除缓存")
                .on_hover_text("* 缓存清除后按需下载或重建")
                .clicked()
            {
                actions.push(UiAction::ClearAssetCache);
            }
            if secondary_button(ui, palette, "打开文件夹").clicked() {
                actions.push(UiAction::OpenCacheFolder);
            }
        });

        if !view.login_status_text.trim().is_empty() {
            ui.add_space(3.0);
            ui.label(
                RichText::new(format!("登录状态：{}", view.login_status_text))
                    .size(11.0)
                    .color(palette.accent),
            );
        }

        if state.show_add_account_form {
            ui.add_space(5.0);
            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.border_strong))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(7))
                .show(ui, |ui| {
                    Grid::new("aoqi_add_account_grid")
                        .num_columns(2)
                        .spacing(Vec2::new(6.0, 4.0))
                        .show(ui, |ui| {
                            ui.label("账号昵称");
                            ui.add(
                                egui::TextEdit::singleline(&mut state.new_account_name)
                                    .hint_text("如 小号日常"),
                            );
                            ui.end_row();
                            ui.label("备注");
                            ui.add(
                                egui::TextEdit::singleline(&mut state.new_account_notes)
                                    .hint_text("可选备注说明"),
                            );
                            ui.end_row();
                        });
                    if primary_button(ui, palette, "创建独立账号容器").clicked() {
                        let name = state.new_account_name.trim();
                        if !name.is_empty() {
                            actions.push(UiAction::AddAccount {
                                display_name: name.to_owned(),
                                notes: state.new_account_notes.trim().to_owned(),
                            });
                            state.new_account_name.clear();
                            state.new_account_notes.clear();
                            state.show_add_account_form = false;
                        }
                    }
                });
        }

        ui.add_space(5.0);
        let active_id = view.settings.active_account_id.clone();
        let accounts_snapshot = view.settings.accounts.clone();
        for acc in &accounts_snapshot {
            let is_active = acc.id == active_id;
            Frame::new()
                .fill(palette.card_elevated_bg)
                .stroke(Stroke::new(
                    if is_active { 1.2 } else { 1.0 },
                    if is_active { palette.accent } else { palette.border },
                ))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::same(7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&acc.display_name)
                                .size(12.0)
                                .strong()
                                .color(palette.text_primary),
                        );
                        if is_active {
                            tag_badge(ui, palette.accent, "当前活跃");
                        }
                        if acc.has_saved_session {
                            status_pill(ui, palette.success, "已保存会话");
                        } else {
                            status_pill(ui, palette.text_muted, "未登录");
                        }
                    });
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        if !is_active && primary_button(ui, palette, "切换账号").clicked() {
                            view.settings.active_account_id = acc.id.clone();
                            actions.push(UiAction::SwitchAccount(acc.id.clone()));
                        }
                        if secondary_button(ui, palette, "独立多开启动").clicked() {
                            actions.push(UiAction::LaunchIsolatedAccount(acc.id.clone()));
                        }
                        if acc.id != "default" && danger_button(ui, palette, "删除").clicked() {
                            actions.push(UiAction::RemoveAccount(acc.id.clone()));
                        }
                    });
                });
            ui.add_space(4.0);
        }

        section_label(ui, palette, "导入 MyPura settings.json / 旧版 config.ini");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.mypura_import_path)
                    .desired_width((ui.available_width() - 72.0).max(110.0))
                    .hint_text("MyPura settings.json 路径"),
            );
            if secondary_button(ui, palette, "导入").clicked() {
                let p = state.mypura_import_path.trim();
                if !p.is_empty() {
                    actions.push(UiAction::ImportMyPuraJson(p.to_owned()));
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.legacy_ini_import_path)
                    .desired_width((ui.available_width() - 72.0).max(110.0))
                    .hint_text("旧版 config.ini 路径"),
            );
            if secondary_button(ui, palette, "导入").clicked() {
                let p = state.legacy_ini_import_path.trim();
                if !p.is_empty() {
                    actions.push(UiAction::ImportLegacyIni(p.to_owned()));
                }
            }
        });
    });
}

fn segmented_option_button(
    ui: &mut Ui,
    palette: &ThemePalette,
    label: &str,
    selected: bool,
) -> egui::Response {
    let fill = if selected {
        palette.accent
    } else {
        palette.card_elevated_bg
    };
    let stroke = if selected {
        Stroke::new(1.0, palette.accent_hover)
    } else {
        Stroke::new(1.0, palette.border)
    };
    let text_color = if selected {
        palette.on_accent
    } else {
        palette.text_primary
    };
    ui.add_sized(
        Vec2::new(ui.available_width(), 24.0),
        Button::new(RichText::new(label).size(11.0).strong().color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(5)),
    )
}
