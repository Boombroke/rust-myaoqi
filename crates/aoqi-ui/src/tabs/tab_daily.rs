//! Tab 2 — 一键日常 (100% aligned with MyPura 2.0.1: all 19 authentic daily & alliance
//! items, exact farm tier / alliance training / beast door / 传说宝矿 / 红绿黄紫 ratio controls,
//! in the approved Aoqi blue-gold compact visual style).

use aoqi_protocol::{
    DailyItemId, DailyItemProgress, TaskRunStatus, BEAST_DOOR_LABELS, FARM_TIER_LABELS,
    RATIO_COLOR_LABELS, TRAINING_TYPE_LABELS,
};
use egui::{ComboBox, DragValue, Grid, RichText, Ui, Vec2};

use crate::state::{UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, card_with_header_actions, danger_button, mini_action_button, primary_button,
    progress_bar_rounded, secondary_button, status_pill, tag_badge,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    _state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let daily = &view.automation.daily;

    let (badge_color, badge_text) = if daily.active && daily.paused {
        (palette.warning, "已暂停")
    } else if daily.active {
        (palette.success, "执行中")
    } else if daily.total > 0 && daily.completed == daily.total {
        (palette.accent, "已完成")
    } else {
        (palette.text_muted, "待机")
    };

    // 1. Compact Top Daily Control Strip
    card_with_header_actions(
        ui,
        palette,
        Some("一键日常"),
        None,
        |ui| {
            status_pill(ui, badge_color, badge_text);
            if let Some(pts) = view.world.active_daily_points {
                tag_badge(ui, palette.success, &format!("活跃 {pts}"));
            }
            if daily.failed > 0 {
                tag_badge(ui, palette.danger, &format!("失败 {}", daily.failed));
            }
        },
        |ui, ()| {
            ui.horizontal(|ui| {
                if !daily.active {
                    if primary_button(ui, palette, "开始日常").clicked() {
                        actions.push(UiAction::StartDaily);
                    }
                } else if daily.paused {
                    if primary_button(ui, palette, "继续日常").clicked() {
                        actions.push(UiAction::ResumeDaily);
                    }
                } else if secondary_button(ui, palette, "暂停").clicked() {
                    actions.push(UiAction::PauseDaily);
                }

                if daily.active && danger_button(ui, palette, "停止").clicked() {
                    actions.push(UiAction::CancelDaily);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "已选 {}/{}",
                            view.settings.daily_preset.items.len(),
                            DailyItemId::ALL.len()
                        ))
                        .size(11.5)
                        .color(palette.text_secondary),
                    );
                });
            });

            ui.add_space(4.0);
            let total = daily.total.max(view.settings.daily_preset.items.len() as u32);
            let frac = if total > 0 {
                daily.completed as f32 / total as f32
            } else {
                0.0
            };
            progress_bar_rounded(
                ui,
                palette,
                frac,
                &format!("进度 {}/{}", daily.completed, total),
                if daily.paused {
                    palette.warning
                } else {
                    palette.accent
                },
            );
        },
    );

    ui.add_space(6.0);

    // 2. All 19 Authentic MyPura 2.0.1 Daily & Alliance Items (Compact 2-Column Grid)
    card_with_header_actions(
        ui,
        palette,
        Some("日常项目"),
        None,
        |ui| {
            let clear = mini_action_button(ui, palette, "清空").clicked();
            let undone = mini_action_button(ui, palette, "未完")
                .on_hover_text("勾选未完成的项目")
                .clicked();
            let select = mini_action_button(ui, palette, "全选").clicked();
            (select, undone, clear)
        },
        |ui, (select_all, select_undone, clear_all)| {
            if clear_all {
                view.settings.daily_preset.items.clear();
            } else if select_all {
                view.settings.daily_preset.items = DailyItemId::ALL.to_vec();
            } else if select_undone {
                view.settings.daily_preset.items = DailyItemId::ALL
                    .iter()
                    .copied()
                    .filter(|item| {
                        !daily
                            .items
                            .iter()
                            .any(|p| p.item == *item && p.status == TaskRunStatus::Succeeded)
                    })
                    .collect();
            }

            // Group 1: 日常资源与福利 (10 项)
            ui.label(
                RichText::new("日常资源与福利")
                    .size(11.0)
                    .strong()
                    .color(palette.secondary_accent),
            );
            for pair in DailyItemId::GENERAL_ITEMS.chunks(2) {
                ui.columns(2, |cols| {
                    for (col_idx, &item) in pair.iter().enumerate() {
                        draw_compact_daily_item(&mut cols[col_idx], palette, view, daily, item);
                    }
                });
            }

            ui.add_space(5.0);
            // Group 2: 联盟日常 (9 项)
            ui.label(
                RichText::new("联盟日常")
                    .size(11.0)
                    .strong()
                    .color(palette.secondary_accent),
            );
            for pair in DailyItemId::ALLIANCE_ITEMS.chunks(2) {
                ui.columns(2, |cols| {
                    for (col_idx, &item) in pair.iter().enumerate() {
                        draw_compact_daily_item(&mut cols[col_idx], palette, view, daily, item);
                    }
                });
            }
        },
    );

    ui.add_space(6.0);

    // 3. Exact MyPura 2.0.1 Daily Preset Parameters (农场期望 / 联盟训练 / 源兽 / 传说宝矿 / 红绿黄紫)
    card(ui, palette, Some("日常参数与分配"), None, |ui| {
        let cfg = &mut view.settings.daily_preset;
        let combo_w = (ui.available_width() - 84.0).clamp(110.0, 200.0);

        Grid::new("aoqi_daily_selectors_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("农场最低期望").size(11.5).color(palette.text_secondary));
                let farm_idx = (cfg.farm as usize).min(FARM_TIER_LABELS.len() - 1);
                ComboBox::from_id_salt("daily_farm_tier_combo")
                    .width(combo_w)
                    .selected_text(FARM_TIER_LABELS[farm_idx])
                    .show_ui(ui, |ui| {
                        for (i, &lbl) in FARM_TIER_LABELS.iter().enumerate() {
                            ui.selectable_value(&mut cfg.farm, i as u32, lbl);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("联盟-训练营").size(11.5).color(palette.text_secondary));
                let train_idx = (cfg.training as usize).min(TRAINING_TYPE_LABELS.len() - 1);
                ComboBox::from_id_salt("daily_training_type_combo")
                    .width(combo_w)
                    .selected_text(TRAINING_TYPE_LABELS[train_idx])
                    .show_ui(ui, |ui| {
                        for (i, &lbl) in TRAINING_TYPE_LABELS.iter().enumerate() {
                            ui.selectable_value(&mut cfg.training, i as u32, lbl);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("源兽之门").size(11.5).color(palette.text_secondary));
                let beast_idx = (cfg.beast_choice as usize).min(BEAST_DOOR_LABELS.len() - 1);
                ComboBox::from_id_salt("daily_beast_door_combo")
                    .width(combo_w)
                    .selected_text(BEAST_DOOR_LABELS[beast_idx])
                    .show_ui(ui, |ui| {
                        for (i, &lbl) in BEAST_DOOR_LABELS.iter().enumerate() {
                            ui.selectable_value(&mut cfg.beast_choice, i as u8, lbl);
                        }
                    });
                ui.end_row();
            });

        ui.add_space(4.0);
        Grid::new("aoqi_daily_params_grid")
            .num_columns(4)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("执行次数").size(11.5).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.count).range(1..=99));
                ui.label(RichText::new("灵骑充能").size(11.5).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.ride).range(0..=500));
                ui.end_row();

                ui.label(RichText::new("竞技场次").size(11.5).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.arena).range(0..=99));
                ui.label(RichText::new("经典次数").size(11.5).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.classic).range(0..=99));
                ui.end_row();

                ui.label(RichText::new("传奇次数").size(11.5).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.legend).range(0..=99));
                ui.checkbox(
                    &mut cfg.mine,
                    RichText::new("传说宝矿").size(11.5).color(palette.text_primary),
                );
                ui.label("");
                ui.end_row();
            });

        ui.add_space(4.0);
        let ratio_sum: u32 = cfg.ratio.iter().sum();
        let ratio_color = if ratio_sum == 100 {
            palette.success
        } else {
            palette.warning
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("四色比例 (红:绿:黄:紫)")
                    .size(11.5)
                    .color(palette.text_secondary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                tag_badge(ui, ratio_color, &format!("合计 {ratio_sum}%"));
            });
        });
        ui.add_space(2.0);
        ui.columns(4, |cols| {
            for (i, val) in cfg.ratio.iter_mut().enumerate() {
                cols[i].add(
                    DragValue::new(val)
                        .range(0..=100)
                        .prefix(format!("{}:", RATIO_COLOR_LABELS[i]))
                        .suffix("%"),
                );
            }
        });
    });
}

