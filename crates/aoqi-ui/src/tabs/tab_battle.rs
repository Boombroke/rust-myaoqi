//! Tab 4 — 战斗与策略 (BattleMode 0/1/2, 1x..10x speed, full MyPura gameplay
//! toggles & cosmetics, Interactive Battle Replay Inspector, Strategy &
//! Formation Library editor).

use aoqi_protocol::{
    BattleMode, BattleSummary, FormationSlot, FormationSpec, ModelTransmogRule,
    CARD_SURFACE_PRESETS, FORMATION_TYPE_PRESETS, USER_SKIN_PRESETS,
};
use egui::{
    Align2, Button, Color32, ComboBox, CornerRadius, DragValue, FontId, Frame, Grid, Margin, Pos2,
    Rect, RichText, ScrollArea, Sense, Slider, Stroke, StrokeKind, Ui, Vec2,
};

use crate::state::{UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, format_damage_zh, metric_tile, mini_action_button, primary_button, secondary_button,
    section_label, status_pill, tag_badge, toggle_row,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // 1. Battle Mode & Speed Control Card
    card(ui, palette, Some("战斗模式与倍速"), None, |ui| {
        ui.columns(3, |cols| {
            for (idx, mode) in BattleMode::ALL.iter().copied().enumerate() {
                let selected = view.settings.game.battle_mode == mode;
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
                let color = if selected {
                    palette.on_accent
                } else {
                    palette.text_secondary
                };
                let short_label = match mode {
                    BattleMode::Full => "完整动画",
                    BattleMode::Simplified => "精简加速",
                    BattleMode::UltraFast => "极速跳过",
                };
                if cols[idx]
                    .add_sized(
                        Vec2::new(cols[idx].available_width(), 26.0),
                        Button::new(RichText::new(short_label).size(11.5).strong().color(color))
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(5)),
                    )
                    .clicked()
                {
                    view.settings.game.battle_mode = mode;
                    actions.push(UiAction::SetBattleMode(mode));
                }
            }
        });

        ui.add_space(5.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("倍速").size(11.5).color(palette.text_secondary));
            if ui
                .add(Slider::new(&mut view.settings.performance.speed, 1..=10).suffix("x"))
                .changed()
            {
                actions.push(UiAction::SetSpeed(view.settings.performance.speed));
            }
        });
        ui.columns(6, |cols| {
            for (idx, sp) in [1u8, 2, 3, 5, 8, 10].iter().copied().enumerate() {
                let sel = view.settings.performance.speed == sp;
                if cols[idx]
                    .add_sized(
                        Vec2::new(cols[idx].available_width(), 22.0),
                        Button::new(
                            RichText::new(format!("{sp}x"))
                                .size(11.0)
                                .strong()
                                .color(if sel {
                                    palette.on_accent
                                } else {
                                    palette.text_secondary
                                }),
                        )
                        .fill(if sel {
                            palette.accent
                        } else {
                            palette.card_elevated_bg
                        })
                        .stroke(Stroke::new(
                            1.0,
                            if sel { palette.accent_hover } else { palette.border },
                        ))
                        .corner_radius(CornerRadius::same(4)),
                    )
                    .clicked()
                {
                    view.settings.performance.speed = sp;
                    actions.push(UiAction::SetSpeed(sp));
                }
            }
        });
    });

    ui.add_space(6.0);

    // 2. Authentic MyPura 2.0.1 Battle, Evolution, Model Transmog & Cosmetics Card
    card(ui, palette, Some("战斗 · 进化与外观"), None, |ui| {
        let g = &mut view.settings.game;
        Grid::new("aoqi_battle_toggles_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                toggle_row(
                    ui,
                    palette,
                    "自动回血",
                    Some("手动和刷关战斗自动回血"),
                    &mut g.auto_recovery,
                );
                toggle_row(
                    ui,
                    palette,
                    "完整战斗特效",
                    Some("保留全部战斗技能与粒子特效"),
                    &mut g.full_battle_effects,
                );
                ui.end_row();

                toggle_row(
                    ui,
                    palette,
                    "自动回溯原位",
                    Some("精灵选择继承进化时保持背包顺序"),
                    &mut g.restore,
                );
                toggle_row(
                    ui,
                    palette,
                    "自动设置精英",
                    Some("精灵选择领取或进化时自动设置为精英"),
                    &mut g.auto_elite,
                );
                ui.end_row();

                toggle_row(
                    ui,
                    palette,
                    "继承同步背包码",
                    Some("精灵选择继承进化时同步更新背包码"),
                    &mut g.sync_evolved_packages,
                );
                toggle_row(
                    ui,
                    palette,
                    "稀有源兽提醒",
                    Some("执行日常期间获得稀有源兽将会通知"),
                    &mut g.rare_reminder,
                );
                ui.end_row();

                toggle_row(
                    ui,
                    palette,
                    "背包 H5 模型",
                    Some("即时切换，缺少资源时使用原模型"),
                    &mut g.backpack_hd,
                );
                toggle_row(
                    ui,
                    palette,
                    "滚轮调整控件",
                    Some("兼容 Pro 滚轮操作"),
                    &mut g.wheel_adjust_controls,
                );
                ui.end_row();

                toggle_row(
                    ui,
                    palette,
                    "战斗改模",
                    Some("在战斗中按下方改模规则替换精灵外观"),
                    &mut g.model_battle,
                );
                toggle_row(
                    ui,
                    palette,
                    "背包改模",
                    Some("在背包中按改模规则替换精灵外观"),
                    &mut g.model_bag,
                );
                ui.end_row();
            });

        ui.add_space(5.0);
        let sel_w = (ui.available_width() - 78.0).clamp(110.0, 200.0);
        Grid::new("aoqi_cosmetic_presets_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("荣誉卡面").size(11.5).color(palette.text_secondary));
                let cur_card = CARD_SURFACE_PRESETS
                    .iter()
                    .find(|&&(id, _)| id == g.card_surface)
                    .map(|&(_, n)| n)
                    .unwrap_or("自定义");
                ComboBox::from_id_salt("combo_card_surface")
                    .width(sel_w)
                    .selected_text(cur_card)
                    .show_ui(ui, |ui| {
                        for &(id, label) in CARD_SURFACE_PRESETS {
                            ui.selectable_value(&mut g.card_surface, id, label);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("形象卡").size(11.5).color(palette.text_secondary));
                let cur_skin = USER_SKIN_PRESETS
                    .iter()
                    .find(|&&(id, _)| id == g.user_skin)
                    .map(|&(_, n)| n)
                    .unwrap_or("自定义");
                ComboBox::from_id_salt("combo_user_skin")
                    .width(sel_w)
                    .selected_text(cur_skin)
                    .show_ui(ui, |ui| {
                        for &(id, label) in USER_SKIN_PRESETS {
                            ui.selectable_value(&mut g.user_skin, id, label);
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("自定义段位").size(11.5).color(palette.text_secondary));
                ui.add(DragValue::new(&mut g.ranking).range(0..=9999));
                ui.end_row();
            });

        // Compact MyPura Model Transmog Rule Editor & Code Import/Share
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if state.model_rules_for_bag {
                    "背包改模规则"
                } else {
                    "战斗改模规则"
                })
                .size(11.5)
                .strong()
                .color(palette.secondary_accent),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if mini_action_button(
                    ui,
                    palette,
                    if state.model_rules_for_bag { "切战斗" } else { "切背包" },
                )
                .clicked()
                {
                    state.model_rules_for_bag = !state.model_rules_for_bag;
                }
                if mini_action_button(ui, palette, "分享码").clicked() {
                    actions.push(UiAction::CopyModelRulesCode {
                        for_bag: state.model_rules_for_bag,
                    });
                }
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.add(
                DragValue::new(&mut state.new_model_src_id)
                    .range(0..=99_999)
                    .prefix("原:"),
            );
            ui.label("→");
            ui.add(
                DragValue::new(&mut state.new_model_dst_id)
                    .range(0..=99_999)
                    .prefix("目标:"),
            );
            if mini_action_button(ui, palette, "添加").clicked()
                && state.new_model_src_id > 0
                && state.new_model_dst_id > 0
                && state.new_model_src_id != state.new_model_dst_id
            {
                let target_list = if state.model_rules_for_bag {
                    &mut g.bag_transmog_rules
                } else {
                    &mut g.model_rules
                };
                if let Some(ex) = target_list
                    .iter_mut()
                    .find(|r| r.source_id == state.new_model_src_id)
                {
                    ex.target_id = state.new_model_dst_id;
                } else {
                    target_list.push(ModelTransmogRule {
                        source_id: state.new_model_src_id,
                        target_id: state.new_model_dst_id,
                    });
                }
            }
        });
        ui.horizontal(|ui| {
            let code_w = (ui.available_width() - 62.0).max(90.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.model_code_input)
                    .desired_width(code_w)
                    .hint_text("导入改模码 (如 1001>2523)"),
            );
            if mini_action_button(ui, palette, "导入").clicked()
                && !state.model_code_input.trim().is_empty()
            {
                actions.push(UiAction::ImportModelRulesCode {
                    code: state.model_code_input.trim().to_owned(),
                    for_bag: state.model_rules_for_bag,
                });
            }
        });
        let active_rules = if state.model_rules_for_bag {
            &mut g.bag_transmog_rules
        } else {
            &mut g.model_rules
        };
        if !active_rules.is_empty() {
            let mut rm_rule: Option<usize> = None;
            ui.horizontal_wrapped(|ui| {
                for (i, r) in active_rules.iter().enumerate() {
                    Frame::new()
                        .fill(palette.card_elevated_bg)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(5, 2))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("{}>{}", r.source_id, r.target_id))
                                    .size(10.5)
                                    .color(palette.text_primary),
                            );
                            if ui
                                .small_button(RichText::new("×").color(palette.danger))
                                .clicked()
                            {
                                rm_rule = Some(i);
                            }
                        });
                }
            });
            if let Some(i) = rm_rule {
                active_rules.remove(i);
            }
        }
    });

    ui.add_space(6.0);

    // 3. Interactive Battle Replay Inspector Card
    draw_replay_inspector(ui, palette, state, view, actions);

    ui.add_space(6.0);

    // 4. Strategy Matching & Formation Presets Card
    draw_strategy_and_formations(ui, palette, state, view, actions);
}

