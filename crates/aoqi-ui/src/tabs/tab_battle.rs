//! Tab 6 — 阵容 (1:1 aligned with MyPura 2.0.1:
//! 3 sub-tabs 「阵型解析」官方/My阵型码+九宫格预览+连战布阵 · 「阵型管理」本地阵型库+背包码管理 · 「攻略封印」关卡搜索+封印精灵管理).
//! Also exports `draw_replay_inspector` used by `刷关 -> 战斗回放`.

use aoqi_protocol::{
    BattleSummary, FormationSlot, FormationSpec, FORMATION_TYPE_PRESETS,
};
use egui::{
    Align2, Button, Color32, ComboBox, CornerRadius, DragValue, FontId, Frame, Grid, Margin, Pos2,
    Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::state::{LineupSubTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, danger_button, format_damage_zh, metric_tile, mini_action_button, primary_button,
    secondary_button, section_label, status_pill, tag_badge, toggle_row,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Sub-tab switcher: 阵型解析 | 阵型管理 | 攻略封印 (exact MyPura 2.0.1 阵容 layout)
    ui.columns(LineupSubTab::ALL.len(), |cols| {
        for (idx, sub) in LineupSubTab::ALL.iter().copied().enumerate() {
            let selected = state.lineup_sub_tab == sub;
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
                state.lineup_sub_tab = sub;
            }
        }
    });
    ui.add_space(6.0);

    match state.lineup_sub_tab {
        LineupSubTab::Parse => draw_formation_parser(ui, palette, state, actions),
        LineupSubTab::Manage => {
            draw_strategy_and_formations(ui, palette, state, view, actions);
            ui.add_space(6.0);
            draw_bag_codes_card(ui, palette, state, view, actions);
        }
        LineupSubTab::Strategy => draw_strategy_seal_card(ui, palette, state, view, actions),
    }
}

fn draw_formation_parser(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("阵型解析与一键布阵"), None, |ui| {
        if ui.add(
            egui::TextEdit::multiline(&mut state.formation_code_input)
                .desired_rows(2)
                .desired_width((ui.available_width() - 8.0).max(120.0))
                .hint_text("粘贴官方阵型码、My 阵型码 (AOQI-F1|...) 或 站位:精灵ID"),
        ).changed() { state.parsed_formation_preview = None; }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if primary_button(ui, palette, "解析阵型").clicked() {
                let raw = state.formation_code_input.trim().to_owned();
                if let Ok(spec) = aoqi_protocol::decode_formation_code(&raw) {
                    state.parsed_formation_preview = Some(spec);
                }
                actions.push(UiAction::ParseFormationCode(raw));
            }
            if secondary_button(ui, palette, "读取当前阵容").clicked() {
                actions.push(UiAction::ReadLiveFormation);
            }
            if let Some(ref spec) = state.parsed_formation_preview.clone() {
                if secondary_button(ui, palette, "保存到本地").clicked() {
                    actions.push(UiAction::AddFormation(spec.clone()));
                }
                if secondary_button(ui, palette, "复制阵型码").clicked() {
                    actions.push(UiAction::CopyFormationCode(spec.clone()));
                }
            }
        });

        ui.add_space(6.0);
        if let Some(ref spec) = state.parsed_formation_preview.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&spec.name).size(12.0).strong().color(palette.text_primary));
                if !spec.tag.is_empty() {
                    tag_badge(ui, palette.accent, &spec.tag);
                }
                if let Some(&(_, _, buff)) = FORMATION_TYPE_PRESETS
                    .iter()
                    .find(|&&(_, n, _)| n == spec.tag)
                {
                    ui.label(RichText::new(buff).size(10.5).color(palette.secondary_accent));
                }
            });
            ui.add_space(4.0);
            // Visual 3x3 九宫格 preview (slots 1..=9) — exact equal 3 columns, zero horizontal overflow
            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for row in 0u8..3 {
                        ui.columns(3, |cols| {
                            for col in 0u8..3 {
                                let slot_num = row * 3 + col + 1;
                                let found = spec.slots.iter().find(|s| {
                                    let offset = u8::from(spec.slots.iter().any(|s| s.slot_index == 0));
                                    s.slot_index.checked_add(offset) == Some(slot_num)
                                });
                                Frame::new()
                                    .fill(if found.is_some() {
                                        palette.tint_bg(palette.accent)
                                    } else {
                                        palette.card_elevated_bg
                                    })
                                    .stroke(Stroke::new(
                                        1.0,
                                        if found.is_some() {
                                            palette.accent
                                        } else {
                                            palette.border
                                        },
                                    ))
                                    .corner_radius(CornerRadius::same(4))
                                    .inner_margin(Margin::same(4))
                                    .show(&mut cols[col as usize], |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.set_min_height(34.0);
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(format!("{slot_num}号位"))
                                                    .size(9.5)
                                                    .color(palette.text_muted),
                                            );
                                            if let Some(s) = found {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&s.pet_name)
                                                            .size(10.5)
                                                            .strong()
                                                            .color(palette.text_primary),
                                                    )
                                                    .truncate(),
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new("空位")
                                                        .size(10.0)
                                                        .color(palette.text_muted),
                                                );
                                            }
                                        });
                                    });
                            }
                        });
                        if row < 2 {
                            ui.add_space(4.0);
                        }
                    }
                });

            ui.add_space(5.0);
            ui.horizontal(|ui| {
                if primary_button(ui, palette, "应用此阵型").clicked() {
                    actions.push(UiAction::ApplyPreview { spec: spec.clone(), chain: false });
                }
                if secondary_button(ui, palette, "应用到连战")
                    .on_hover_text("发送当前预览的连战布阵请求，提交后请在双阵挑战页检查两队站位")
                    .clicked()
                {
                    actions.push(UiAction::ApplyPreview { spec: spec.clone(), chain: true });
                }
            });
        } else {
            ui.label(
                RichText::new("粘贴阵型码后选择「解析阵型」核对站位。应用预览不会修改本地阵型库。")
                    .size(11.0)
                    .color(palette.text_muted),
            );
        }
    });
}

