//! Daily selection, request confirmation, server feedback, vault and furnace.

use aoqi_protocol::{
    validate_furnace_recipe, DailyItemId, DailyItemProgress, TaskRunStatus, BEAST_DOOR_LABELS,
    FARM_TIER_LABELS, LEGEND_STONE_NAMES, RATIO_COLOR_LABELS, TRAINING_TYPE_LABELS,
    QueueRunState, TREASURE_VAULT_MODES,
};
use egui::{Button, ComboBox, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{DailySubTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, card_with_header_actions, danger_button, primary_button, progress_bar_rounded,
    secondary_button, status_pill, tag_badge, toggle_row,
};

const HUNT_NOTICE: &str = "星神猎取仅执行「天之境界」1 次，消耗 150 金币，执行前另需确认。";

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Sub-tab switcher: 活跃 | 宝库 | 熔炉 (exact MyPura 2.0.1 日常 sub-tabs!)
    ui.columns(DailySubTab::ALL.len(), |cols| {
        for (idx, sub) in DailySubTab::ALL.iter().copied().enumerate() {
            let selected = state.daily_sub_tab == sub;
            if cols[idx]
                .add_sized(
                    Vec2::new(cols[idx].available_width(), 24.0),
                    Button::new(
                        RichText::new(sub.label_zh())
                            .size(11.5)
                            .strong()
                            .color(if selected {
                                palette.on_accent
                            } else {
                                palette.text_secondary
                            }),
                    )
                    .fill(if selected {
                        palette.secondary_accent
                    } else {
                        palette.card_elevated_bg
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if selected {
                            palette.secondary_accent
                        } else {
                            palette.border
                        },
                    ))
                    .corner_radius(CornerRadius::same(4)),
                )
                .clicked()
            {
                state.daily_sub_tab = sub;
                state.daily_confirmation = None;
            }
        }
    });
    ui.add_space(6.0);

    if !view.automation.socket_connected || state.daily_confirmation.as_ref() != Some(&view.settings.daily_preset) {
        state.daily_confirmation = None;
    }
    match state.daily_sub_tab {
        DailySubTab::Active => draw_daily_active(ui, palette, state, view, actions),
        DailySubTab::Vault => draw_treasure_vault(ui, palette, state, view, actions),
        DailySubTab::Furnace => draw_legend_furnace(ui, palette, state, view, actions),
    }
}