fn draw_replay_inspector(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Collect available battle summaries (live last_battle first if not already in saved_replays)
    let mut replay_refs: Vec<(&str, &BattleSummary)> = Vec::new();
    if let Some(last) = view.world.last_battle.as_ref() {
        if !view
            .saved_replays
            .iter()
            .any(|s| s.battle_id == last.battle_id && last.battle_id != 0)
        {
            replay_refs.push(("最新实时战报", last));
        }
    }
    for s in view.saved_replays {
        replay_refs.push(("本地归档", s));
    }

    if state.selected_replay_index >= replay_refs.len() && !replay_refs.is_empty() {
        state.selected_replay_index = 0;
    }

    card(ui, palette, Some("战报分析"), None, |ui| {
            // Replay file path loader
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.replay_path_input)
                        .desired_width((ui.available_width() - 94.0).max(110.0))
                        .hint_text(r"输入战报 JSON 路径 (如 222.json)"),
                );
                if secondary_button(ui, palette, "加载文件").clicked() {
                    let p = state.replay_path_input.trim();
                    if !p.is_empty() {
                        actions.push(UiAction::LoadReplayFromPath(p.to_owned()));
                    }
                }
            });

            ui.horizontal(|ui| {
                if secondary_button(
                    ui,
                    palette,
                    if state.show_replay_json_import {
                        "收起 JSON 粘贴框"
                    } else {
                        "粘贴 JSON 战报"
                    },
                )
                .clicked()
                {
                    state.show_replay_json_import = !state.show_replay_json_import;
                }
                if secondary_button(ui, palette, "打开战报目录").clicked() {
                    actions.push(UiAction::OpenReplaysFolder);
                }
            });

            if state.show_replay_json_import {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("名称");
                    ui.text_edit_singleline(&mut state.replay_json_name);
                });
                ui.add(
                    egui::TextEdit::multiline(&mut state.replay_json_input)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text(r#"粘贴 {"_cmd":"1019_1_0", "br": {...}} 内容..."#),
                );
                if !state.replay_json_input.trim().is_empty() {
                    match aoqi_automation::analyze_battle_json(&state.replay_json_input) {
                        Ok(preview) => {
                            status_pill(
                                ui,
                                palette.success,
                                &format!(
                                    "校验通过 · #{} · {}回合 · {}次行动",
                                    preview.battle_id, preview.rounds, preview.total_actions
                                ),
                            );
                        }
                        Err(err) => {
                            ui.label(
                                RichText::new(format!("JSON 待完善：{err}"))
                                    .size(11.0)
                                    .color(palette.warning),
                            );
                        }
                    }
                }
                if primary_button(ui, palette, "解析并导入战报").clicked()
                    && !state.replay_json_input.trim().is_empty()
                {
                    actions.push(UiAction::ImportReplayJson {
                        name: state.replay_json_name.trim().to_owned(),
                        json: state.replay_json_input.clone(),
                    });
                }
            }

            ui.add_space(6.0);

            if replay_refs.is_empty() {
                ui.label(
                    RichText::new("尚未加载战报。进入游戏战斗后自动捕获，或在上方导入 222.json / 233.json。")
                        .size(11.5)
                        .color(palette.text_muted),
                );
                return;
            }

            // Replay selector dropdown
            let selected_label = {
                let (tag, s) = replay_refs[state.selected_replay_index];
                format!(
                    "[{tag}] #{} · {} vs {}",
                    s.battle_id,
                    non_empty(&s.player_a, "我方"),
                    non_empty(&s.player_b, "敌方")
                )
            };
            ComboBox::from_id_salt("combo_select_battle_replay")
                .width((ui.available_width() - 4.0).max(160.0))
                .selected_text(selected_label)
                .show_ui(ui, |ui| {
                    for (idx, &(tag, s)) in replay_refs.iter().enumerate() {
                        let lbl = format!(
                            "[{tag}] #{} · {} vs {} ({}回合)",
                            s.battle_id,
                            non_empty(&s.player_a, "我方"),
                            non_empty(&s.player_b, "敌方"),
                            s.rounds
                        );
                        if ui
                            .selectable_value(&mut state.selected_replay_index, idx, lbl)
                            .changed()
                        {
                            state.turn_log_round_filter = None;
                        }
                    }
                });

            let summary = replay_refs[state.selected_replay_index].1;
            ui.add_space(6.0);

            // Player A vs Player B Scoreboard Header
            Frame::new()
                .fill(palette.card_elevated_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(non_empty(&summary.player_a, "我方队伍"))
                                .size(13.0)
                                .strong()
                                .color(palette.accent),
                        );
                        ui.label(
                            RichText::new("VS")
                                .size(11.0)
                                .strong()
                                .color(palette.text_muted),
                        );
                        ui.label(
                            RichText::new(non_empty(&summary.player_b, "敌方目标"))
                                .size(13.0)
                                .strong()
                                .color(palette.danger),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (win_col, win_txt) = match summary.win_flag {
                                Some(1) => (palette.success, "我方胜利"),
                                Some(0) => (palette.danger, "挑战惜败"),
                                _ => (palette.text_muted, "胜负未知"),
                            };
                            status_pill(ui, win_col, win_txt);
                        });
                    });

                    ui.horizontal_wrapped(|ui| {
                        tag_badge(ui, palette.text_secondary, &format!("ID {}", summary.battle_id));
                        if let Some(ai) = summary.activity_id {
                            tag_badge(ui, palette.secondary_accent, &format!("活动 {ai}"));
                        }
                        tag_badge(ui, palette.accent, &format!("{} 回合", summary.rounds));
                        tag_badge(ui, palette.text_secondary, &format!("{} 次行动", summary.total_actions));
                    });

                    ui.add_space(6.0);
                    draw_damage_comparison_bar(
                        ui,
                        palette,
                        summary.total_damage_dealt_a,
                        summary.total_damage_dealt_b,
                    );
                });

            ui.add_space(6.0);

            // Battle KPI tiles (Crits / Blocks / Buff Pool)
            ui.columns(3, |cols| {
                metric_tile(
                    &mut cols[0],
                    palette,
                    "暴击次数",
                    &summary.crit_hits.to_string(),
                    "全场触发",
                    palette.warning,
                );
                metric_tile(
                    &mut cols[1],
                    palette,
                    "格挡次数",
                    &summary.block_hits.to_string(),
                    "全场减伤",
                    palette.secondary_accent,
                );
                metric_tile(
                    &mut cols[2],
                    palette,
                    "Buff 池",
                    &summary.buff_pool_count.to_string(),
                    &summary.cmd,
                    palette.success,
                );
            });

            // Round filter chips + Scrollable Round-by-Round Action Log
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("回合筛选:").size(11.0).color(palette.text_secondary));
                if ui
                    .selectable_label(state.turn_log_round_filter.is_none(), "全部")
                    .clicked()
                {
                    state.turn_log_round_filter = None;
                }
                for r in 0..summary.rounds.min(12) {
                    if ui
                        .selectable_label(
                            state.turn_log_round_filter == Some(r),
                            format!("R{}", r + 1),
                        )
                        .clicked()
                    {
                        state.turn_log_round_filter = Some(r);
                    }
                }
            });

            ui.add_space(4.0);
            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("aoqi_battle_turn_log_scroll")
                        .max_height(180.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut shown = 0usize;
                            for turn in &summary.turn_log {
                                if let Some(filter_r) = state.turn_log_round_filter {
                                    if turn.round_index != filter_r {
                                        continue;
                                    }
                                }
                                shown += 1;
                                let side_color = if turn.actor_side == 0 {
                                    palette.accent
                                } else {
                                    palette.danger
                                };
                                let side_tag = if turn.actor_side == 0 { "我" } else { "敌" };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("R{}", turn.round_index + 1))
                                            .size(10.5)
                                            .monospace()
                                            .color(palette.text_muted),
                                    );
                                    tag_badge(ui, side_color, side_tag);
                                    let owner = if turn.actor_owner.is_empty() {
                                        format!("单位#{}", turn.actor_id.unwrap_or(0))
                                    } else {
                                        turn.actor_owner.clone()
                                    };
                                    ui.label(
                                        RichText::new(owner)
                                            .size(11.5)
                                            .color(palette.text_primary),
                                    );
                                    if let Some(sk) = turn.skill_id {
                                        ui.label(
                                            RichText::new(format!("技{sk}"))
                                                .size(10.5)
                                                .monospace()
                                                .color(palette.text_muted),
                                        );
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "-{}",
                                                    format_damage_zh(turn.total_damage)
                                                ))
                                                .size(11.5)
                                                .strong()
                                                .monospace()
                                                .color(side_color),
                                            );
                                            if turn.had_crit {
                                                tag_badge(ui, palette.warning, "暴击");
                                            }
                                            if turn.had_block {
                                                tag_badge(ui, palette.secondary_accent, "格挡");
                                            }
                                        },
                                    );
                                });
                            }
                            if shown == 0 {
                                ui.label(
                                    RichText::new("该回合无行动记录")
                                        .size(11.0)
                                        .color(palette.text_muted),
                                );
                            }
                        });
                });
        },
    );
}