fn draw_bag_codes_card(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("进化前后核对"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut view.settings.game.sync_evolved_packages, "同步本地背包码");
            ui.checkbox(&mut view.settings.game.restore, "生成回位预览");
        });
        ui.weak("进化前先记录阵容。进化后将新精灵上阵，保持其他站位不变，15 分钟内再次读取。");
        if let Some(summary) = state.evolution_record.as_ref() {
            ui.label(RichText::new(summary).size(11.5).color(palette.secondary_accent));
            ui.horizontal_wrapped(|ui| {
                if primary_button(ui, palette, "读取并核对变化").clicked() {
                    actions.push(UiAction::CompareAfterEvolution);
                }
                if secondary_button(ui, palette, "清除记录").clicked() {
                    actions.push(UiAction::ClearEvolutionRecord);
                }
            });
        } else if primary_button(ui, palette, "记录进化前阵容").clicked() {
            actions.push(UiAction::RecordBeforeEvolution);
        }
    });
    ui.add_space(6.0);
    card(ui, palette, Some("背包码管理"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            let input_w = (ui.available_width() - 156.0).clamp(110.0, 220.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.bag_preset_name_input)
                    .desired_width(input_w)
                    .hint_text("请输入背包名称"),
            );
            if primary_button(ui, palette, "保存背包").clicked() {
                actions.push(UiAction::SaveBagCode(
                    state.bag_preset_name_input.trim().to_owned(),
                ));
            }
            if danger_button(ui, palette, "清空背包").clicked() {
                actions.push(UiAction::ClearBag);
            }
        });

        ui.add_space(4.0);
        if view.settings.game.bag_presets.is_empty() {
            ui.label(
                RichText::new("暂无本地背包码，点击「保存背包」即可记录普通背包中的精灵顺序。")
                    .size(11.0)
                    .color(palette.text_muted),
            );
        } else {
            let presets = view.settings.game.bag_presets.clone();
            for bp in &presets {
                Frame::new()
                    .fill(palette.card_elevated_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::symmetric(7, 4))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&bp.name).size(11.5).strong().color(palette.text_primary));
                            tag_badge(ui, palette.secondary_accent, &format!("{} 只", bp.pet_ids.len()));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if mini_action_button(ui, palette, "删除").clicked() {
                                    actions.push(UiAction::RemoveBagCode(bp.name.clone()));
                                }
                                if mini_action_button(ui, palette, "应用选中").clicked() {
                                    actions.push(UiAction::ApplyBagCode(bp.name.clone()));
                                }
                            });
                        });
                        ui.label(RichText::new(&bp.code).size(10.5).color(palette.text_secondary));
                    });
                ui.add_space(3.0);
            }
        }
    });
}