fn draw_daily_active(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let daily = &view.automation.daily;
    let queue_busy = matches!(
        view.automation.queue.state,
        QueueRunState::Running | QueueRunState::Paused
    );
    let (badge_color, badge_text) = if daily.active && daily.paused {
        (palette.warning, "已暂停")
    } else if daily.active {
        (palette.success, "执行中")
    } else if daily.total > 0 && daily.completed == daily.total {
        (palette.accent, "已完成")
    } else if daily.failed > 0 {
        (palette.danger, "未确认")
    } else if daily.total > 0 {
        (palette.warning, "已停止")
    } else {
        (palette.text_muted, "待机")
    };

    // 1. Compact Top Daily Control Strip
    card_with_header_actions(
        ui,
        palette,
        Some("活跃日常"),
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
                    let ready = view.automation.socket_connected && !view.automation.story.active && !queue_busy
                        && !view.settings.daily_preset.items.is_empty();
                    ui.add_enabled_ui(ready && state.daily_confirmation.is_none(), |ui| {
                        if primary_button(ui, palette, "核对并执行").clicked() {
                            state.daily_confirmation = Some(view.settings.daily_preset.clone());
                        }
                    });
                    if view.automation.socket_connected && view.world.tasks.is_empty()
                        && secondary_button(ui, palette, "同步任务").clicked() {
                        actions.push(UiAction::RefreshStoryTasks);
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
                        .size(11.0)
                        .color(palette.text_secondary),
                    );
                });
            });

            if let Some(p) = daily.items.iter().find(|p| matches!(p.status, TaskRunStatus::Running | TaskRunStatus::Failed)) {
                ui.colored_label(if daily.failed > 0 { palette.warning } else { palette.text_secondary }, &p.message);
            } else if !view.automation.socket_connected {
                ui.colored_label(palette.text_secondary, "进入服务器后可执行日常。");
            } else if view.automation.story.active {
                ui.colored_label(palette.warning, "请等待剧情执行结束。");
            } else if queue_busy {
                ui.colored_label(palette.warning, "刷关队列仍在运行或暂停，停止后可执行日常。");
            } else if !daily.active && daily.completed == 1 && daily.total == 1 {
                if let Some(item) = daily.items.first() {
                    ui.colored_label(palette.success, &item.message);
                }
            }

            if daily.active || view.automation.story.active || queue_busy {
                state.daily_confirmation = None;
            }
            if state.daily_confirmation.is_some() {
                let cfg = &view.settings.daily_preset;
                let names = cfg.items.iter().map(|item| item.label_zh()).collect::<Vec<_>>().join("、");
                ui.add_space(4.0);
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.warning))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(if cfg.items.iter().all(|item| matches!(item, DailyItemId::Sign | DailyItemId::Hunt)) {
                                format!("将执行 {names}。每项最多一次，未收到确认时会停止。")
                            } else {
                                format!("将执行 {names}。\n次数设置 {}，竞技场 {} 次。购买、捐赠、出售和挑战可能消耗资源。未收到确认时会停止。", cfg.count, cfg.arena)
                            })
                                .size(12.0)
                                .color(palette.warning),
                        );
                        if cfg.items.contains(&DailyItemId::Hunt) {
                            ui.colored_label(palette.warning, HUNT_NOTICE);
                        }
                        ui.horizontal(|ui| {
                            if danger_button(ui, palette, "确认执行").clicked() {
                                state.daily_confirmation = None;
                                actions.push(UiAction::StartDaily);
                            }
                            if secondary_button(ui, palette, "取消").clicked() {
                                state.daily_confirmation = None;
                            }
                        });
                    });
            }

            ui.add_space(4.0);
            let total = if daily.run_id.is_some() { daily.total } else { view.settings.daily_preset.items.len() as u32 };
            let frac = if total > 0 {
                daily.completed as f32 / total as f32
            } else {
                0.0
            };
            progress_bar_rounded(
                ui,
                palette,
                frac,
                &format!("已确认 {}/{}", daily.completed, total),
                if daily.paused {
                    palette.warning
                } else {
                    palette.accent
                },
            );

            ui.add_space(3.0);
            toggle_row(
                ui,
                palette,
                "进服检查联盟报到",
                Some("首次同步任务后查询，已报到会跳过。未报到时需打开联盟的报到营地才能点击报到。"),
                &mut view.settings.daily_preset.auto_run_on_login,
            );
            if view.settings.daily_preset.auto_run_on_login && !view.settings.daily_preset.items.contains(&DailyItemId::Sign) {
                ui.colored_label(palette.warning, "未勾选「联盟-签到」，进服后不会执行。");
            }
            ui.weak("联盟签到前请打开报到营地。已报到会自动跳过。");
        },
    );

    ui.add_space(6.0);

    // 2. All 19 Authentic MyPura 2.0.1 Daily & Alliance Items + 预选 / 全选 / 全不选 / 设为预选
    card(ui, palette, Some("日常项目"), None, |ui| {
        ui.columns(4, |cols| {
            let mk = |col: &mut Ui, label: &str| {
                col.add_sized(
                    Vec2::new(col.available_width(), 22.0),
                    Button::new(RichText::new(label).size(11.0).color(palette.text_primary))
                        .fill(if palette.is_dark {
                            egui::Color32::from_rgb(0x1C, 0x40, 0x76)
                        } else {
                            palette.card_elevated_bg
                        })
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(4)),
                )
            };
            if mk(&mut cols[0], "预选").clicked() {
                actions.push(UiAction::ApplySavedDailyPreset);
            }
            if mk(&mut cols[1], "全选").clicked() {
                view.settings.daily_preset.items = DailyItemId::ALL.to_vec();
            }
            if mk(&mut cols[2], "全不选").clicked() {
                view.settings.daily_preset.items.clear();
            }
            if mk(&mut cols[3], "设为预选").clicked() {
                actions.push(UiAction::SaveDailyPreset);
            }
        });
        ui.add_space(5.0);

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
        // Keep the alliance rows stationary while selecting or clearing tasks.
        ui.colored_label(if view.settings.daily_preset.items.contains(&DailyItemId::Hunt) {
            palette.warning
        } else {
            palette.text_muted
        }, HUNT_NOTICE);

        ui.add_space(5.0);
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
    });

    ui.add_space(6.0);

    // 3. Exact MyPura 2.0.1 Daily Preset Parameters
    card(ui, palette, Some("下列项目执行次数与参数"), None, |ui| {
        let cfg = &mut view.settings.daily_preset;
        let combo_w = (ui.available_width() - 106.0).clamp(110.0, 220.0);

        Grid::new("aoqi_daily_selectors_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("农场最低期望").size(11.0).color(palette.text_secondary));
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

                ui.label(RichText::new("联盟-训练营训练").size(11.0).color(palette.text_secondary));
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

                ui.label(RichText::new("源兽之门").size(11.0).color(palette.text_secondary));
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
        ui.columns(2, |cols| {
            cols[0].horizontal(|ui| {
                ui.label(RichText::new("执行次数").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.count).range(1..=99));
            });
            cols[1].horizontal(|ui| {
                ui.label(RichText::new("灵骑破封").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.ride).range(0..=500));
            });
        });
        ui.columns(2, |cols| {
            cols[0].horizontal(|ui| {
                ui.label(RichText::new("竞技场次").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.arena).range(0..=99));
            });
            cols[1].horizontal(|ui| {
                ui.label(RichText::new("经典次数").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.classic).range(0..=99));
            });
        });
        ui.columns(2, |cols| {
            cols[0].horizontal(|ui| {
                ui.label(RichText::new("传奇次数").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.legend).range(0..=99));
            });
            cols[1].checkbox(
                &mut cfg.mine,
                RichText::new("传说宝矿").size(11.0).color(palette.text_primary),
            );
        });

        ui.add_space(4.0);
        let ratio_sum: u64 = cfg.ratio.iter().copied().map(u64::from).sum();
        let ratio_color = if ratio_sum == 100 {
            palette.success
        } else {
            palette.warning
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("四色比例 (红:绿:黄:紫)")
                    .size(11.0)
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

fn draw_treasure_vault(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("超能宝库"), None, |ui| {
        ui.label(
            RichText::new("选择模式后可请求进入。挑战会消耗次数，结果请在游戏内核对。")
                .size(10.5)
                .color(palette.text_secondary),
        );
        ui.add_space(5.0);

        let cur = (view.settings.daily_preset.vault_mode as usize).min(TREASURE_VAULT_MODES.len() - 1);
        ui.horizontal(|ui| {
            ui.label(RichText::new("宝库模式").size(11.5).color(palette.text_secondary));
            ComboBox::from_id_salt("aoqi_vault_mode_combo")
                .width(130.0)
                .selected_text(TREASURE_VAULT_MODES[cur])
                .show_ui(ui, |ui| {
                    for (i, &lbl) in TREASURE_VAULT_MODES.iter().enumerate() {
                        ui.selectable_value(&mut view.settings.daily_preset.vault_mode, i as u8, lbl);
                    }
                });
        });

        ui.add_space(5.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            for (i, &lbl) in TREASURE_VAULT_MODES.iter().enumerate() {
                let sel = cur == i;
                if ui
                    .add(
                        Button::new(
                            RichText::new(lbl).size(10.5).strong().color(if sel {
                                palette.on_accent
                            } else {
                                palette.text_secondary
                            }),
                        )
                        .fill(if sel { palette.accent } else { palette.card_elevated_bg })
                        .stroke(Stroke::new(1.0, if sel { palette.accent_hover } else { palette.border }))
                        .corner_radius(CornerRadius::same(4))
                        .min_size(Vec2::new(46.0, 22.0)),
                    )
                    .clicked()
                {
                    view.settings.daily_preset.vault_mode = i as u8;
                }
            }
        });

        ui.add_space(6.0);
        ui.add_enabled_ui(view.automation.socket_connected, |ui| ui.horizontal(|ui| {
            if primary_button(ui, palette, "打开超能宝库").clicked() {
                actions.push(UiAction::OpenTreasureVault(
                    view.settings.daily_preset.vault_mode,
                ));
            }
            let cfg = &view.settings.daily_preset;
            if state.daily_confirmation.as_ref() == Some(cfg) {
                if danger_button(ui, palette, "确认挑战").clicked() {
                    state.daily_confirmation = None;
                    actions.push(UiAction::ChallengeTreasureVault(cfg.vault_mode));
                }
                if secondary_button(ui, palette, "取消").clicked() {
                    state.daily_confirmation = None;
                }
            } else if secondary_button(ui, palette, "挑战").clicked() {
                state.daily_confirmation = Some(cfg.clone());
            }
        }));
    });
}