fn draw_damage_comparison_bar(
    ui: &mut Ui,
    palette: &ThemePalette,
    dmg_a: i64,
    dmg_b: i64,
) {
    let a = dmg_a.max(0) as f64;
    let b = dmg_b.max(0) as f64;
    let total = (a + b).max(1.0);
    let frac_a = (a / total).clamp(0.0, 1.0) as f32;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("我方输出 {}", format_damage_zh(dmg_a)))
                .size(11.0)
                .strong()
                .color(palette.accent),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("敌方输出 {}", format_damage_zh(dmg_b)))
                    .size(11.0)
                    .strong()
                    .color(palette.danger),
            );
        });
    });

    let desired = Vec2::new(ui.available_width().max(100.0), 14.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter();
    let r = CornerRadius::same(7);
    painter.rect(
        rect,
        r,
        Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 195),
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );

    let split_x = rect.min.x + rect.width() * frac_a;
    if frac_a > 0.01 {
        let left_rect = Rect::from_min_max(rect.min, Pos2::new(split_x, rect.max.y));
        painter.rect_filled(
            left_rect,
            r,
            Color32::from_rgba_unmultiplied(palette.accent.r(), palette.accent.g(), palette.accent.b(), 215),
        );
    }

    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        format!("{:.0}% / {:.0}%", frac_a * 100.0, (1.0 - frac_a) * 100.0),
        FontId::monospace(10.0),
        Color32::WHITE,
    );
}