fn draw_compact_daily_item(
    ui: &mut Ui,
    palette: &ThemePalette,
    view: &mut UiViewData<'_>,
    daily: &aoqi_protocol::DailyRunSnapshot,
    item: DailyItemId,
) {
    let mut checked = view.settings.daily_preset.items.contains(&item);
    let progress: Option<&DailyItemProgress> = daily.items.iter().find(|p| p.item == item);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        if ui
            .checkbox(
                &mut checked,
                RichText::new(item.label_zh())
                    .size(11.5)
                    .color(palette.text_primary),
            )
            .changed()
        {
            if checked {
                if !view.settings.daily_preset.items.contains(&item) {
                    view.settings.daily_preset.items.push(item);
                }
            } else {
                view.settings.daily_preset.items.retain(|&x| x != item);
            }
        }

        if let Some(p) = progress {
            let (col, txt) = match p.status {
                TaskRunStatus::Pending => (palette.text_muted, "待".to_owned()),
                TaskRunStatus::Running => (palette.accent, format!("{}/{}", p.done_steps, p.total_steps)),
                TaskRunStatus::Succeeded => (palette.success, "完".to_owned()),
                TaskRunStatus::Skipped => (palette.secondary_accent, "略".to_owned()),
                TaskRunStatus::Failed => (palette.danger, "败".to_owned()),
                TaskRunStatus::Cancelled => (palette.warning, "停".to_owned()),
            };
            let resp = ui.label(RichText::new(txt).size(10.0).strong().color(col));
            if !p.message.is_empty() {
                resp.on_hover_text(&p.message);
            }
        }
    });
}