fn draw_legend_furnace(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("传说石熔炉炼化"), None, |ui| {
        let cfg = &mut view.settings.daily_preset;
        let combo_w = (ui.available_width() - 96.0).clamp(110.0, 220.0);

        Grid::new("aoqi_furnace_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                for slot in 0..3 {
                    ui.label(
                        RichText::new(format!("炼化原料 {}", slot + 1))
                            .size(11.0)
                            .color(palette.text_secondary),
                    );
                    let cur_val = cfg.furnace_sources[slot];
                    let cur_lbl = LEGEND_STONE_NAMES
                        .get(cur_val as usize)
                        .copied()
                        .unwrap_or("未选择");
                    ComboBox::from_id_salt(("aoqi_furnace_src", slot))
                        .width(combo_w)
                        .selected_text(cur_lbl)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut cfg.furnace_sources[slot], 255u8, "未选择");
                            for (i, &name) in LEGEND_STONE_NAMES.iter().enumerate() {
                                ui.selectable_value(&mut cfg.furnace_sources[slot], i as u8, name);
                            }
                        });
                    ui.end_row();
                }

                ui.label(RichText::new("目标传说石").size(11.0).strong().color(palette.accent));
                let tgt_lbl = LEGEND_STONE_NAMES
                    .get(cfg.furnace_target as usize)
                    .copied()
                    .unwrap_or(LEGEND_STONE_NAMES[0]);
                ComboBox::from_id_salt("aoqi_furnace_target")
                    .width(combo_w)
                    .selected_text(tgt_lbl)
                    .show_ui(ui, |ui| {
                        for (i, &name) in LEGEND_STONE_NAMES.iter().enumerate() {
                            ui.selectable_value(&mut cfg.furnace_target, i as u8, name);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("炼化次数").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut cfg.furnace_repeat).range(1..=99));
                ui.end_row();
            });

        ui.add_space(5.0);
        let validation = validate_furnace_recipe(cfg.furnace_sources, cfg.furnace_target);
        if let Err(msg) = validation {
            ui.label(RichText::new(msg).size(11.0).color(palette.warning));
        }
        ui.add_space(3.0);
        if ui
            .add_enabled(
                validation.is_ok() && view.automation.socket_connected && state.daily_confirmation.as_ref() != Some(cfg),
                Button::new(RichText::new("开始炼化").size(11.5).strong().color(palette.on_accent))
                    .fill(palette.accent)
                    .corner_radius(CornerRadius::same(5)),
            )
            .clicked()
        {
            state.daily_confirmation = Some(cfg.clone());
        }
        if state.daily_confirmation.as_ref() == Some(cfg) && validation.is_ok() {
            ui.colored_label(palette.warning, format!("将消耗所选原料，炼化 {} 次。结果请在游戏内核对。", cfg.furnace_repeat));
            ui.horizontal(|ui| {
                if danger_button(ui, palette, "确认炼化").clicked() {
                    state.daily_confirmation = None;
                    actions.push(UiAction::RunLegendFurnace {
                        sources: cfg.furnace_sources,
                        target: cfg.furnace_target,
                        repeat: cfg.furnace_repeat,
                    });
                }
                if secondary_button(ui, palette, "取消").clicked() {
                    state.daily_confirmation = None;
                }
            });
        }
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
                    .size(11.0)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{LoginPhase, StageLoad};
    use aoqi_config::{AppSettings, HardwareProfile};
    use aoqi_protocol::AutomationStatusSnapshot;
    use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, Shape};

    // Drive the actual egui controls without connecting to a game server.
    fn click_button(
        ctx: &Context,
        settings: &mut AppSettings,
        state: &mut UiState,
        connected: bool,
        label: &str,
    ) -> Vec<UiAction> {
        let automation = AutomationStatusSnapshot { socket_connected: connected, ..Default::default() };
        let mut actions = Vec::new();
        let mut render = |events| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400., 900.))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let palette = ThemePalette::for_theme(settings.display.theme);
                let mut view = UiViewData {
                    external_page: None,
                    settings, automation: &automation,
                    hardware: &HardwareProfile::from_specs(8192, 4),
                    telemetry: &Default::default(), world: &Default::default(),
                    ram_series: &[], fps_series: &[], recent_logs: &[], recent_ei_calls: &[],
                    recent_packets: &[], stage_texture: None, stage_load: StageLoad::Ready,
                    login_phase: LoginPhase::Idle, pending_login_url: None, login_status_text: "",
                    saved_replays: &[], formations: &[], toast_message: None,
                };
                draw(ui, &palette, state, &mut view, &mut actions);
            });
            output.textures_delta.clear();
            output.shapes
        };
        let shapes = render(vec![]);
        let pos = shapes.iter().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect().center()),
            _ => None,
        }).unwrap_or_else(|| panic!("missing control {label}"));
        let button = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Default::default(),
        };
        render(vec![Event::PointerMoved(pos), button(true), button(false)]);
        actions
    }

    #[test]
    fn daily_confirmation_cannot_be_bypassed_by_reclick_or_parameter_edits() {
        let ctx = Context::default();
        let mut state = UiState::new();
        let mut settings = AppSettings::default();
        settings.daily_preset.items = vec![DailyItemId::Donate];
        let mut click = |label, connected, settings: &mut AppSettings| {
            click_button(&ctx, settings, &mut state, connected, label)
        };
        assert!(click("核对并执行", false, &mut settings).is_empty());
        assert!(click("核对并执行", true, &mut settings).is_empty());
        assert!(click("核对并执行", true, &mut settings).is_empty());
        settings.daily_preset.count = 2;
        assert!(click("核对并执行", true, &mut settings).is_empty());
        assert!(click("取消", true, &mut settings).is_empty());
        assert!(click("核对并执行", true, &mut settings).is_empty());
        assert_eq!(click("确认执行", true, &mut settings), vec![UiAction::StartDaily]);
    }

    #[test]
    fn vault_and_furnace_wait_for_explicit_confirmation() {
        let mut state = UiState::new();
        let mut settings = AppSettings::default();
        for (tab, label, confirmation, expected) in [
            (DailySubTab::Vault, "挑战", "确认挑战", UiAction::ChallengeTreasureVault(0)),
            (DailySubTab::Furnace, "开始炼化", "确认炼化", UiAction::RunLegendFurnace {
                sources: [0, 1, 2], target: 7, repeat: 1,
            }),
        ] {
            let ctx = Context::default();
            state.daily_sub_tab = tab;
            assert!(click_button(&ctx, &mut settings, &mut state, true, label).is_empty());
            assert_eq!(click_button(&ctx, &mut settings, &mut state, true, confirmation), vec![expected]);
        }
    }
}