fn draw_strategy_and_formations(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("策略与阵型库"), None, |ui| {
        toggle_row(
            ui,
            palette,
            "命中策略时自动保存战报",
            None,
            &mut view.settings.strategy.auto_save_matched_replays,
        );

        ui.horizontal(|ui| {
            ui.label("策略名称");
            ui.add(
                egui::TextEdit::singleline(&mut view.settings.strategy.last_name)
                    .desired_width(140.0)
                    .hint_text("如 破阵一队"),
            );
        });

        // Exclusions editor
        section_label(ui, palette, "排除关键字");
            let mut remove_ex: Option<usize> = None;
            ui.horizontal_wrapped(|ui| {
                for (i, ex) in view.settings.strategy.exclusions.iter().enumerate() {
                    Frame::new()
                        .fill(palette.card_elevated_bg)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(ex).size(11.0).color(palette.text_primary));
                            if ui
                                .small_button(RichText::new("×").color(palette.danger))
                                .clicked()
                            {
                                remove_ex = Some(i);
                            }
                        });
                }
            });
            if let Some(idx) = remove_ex {
                view.settings.strategy.exclusions.remove(idx);
            }

            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.new_exclusion_input)
                        .desired_width(160.0)
                        .hint_text("排除对手/技能ID..."),
                );
                if secondary_button(ui, palette, "添加排除").clicked() {
                    let kw = state.new_exclusion_input.trim();
                    if !kw.is_empty()
                        && !view
                            .settings
                            .strategy
                            .exclusions
                            .iter()
                            .any(|e| e == kw)
                    {
                        view.settings.strategy.exclusions.push(kw.to_owned());
                        state.new_exclusion_input.clear();
                    }
                }
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                section_label(ui, palette, &format!("阵型库 ({})", view.formations.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if mini_action_button(ui, palette, "导出").clicked() {
                        actions.push(UiAction::ExportFormations);
                    }
                    if mini_action_button(
                        ui,
                        palette,
                        if state.show_add_formation_form {
                            "收起"
                        } else {
                            "+ 新增"
                        },
                    )
                    .clicked()
                    {
                        state.show_add_formation_form = !state.show_add_formation_form;
                    }
                    if mini_action_button(ui, palette, "读当前阵")
                        .on_hover_text("向服务器查询并复制当前游戏内出战阵容 (PJXExtension/2_2_10)")
                        .clicked()
                    {
                        actions.push(UiAction::ReadLiveFormation);
                    }
                });
            });

            for spec in view.formations {
                Frame::new()
                    .fill(palette.card_elevated_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(7, 5))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&spec.name)
                                    .size(12.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            if !spec.tag.is_empty() {
                                tag_badge(ui, palette.accent, &spec.tag);
                            }
                            tag_badge(ui, palette.text_secondary, &format!("{}位", spec.slots.len()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if ui
                                    .small_button(RichText::new("×").color(palette.danger))
                                    .on_hover_text("删除阵型")
                                    .clicked()
                                {
                                    actions.push(UiAction::RemoveFormation(spec.name.clone()));
                                }
                                if mini_action_button(ui, palette, "一键布阵")
                                    .on_hover_text("向游戏下发此阵型 (PJXExtension/2_2_11)")
                                    .clicked()
                                {
                                    actions.push(UiAction::ApplyFormation(spec.name.clone()));
                                }
                            });
                        });
                        if !spec.notes.is_empty() {
                            ui.label(
                                RichText::new(&spec.notes)
                                    .size(10.5)
                                    .color(palette.text_secondary),
                            );
                        }
                    });
                ui.add_space(3.0);
            }

            if state.show_add_formation_form {
                ui.add_space(4.0);
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.border_strong))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        Grid::new("aoqi_add_formation_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 5.0))
                            .show(ui, |ui| {
                                ui.label("阵型名称");
                                ui.text_edit_singleline(&mut state.new_formation_name);
                                ui.end_row();
                                ui.label("阵型类型");
                                let cur_ft = FORMATION_TYPE_PRESETS
                                    .iter()
                                    .find(|&&(_, n, _)| n == state.new_formation_tag)
                                    .map(|&(_, n, b)| format!("{n} ({b})"))
                                    .unwrap_or_else(|| {
                                        if state.new_formation_tag.is_empty() {
                                            "格挡阵 (格挡率+20%)".to_owned()
                                        } else {
                                            state.new_formation_tag.clone()
                                        }
                                    });
                                ComboBox::from_id_salt("combo_new_formation_type")
                                    .width(165.0)
                                    .selected_text(cur_ft)
                                    .show_ui(ui, |ui| {
                                        for &(_, name, buff) in FORMATION_TYPE_PRESETS {
                                            if ui
                                                .selectable_label(
                                                    state.new_formation_tag == name,
                                                    format!("{name} · {buff}"),
                                                )
                                                .clicked()
                                            {
                                                state.new_formation_tag = name.to_owned();
                                                if state.new_formation_notes.is_empty() {
                                                    state.new_formation_notes = buff.to_owned();
                                                }
                                            }
                                        }
                                    });
                                ui.end_row();
                                ui.label("主力精灵");
                                ui.horizontal(|ui| {
                                    ui.add(DragValue::new(&mut state.new_formation_pet_id).prefix("ID:"));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut state.new_formation_pet_name)
                                            .desired_width(105.0),
                                    );
                                });
                                ui.end_row();
                                ui.label("备注说明");
                                ui.text_edit_singleline(&mut state.new_formation_notes);
                                ui.end_row();
                            });

                        if primary_button(ui, palette, "保存此阵型").clicked() {
                            let name = state.new_formation_name.trim();
                            if !name.is_empty() {
                                let spec = FormationSpec {
                                    name: name.to_owned(),
                                    tag: state.new_formation_tag.trim().to_owned(),
                                    slots: vec![FormationSlot {
                                        slot_index: 0,
                                        pet_id: state.new_formation_pet_id,
                                        pet_name: state.new_formation_pet_name.trim().to_owned(),
                                        power: state.new_formation_power,
                                    }],
                                    notes: state.new_formation_notes.trim().to_owned(),
                                };
                                actions.push(UiAction::AddFormation(spec));
                                state.show_add_formation_form = false;
                            }
                        }
                    });
            }
        },
    );
}

fn non_empty<'a>(s: &'a str, fallback: &'a str) -> &'a str {
    if s.trim().is_empty() {
        fallback
    } else {
        s
    }
}
