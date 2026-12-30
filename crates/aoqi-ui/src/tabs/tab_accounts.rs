//! Tab 5 — 账号与外观 (Multi-account container profiles, DPAPI session
//! controls, MyPura / legacy `config.ini` importer, 3 curated themes, window
//! scaling, desktop pet & custom artwork paths).

use aoqi_protocol::ThemeKind;
use egui::{
    Button, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Slider, Stroke, Ui, Vec2,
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
    // 1. Multi-Account Profiles & Session Controls Card
    card(ui, palette, Some("账号管理"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            if primary_button(ui, palette, "官方登录").clicked() {
                actions.push(UiAction::OpenWebLogin(None));
            }
            if danger_button(ui, palette, "清除会话").clicked() {
                actions.push(UiAction::ClearSavedSession);
            }
            if secondary_button(
                ui,
                palette,
                if state.show_add_account_form {
                    "收起"
                } else {
                    "+ 新增"
                },
            )
            .clicked()
            {
                state.show_add_account_form = !state.show_add_account_form;
            }
        });

            if !view.login_status_text.trim().is_empty() {
                ui.add_space(3.0);
                ui.label(
                    RichText::new(format!("登录状态：{}", view.login_status_text))
                        .size(11.5)
                        .color(palette.accent),
                );
            }

            if state.show_add_account_form {
                ui.add_space(6.0);
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.border_strong))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        Grid::new("aoqi_add_account_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(8.0, 5.0))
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

            ui.add_space(6.0);
            let active_id = view.settings.active_account_id.clone();
            let accounts_snapshot = view.settings.accounts.clone();

            for acc in &accounts_snapshot {
                let is_active = acc.id == active_id;
                Frame::new()
                    .fill(palette.card_elevated_bg)
                    .stroke(Stroke::new(
                        if is_active { 1.3 } else { 1.0 },
                        if is_active {
                            palette.accent
                        } else {
                            palette.border
                        },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(&acc.display_name)
                                    .size(13.0)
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
                            tag_badge(
                                ui,
                                palette.secondary_accent,
                                acc.preferred_preset.label_zh(),
                            );
                        });

                        if !acc.notes.is_empty() {
                            ui.label(
                                RichText::new(&acc.notes)
                                    .size(11.0)
                                    .color(palette.text_secondary),
                            );
                        }

                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if !is_active && primary_button(ui, palette, "切换账号").clicked() {
                                view.settings.active_account_id = acc.id.clone();
                                actions.push(UiAction::SwitchAccount(acc.id.clone()));
                            }
                            if secondary_button(ui, palette, "独立多开启动")
                                .on_hover_text("以隔离数据目录启动独立新窗口，多开不串号")
                                .clicked()
                            {
                                actions.push(UiAction::LaunchIsolatedAccount(acc.id.clone()));
                            }
                            if acc.id != "default" && danger_button(ui, palette, "删除").clicked() {
                                actions.push(UiAction::RemoveAccount(acc.id.clone()));
                            }
                        });
                    });
                ui.add_space(5.0);
            }
        },
    );

    ui.add_space(6.0);

    // 2. Appearance, Themes, Scaling & Desktop Pet Card (placed above legacy import)
    card(ui, palette, Some("外观与显示"), None, |ui| {
        ui.columns(3, |cols| {
            for (idx, t) in ThemeKind::ALL.iter().copied().enumerate() {
                let tp = ThemePalette::for_theme(t);
                let selected = view.settings.display.theme == t;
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
                let resp = cols[idx].add_sized(
                    Vec2::new(cols[idx].available_width(), 26.0),
                    Button::new(
                        RichText::new(format!("   {}", t.label_zh()))
                            .size(11.5)
                            .strong()
                            .color(if selected {
                                palette.on_accent
                            } else {
                                palette.text_primary
                            }),
                    )
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(5)),
                );
                let dot_pos = egui::Pos2::new(resp.rect.min.x + 10.0, resp.rect.center().y);
                cols[idx].painter().circle_filled(dot_pos, 4.0, tp.accent);
                cols[idx]
                    .painter()
                    .circle_stroke(dot_pos, 4.0, Stroke::new(1.0, tp.border_strong));
                if resp.clicked() {
                    view.settings.display.theme = t;
                    actions.push(UiAction::SetTheme(t));
                }
            }
        });

        ui.add_space(6.0);
        Grid::new("aoqi_appearance_grid")
            .num_columns(2)
            .spacing(Vec2::new(8.0, 5.0))
            .show(ui, |ui| {
                ui.label(RichText::new("主窗缩放").size(11.5).color(palette.text_secondary));
                ui.add(Slider::new(&mut view.settings.game.window_scale, 50..=200).suffix("%"));
                ui.end_row();

                ui.label(RichText::new("功能缩放").size(11.5).color(palette.text_secondary));
                ui.add(
                    Slider::new(&mut view.settings.game.function_window_scale, 50..=200)
                        .suffix("%"),
                );
                ui.end_row();

                ui.label(RichText::new("插帧等级").size(11.5).color(palette.text_secondary));
                if ui
                    .add(DragValue::new(&mut view.settings.display.frame_interp).range(0..=2))
                    .changed()
                {
                    actions.push(UiAction::SetFrameInterp(
                        view.settings.display.frame_interp,
                    ));
                }
                ui.end_row();
            });

        ui.add_space(4.0);
        toggle_row(
            ui,
            palette,
            "关闭窗口前二次确认",
            None,
            &mut view.settings.game.confirm_close,
        );
        toggle_row(
            ui,
            palette,
            "截图时自动隐藏侧栏",
            None,
            &mut view.settings.display.hide_launcher_windows_on_capture,
        );
        if toggle_row(
            ui,
            palette,
            "画面锐化增强",
            None,
            &mut view.settings.display.enhance,
        ) {
            actions.push(UiAction::SetEnhance(view.settings.display.enhance));
        }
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

        ui.add_space(5.0);
        ui.horizontal_wrapped(|ui| {
            if secondary_button(ui, palette, "刷新游戏画面").clicked() {
                actions.push(UiAction::ReloadMovie);
            }
            if secondary_button(ui, palette, "清理游戏缓存")
                .on_hover_text("清理本地缓存并在下次加载时重新获取")
                .clicked()
            {
                actions.push(UiAction::ClearAssetCache);
            }
        });

        ui.add_space(5.0);
        ui.horizontal(|ui| {
            toggle_row(
                ui,
                palette,
                "桌面精灵",
                None,
                &mut view.settings.display.pet_enabled,
            );
            if view.settings.display.pet_enabled {
                ui.add(
                    Slider::new(&mut view.settings.display.pet_scale_percent, 50..=200)
                        .suffix("%"),
                );
            }
        });

        let path_w = (ui.available_width() - 62.0).clamp(110.0, 220.0);
        Grid::new("aoqi_custom_art_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("海报图").size(11.5).color(palette.text_secondary));
                ui.add(
                    egui::TextEdit::singleline(&mut view.settings.game.poster_path)
                        .desired_width(path_w)
                        .hint_text("可选本地图片路径"),
                );
                ui.end_row();
                ui.label(RichText::new("背景图").size(11.5).color(palette.text_secondary));
                ui.add(
                    egui::TextEdit::singleline(&mut view.settings.game.background_path)
                        .desired_width(path_w)
                        .hint_text("可选本地背景图路径"),
                );
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    // 3. MyPura & Legacy config.ini Importer Card
    card(ui, palette, Some("导入旧版配置"), None, |ui| {
        section_label(ui, palette, "MyPura settings.json");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.mypura_import_path)
                    .desired_width((ui.available_width() - 84.0).max(110.0))
                    .hint_text(r"填写 settings.json 路径"),
            );
            if secondary_button(ui, palette, "导入").clicked() {
                let p = state.mypura_import_path.trim();
                if !p.is_empty() {
                    actions.push(UiAction::ImportMyPuraJson(p.to_owned()));
                }
            }
        });

        section_label(ui, palette, "旧版 config.ini");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.legacy_ini_import_path)
                    .desired_width((ui.available_width() - 84.0).max(110.0))
                    .hint_text(r"填写 config.ini 路径"),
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