fn draw_strategy_seal_card(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    _actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("攻略筛选与封印精灵管理"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            let input_w = (ui.available_width() - 108.0).clamp(110.0, 220.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.strategy_stage_search)
                    .desired_width(input_w)
                    .hint_text("搜索关卡或大组名"),
            );
            ui.checkbox(
                &mut state.strategy_only_usable,
                RichText::new("只看我能用的").size(10.5).color(palette.text_primary),
            );
        });
        ui.add_space(4.0);
        toggle_row(
            ui,
            palette,
            "自动保存刷关达标回放",
            None,
            &mut view.settings.strategy.auto_save_matched_replays,
        );

        ui.add_space(5.0);
        section_label(ui, palette, "已封印精灵（攻略查询中自动排除）");
        ui.horizontal_wrapped(|ui| {
            let input_w = (ui.available_width() - 122.0).clamp(100.0, 220.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.new_exclusion_input)
                    .desired_width(input_w)
                    .hint_text("输入要封印的精灵名或ID"),
            );
            if primary_button(ui, palette, "封印").clicked() {
                let s = state.new_exclusion_input.trim();
                if !s.is_empty() && !view.settings.strategy.exclusions.iter().any(|x| x == s) {
                    view.settings.strategy.exclusions.push(s.to_owned());
                    state.new_exclusion_input.clear();
                }
            }
            if !view.settings.strategy.exclusions.is_empty()
                && danger_button(ui, palette, "清空").clicked()
            {
                view.settings.strategy.exclusions.clear();
            }
        });
        ui.add_space(4.0);
        if view.settings.strategy.exclusions.is_empty() {
            ui.label(RichText::new("暂无封印精灵。").size(11.0).color(palette.text_muted));
        } else {
            let mut rm: Option<usize> = None;
            ui.horizontal_wrapped(|ui| {
                for (i, ex) in view.settings.strategy.exclusions.iter().enumerate() {
                    Frame::new()
                        .fill(palette.card_elevated_bg)
                        .stroke(Stroke::new(1.0, palette.warning))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(ex).size(11.0).color(palette.text_primary));
                            if ui.small_button(RichText::new("×").color(palette.danger)).clicked() {
                                rm = Some(i);
                            }
                        });
                }
            });
            if let Some(i) = rm {
                view.settings.strategy.exclusions.remove(i);
            }
        }
    });
}

pub(crate) fn draw_replay_inspector(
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
                        .desired_width((ui.available_width() - 104.0).max(110.0))
                        .hint_text(r"输入战报 JSON 路径 (如 222.json)"),
                );
                if secondary_button(ui, palette, if state.replay_path_input.trim().is_empty() { "浏览文件" } else { "加载文件" }).clicked() {
                    let p = state.replay_path_input.trim();
                    if !p.is_empty() {
                        actions.push(UiAction::LoadReplayFromPath(p.to_owned()));
                    } else {
                        actions.push(UiAction::Browse(crate::state::LocalFile::Replay));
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
                                    "校验通过 · #{} · {}段 · {}次行动",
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
                            "[{tag}] #{} · {} vs {} ({}段)",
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
                            let (win_col, win_txt) = match summary.victory_a {
                                Some(true) => (palette.success, "A 方胜利"),
                                Some(false) => (palette.danger, "B 方胜利"),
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
                        tag_badge(ui, palette.accent, &format!("{} 段战报", summary.rounds));
                        tag_badge(ui, palette.text_secondary, &format!("{} 次行动", summary.total_actions));
                    });
                    ui.horizontal_wrapped(|ui| {
                        for (side, survival) in [("A", summary.survival_a), ("B", summary.survival_b)] {
                            let note = survival.map_or_else(|| "未确认".to_owned(),
                                |team| format!("{}/{}", team.alive, team.total));
                            tag_badge(ui, palette.text_secondary, &format!("{side} 方存活 {note}"));
                        }
                    }).response.on_hover_text("按初始阵容成员的最后一条生命值记录统计。记录不完整时不推断胜负。");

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
                ui.label(RichText::new("有行动的分段").size(12.0).color(palette.text_secondary));
                if ui
                    .selectable_label(state.turn_log_round_filter.is_none(), "全部")
                    .clicked()
                {
                    state.turn_log_round_filter = None;
                }
                for r in 0..summary.rounds.min(12) {
                    if !summary.turn_log.iter().any(|turn| turn.round_index == r) {
                        continue;
                    }
                    if ui
                        .selectable_label(
                            state.turn_log_round_filter == Some(r),
                            format!("第 {} 段", r + 1),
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
                                        RichText::new(format!("#{}", turn.round_index + 1))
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
                                    RichText::new("该段无行动记录")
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
                    if mini_action_button(ui, palette, "导入阵型库").clicked() {
                        actions.push(UiAction::Browse(crate::state::LocalFile::FormationLibrary));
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
