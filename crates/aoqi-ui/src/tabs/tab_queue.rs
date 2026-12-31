//! Battle queue, single-stage controls and replay inspector.

use aoqi_protocol::{
    GrindAction, PacketRecordMode, QueueRunState, QueueStage, QueueStopCondition,
};
use egui::{ComboBox, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{GrindSubTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, card_with_header_actions, danger_button, mini_action_button, primary_button,
    progress_bar_rounded, secondary_button, status_pill, tag_badge,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Sub-tab switcher: 单关刷关 | 刷关队列 | 战斗回放 (exact MyPura 2.0.1 刷关 layout)
    ui.columns(GrindSubTab::ALL.len(), |cols| {
        for (idx, sub) in GrindSubTab::ALL.iter().copied().enumerate() {
            let selected = state.grind_sub_tab == sub;
            if cols[idx]
                .add_sized(
                    Vec2::new(cols[idx].available_width(), 24.0),
                    egui::Button::new(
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
                state.confirm_stage_reset = None;
                state.confirm_single_stage = None;
                state.grind_sub_tab = sub;
            }
        }
    });
    ui.add_space(6.0);

    match state.grind_sub_tab {
        GrindSubTab::Single => {
            draw_single_grind_controls(ui, palette, state, view, actions);
            return;
        }
        GrindSubTab::Replay => {
            crate::tabs::tab_battle::draw_replay_inspector(ui, palette, state, view, actions);
            return;
        }
        GrindSubTab::Queue => {}
    }

    let q_snap = &view.automation.queue;
    let state_color = match q_snap.state {
        QueueRunState::Running => palette.success,
        QueueRunState::Paused => palette.warning,
        QueueRunState::Completed => palette.accent,
        QueueRunState::Failed => palette.danger,
        QueueRunState::Cancelled => palette.warning,
        QueueRunState::Idle => palette.text_muted,
    };

    // 1. Compact Queue Control + Live Recording & MyPura Smart Options Card
    card_with_header_actions(
        ui,
        palette,
        Some("全自动刷关队列"),
        None,
        |ui| {
            status_pill(ui, state_color, q_snap.state.label_zh());
            if q_snap.headless_active {
                tag_badge(ui, palette.warning, "无窗口挂机");
            }
            if q_snap.recovered_from_checkpoint {
                tag_badge(ui, palette.secondary_accent, "已续传");
            }
        },
        |ui, ()| {
            // Primary execution controls
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                match q_snap.state {
                    QueueRunState::Running => {
                        if secondary_button(ui, palette, "暂停").clicked() {
                            actions.push(UiAction::PauseQueue);
                        }
                        if danger_button(ui, palette, "停止").clicked() {
                            actions.push(UiAction::CancelQueue);
                        }
                    }
                    QueueRunState::Paused | QueueRunState::Failed => {
                        if primary_button(ui, palette, "继续运行").clicked() {
                            actions.push(UiAction::ResumeQueue);
                        }
                        if danger_button(ui, palette, "停止").clicked() {
                            actions.push(UiAction::CancelQueue);
                        }
                    }
                    _ => {
                        if primary_button(ui, palette, "全自动开始").clicked() {
                            if !view.settings.queue.warned {
                                state.queue_risk_prompt_open = true;
                            } else {
                                actions.push(UiAction::StartQueue);
                            }
                        }
                    }
                }

                if q_snap.state != QueueRunState::Running && secondary_button(ui, palette, "重置进度")
                    .on_hover_text("将所有阶段计数重置回第 1 阶段")
                    .clicked()
                {
                    actions.push(UiAction::ResetQueueProgress);
                }

                if q_snap.state != QueueRunState::Running && secondary_button(ui, palette, "恢复断点")
                    .on_hover_text("读取上次进度，核对后手动继续")
                    .clicked()
                {
                    actions.push(UiAction::RecoverQueueCheckpoint);
                }
            });

            // Exact MyPura 2.0.1 first-run full-auto grind risk notice
            if state.queue_risk_prompt_open {
                ui.add_space(4.0);
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.warning))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("风险提示：全自动刷关会长时间连续发送挑战请求，可能被游戏判定为异常操作，存在账号受限的风险。是否继续？")
                                .size(10.5)
                                .color(palette.warning),
                        );
                        ui.horizontal(|ui| {
                            if primary_button(ui, palette, "我已了解，开始").clicked() {
                                view.settings.queue.warned = true;
                                state.queue_risk_prompt_open = false;
                                actions.push(UiAction::StartQueue);
                            }
                            if secondary_button(ui, palette, "取消").clicked() {
                                state.queue_risk_prompt_open = false;
                            }
                        });
                    });
            }

            // Live status & progress
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if let Some(name) = q_snap.current_stage_name.as_deref() {
                    ui.label(
                        RichText::new(format!("当前 #{}：{}", q_snap.current_stage_index + 1, name))
                            .size(11.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                } else {
                    ui.label(
                        RichText::new("可录制游戏关卡指令或编辑下方阶段")
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "胜 {} · 错 {} · 共 {}",
                            q_snap.total_wins, q_snap.consecutive_failures, q_snap.total_runs
                        ))
                        .size(11.0)
                        .color(palette.text_secondary),
                    );
                });
            });
            if !q_snap.last_message.is_empty() {
                ui.label(
                    RichText::new(&q_snap.last_message)
                        .size(10.5)
                        .color(palette.text_secondary),
                );
            }

            ui.add_space(3.0);
            let frac = if q_snap.target_repeat > 0 {
                q_snap.current_repeat as f32 / q_snap.target_repeat as f32
            } else {
                0.0
            };
            progress_bar_rounded(
                ui,
                palette,
                frac,
                &format!("当前阶段 {}/{}", q_snap.current_repeat, q_snap.target_repeat),
                if q_snap.state == QueueRunState::Running {
                    palette.accent
                } else {
                    state_color
                },
            );

            // MyPura Smart Recording & Suicide Bar
            ui.add_space(4.0);
            let target_idx = q_snap
                .current_stage_index
                .min(view.settings.queue.stages.len().saturating_sub(1));
            let rec_normal = matches!(state.record_mode, PacketRecordMode::NormalChallenge(_));
            let rec_reset = matches!(state.record_mode, PacketRecordMode::ResetAction(_));

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                if (if rec_normal {
                    danger_button(ui, palette, "停止录制")
                } else {
                    secondary_button(ui, palette, "录制常规")
                })
                .on_hover_text("开启后在游戏内点击任意挑战按钮，自动捕获真实关卡协议写入阶段")
                .clicked()
                {
                    let next = if rec_normal {
                        PacketRecordMode::Idle
                    } else {
                        PacketRecordMode::NormalChallenge(target_idx)
                    };
                    state.record_mode = next;
                    actions.push(UiAction::ToggleRecordPacket(next));
                }

                if (if rec_reset {
                    danger_button(ui, palette, "停录重置")
                } else {
                    secondary_button(ui, palette, "录制重置")
                })
                .on_hover_text("开启后在游戏内点击重置按钮，自动捕获真实重置协议")
                .clicked()
                {
                    let next = if rec_reset {
                        PacketRecordMode::Idle
                    } else {
                        PacketRecordMode::ResetAction(target_idx)
                    };
                    state.record_mode = next;
                    actions.push(UiAction::ToggleRecordPacket(next));
                }

                if secondary_button(ui, palette, "一键送死")
                    .on_hover_text("执行一键送死（请先在战斗设置中关闭自动回血）")
                    .clicked()
                {
                    actions.push(UiAction::TriggerSuicideGrind);
                }
            });

            if state.record_mode != PacketRecordMode::Idle {
                ui.add_space(2.0);
                status_pill(
                    ui,
                    palette.warning,
                    match state.record_mode {
                        PacketRecordMode::NormalChallenge(i) => {
                            format!("正在监听：请在游戏内点击挑战（写入 #{}）", i + 1)
                        }
                        PacketRecordMode::ResetAction(i) => {
                            format!("正在监听：请在游戏内点击重置（写入 #{}）", i + 1)
                        }
                        PacketRecordMode::Idle => String::new(),
                    }
                    .as_str(),
                );
            }

            // MyPura Exact 2-Row Smart Grind Checkboxes
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(7.0, 3.0);
                ui.checkbox(
                    &mut view.settings.queue.headless,
                    RichText::new("挂机（无窗口）").size(11.5).color(palette.text_primary),
                )
                .on_hover_text("运行时暂停画面渲染降低占用，队列结束自动恢复画面");
                ui.checkbox(
                    &mut view.settings.queue.notify,
                    RichText::new("系统提示").size(11.5).color(palette.text_primary),
                );
                ui.checkbox(
                    &mut view.settings.queue.speak,
                    RichText::new("语音提示").size(11.5).color(palette.text_primary),
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 3.0);
                ui.add_enabled_ui(!queue_active(q_snap.state), |ui| {
                    ui.checkbox(&mut view.settings.queue.auto_ride_charge, "检查灵骑次数")
                        .on_hover_text("每场前刷新余量。默认耗尽后暂停，也可授权限额自动补充。");
                });
                ui.checkbox(
                    &mut view.settings.queue.hospital_heal,
                    RichText::new("医院回血").size(11.5).color(palette.text_primary),
                )
                .on_hover_text("战后前往精灵医院自动恢复血量");
            });
            ride_controls(ui, palette, q_snap, &mut view.settings.queue, view.world, actions);
            if let Some(status) = &state.ride_status {
                ui.weak(status);
            }
        },
    );

    ui.add_space(6.0);

    // 2. Editable Multi-Stage Queue List (Immediately Visible Above the Fold!)
    let stage_count = view.settings.queue.stages.len();
    let show_add_now = state.show_add_stage_form;
    card_with_header_actions(
        ui,
        palette,
        Some(&format!("阶段队列 ({stage_count})")),
        None,
        |ui| {
            let toggle_text = if show_add_now { "收起" } else { "+ 加入队尾" };
            mini_action_button(ui, palette, toggle_text).clicked()
        },
        |ui, toggle_add_form| {
            if toggle_add_form {
                state.show_add_stage_form = !state.show_add_stage_form;
            }

            if state.show_add_stage_form {
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.border_strong))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let input_w = (ui.available_width() - 60.0).clamp(110.0, 220.0);
                        Grid::new("aoqi_add_stage_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 5.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new("名称").size(11.5).color(palette.text_secondary));
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.new_stage_name)
                                        .desired_width(input_w),
                                );
                                ui.end_row();

                                ui.label(RichText::new("动作").size(11.5).color(palette.text_secondary));
                                ComboBox::from_id_salt("new_stage_action_combo")
                                    .width(input_w)
                                    .selected_text(state.new_stage_action.label_zh())
                                    .show_ui(ui, |ui| {
                                        for act in GrindAction::ALL {
                                            ui.selectable_value(
                                                &mut state.new_stage_action,
                                                act,
                                                act.label_zh(),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(RichText::new("目标").size(11.5).color(palette.text_secondary));
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.new_stage_target)
                                        .desired_width(input_w)
                                        .hint_text("Ext/Cmd 或关卡代号"),
                                );
                                ui.end_row();

                                ui.label(RichText::new("参数").size(11.5).color(palette.text_secondary));
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        DragValue::new(&mut state.new_stage_repeat)
                                            .range(1..=999)
                                            .prefix("次:"),
                                    );
                                    ui.add(
                                        DragValue::new(&mut state.new_stage_max_failures)
                                            .range(1..=20)
                                            .prefix("错:"),
                                    );
                                    ui.add(
                                        DragValue::new(&mut state.new_stage_cooldown_ms)
                                            .range(100..=30_000)
                                            .suffix("ms"),
                                    );
                                });
                                ui.end_row();
                            });

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut state.new_stage_stop_on_win, "胜利即停");
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if primary_button(ui, palette, "加入队尾").clicked() {
                                    let name = if state.new_stage_name.trim().is_empty() {
                                        "自定义阶段".to_owned()
                                    } else {
                                        state.new_stage_name.trim().to_owned()
                                    };
                                    let target = state.new_stage_target.trim().to_owned();
                                    let mut stage =
                                        QueueStage::new(name, state.new_stage_action, target);
                                    stage.id = format!(
                                        "stage-{}-{}",
                                        view.settings.queue.stages.len() + 1,
                                        stage.target_code.replace('/', "_")
                                    );
                                    stage.repeat = state.new_stage_repeat.max(1);
                                    stage.max_failures = state.new_stage_max_failures.max(1);
                                    stage.cooldown_ms = state.new_stage_cooldown_ms;
                                    stage.stop_on_win = state.new_stage_stop_on_win;
                                    if state.new_stage_stop_on_win {
                                        stage.stop_condition = QueueStopCondition::OnWin;
                                    }
                                    if !state.new_stage_formation.trim().is_empty() {
                                        stage.formation_name =
                                            Some(state.new_stage_formation.trim().to_owned());
                                    }
                                    view.settings.queue.stages.push(stage);
                                    state.show_add_stage_form = false;
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            }

            let mut move_up: Option<usize> = None;
            let mut move_down: Option<usize> = None;
            let mut remove_idx: Option<usize> = None;
            let cur_count = view.settings.queue.stages.len();

            if cur_count == 0 {
                ui.label(
                    RichText::new("队列为空，请先点击「+ 加入队尾」添加阶段。")
                        .size(11.5)
                        .color(palette.text_muted),
                );
            }

            let formation_names: Vec<String> =
                view.formations.iter().map(|f| f.name.clone()).collect();

            for idx in 0..cur_count {
                let stage = &mut view.settings.queue.stages[idx];
                let is_active = q_snap.state == QueueRunState::Running
                    && q_snap.current_stage_index == idx;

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
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(7, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());

                        // Header row: enable checkbox, index, name edit, reorder & delete buttons
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.checkbox(&mut stage.enabled, "");
                            ui.label(
                                RichText::new(format!("#{}", idx + 1))
                                    .size(11.5)
                                    .strong()
                                    .color(if is_active {
                                        palette.accent
                                    } else {
                                        palette.secondary_accent
                                    }),
                            );
                            let name_w = (ui.available_width() - 80.0).clamp(58.0, 152.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut stage.name)
                                    .desired_width(name_w)
                                    .hint_text("阶段名称"),
                            );

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                if ui
                                    .small_button(RichText::new("×").color(palette.danger))
                                    .on_hover_text("移除")
                                    .clicked()
                                {
                                    remove_idx = Some(idx);
                                }
                                if ui
                                    .add_enabled(idx + 1 < cur_count, egui::Button::new("▼").small())
                                    .on_hover_text("下移")
                                    .clicked()
                                {
                                    move_down = Some(idx);
                                }
                                if ui
                                    .add_enabled(idx > 0, egui::Button::new("▲").small())
                                    .on_hover_text("上移")
                                    .clicked()
                                {
                                    move_up = Some(idx);
                                }
                            });
                        });

                        if let Some(rec) = stage.recorded_summary() {
                            ui.add_space(2.0);
                            tag_badge(ui, palette.success, &format!("已录协议: {rec}"));
                        }

                        ui.add_space(3.0);
                        let field_w = (ui.available_width() - 50.0).clamp(110.0, 220.0);
                        Grid::new(("aoqi_queue_stage_grid", idx))
                            .num_columns(2)
                            .spacing(Vec2::new(6.0, 4.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new("动作").size(11.0).color(palette.text_secondary));
                                ComboBox::from_id_salt(("stage_action", idx))
                                    .width(field_w)
                                    .selected_text(stage.action.label_zh())
                                    .show_ui(ui, |ui| {
                                        for act in GrindAction::ALL {
                                            ui.selectable_value(
                                                &mut stage.action,
                                                act,
                                                act.label_zh(),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(RichText::new("条件").size(11.0).color(palette.text_secondary));
                                ComboBox::from_id_salt(("stage_stop_cond", idx))
                                    .width(field_w)
                                    .selected_text(stage.stop_condition.label_zh())
                                    .show_ui(ui, |ui| {
                                        for cond in QueueStopCondition::ALL {
                                            if ui
                                                .selectable_value(
                                                    &mut stage.stop_condition,
                                                    cond,
                                                    cond.label_zh(),
                                                )
                                                .changed()
                                            {
                                                stage.stop_on_win =
                                                    stage.stop_condition == QueueStopCondition::OnWin;
                                            }
                                        }
                                    });
                                ui.end_row();

                                ui.label(RichText::new("目标").size(11.0).color(palette.text_secondary));
                                ui.add(
                                    egui::TextEdit::singleline(&mut stage.target_code)
                                        .desired_width(field_w)
                                        .hint_text("Ext/Cmd 或关卡代号"),
                                );
                                ui.end_row();

                                ui.label(RichText::new("间隔").size(11.0).color(palette.text_secondary));
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.add(
                                        DragValue::new(&mut stage.repeat)
                                            .range(1..=999)
                                            .prefix("次:"),
                                    );
                                    ui.add(
                                        DragValue::new(&mut stage.max_failures)
                                            .range(1..=20)
                                            .prefix("错:"),
                                    );
                                    ui.add(
                                        DragValue::new(&mut stage.cooldown_ms)
                                            .range(100..=30_000)
                                            .suffix("ms"),
                                    );
                                });
                                ui.end_row();
                            });

                        // Smart condition expression editor (AliveExpr / TraitExpr / OnDropItem)
                        if matches!(
                            stage.stop_condition,
                            QueueStopCondition::AliveExpr
                                | QueueStopCondition::TraitExpr
                                | QueueStopCondition::OnDropItem
                        ) {
                            ui.add_space(3.0);
                            let hint = match stage.stop_condition {
                                QueueStopCondition::AliveExpr => "全活 / 全死 / rounds<=2",
                                QueueStopCondition::TraitExpr => "如 damage>=5000000 && crit>=3",
                                QueueStopCondition::OnDropItem => "输入资源面板中的完整名称",
                                _ => "",
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("表达式").size(11.0).color(palette.text_secondary));
                                ui.add(
                                    egui::TextEdit::singleline(&mut stage.condition_expr)
                                        .desired_width((field_w - 8.0).max(90.0))
                                        .hint_text(hint),
                                );
                            });
                            if stage.condition_expr.to_ascii_lowercase().contains("rounds") {
                                ui.label(RichText::new("rounds 统计战报中的全部分段，包含空段。")
                                    .size(12.0).color(palette.text_secondary));
                            }
                            if stage.stop_condition == QueueStopCondition::AliveExpr {
                                ui.label(RichText::new("按 A 方初始阵容最后一次生命值判定，缺记录即暂停。")
                                    .size(12.0).color(palette.text_secondary));
                                ui.horizontal(|ui| {
                                    if mini_action_button(ui, palette, "全活").clicked() {
                                        stage.condition_expr = "全活".to_owned();
                                    }
                                    if mini_action_button(ui, palette, "全死").clicked() {
                                        stage.condition_expr = "全死".to_owned();
                                    }
                                });
                            } else if stage.stop_condition == QueueStopCondition::OnDropItem {
                                ui.label(RichText::new("按挑战前后同名库存增加判定，不区分来源。库存未同步时暂停，次数为上限。")
                                    .size(12.0).color(palette.warning));
                            }
                        }

                        if !formation_names.is_empty() || stage.formation_name.is_some() {
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("阵型")
                                        .size(11.0)
                                        .color(palette.text_secondary),
                                );
                                let cur_f = stage.formation_name.as_deref().unwrap_or("默认当前阵型");
                                ComboBox::from_id_salt(("stage_formation", idx))
                                    .width(field_w)
                                    .selected_text(cur_f)
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(
                                                stage.formation_name.is_none(),
                                                "默认当前阵型",
                                            )
                                            .clicked()
                                        {
                                            stage.formation_name = None;
                                        }
                                        for fname in &formation_names {
                                            let sel = stage.formation_name.as_deref()
                                                == Some(fname.as_str());
                                            if ui.selectable_label(sel, fname).clicked() {
                                                stage.formation_name = Some(fname.clone());
                                            }
                                        }
                                    });
                            });
                            if let Some(name) = stage.formation_name.as_deref() {
                                if let Some(spec) = view.formations.iter().find(|f| f.name == name) {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.weak("每场前核对站位，不符即暂停");
                                        if q_snap.state != QueueRunState::Running
                                            && mini_action_button(ui, palette, "应用此阵型").clicked() {
                                            actions.push(UiAction::ApplyFormation(spec.name.clone()));
                                        }
                                    });
                                } else {
                                    ui.colored_label(palette.warning, "阵型已移除，请重新选择。");
                                }
                            }
                        }
                    });
                ui.add_space(4.0);
            }

            if let Some(i) = move_up {
                view.settings.queue.stages.swap(i - 1, i);
            } else if let Some(i) = move_down {
                view.settings.queue.stages.swap(i, i + 1);
            } else if let Some(i) = remove_idx {
                view.settings.queue.stages.remove(i);
            }
        },
    );
}

fn queue_active(state: QueueRunState) -> bool {
    matches!(state, QueueRunState::Running | QueueRunState::Failed | QueueRunState::Paused)
}

fn ride_controls(
    ui: &mut Ui,
    palette: &ThemePalette,
    snapshot: &aoqi_protocol::QueueRuntimeSnapshot,
    cfg: &mut aoqi_protocol::QueueConfig,
    world: &aoqi_protocol::WorldSnapshot,
    actions: &mut Vec<UiAction>,
) {
    let active = queue_active(snapshot.state);
    let Some(id) = (if active { snapshot.ride_id } else { cfg.auto_ride_charge.then_some(cfg.ride_id) }) else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        if active {
            ui.label(format!("灵骑 #{id}"));
        } else {
            ComboBox::from_id_salt("queue_ride_id")
                .selected_text(if id == 0 { "选择灵骑".into() } else { format!("灵骑 #{id}") })
                .show_ui(ui, |ui| {
                    if world.rides.is_empty() {
                        ui.weak("请先刷新灵骑");
                    }
                    for (ride, count) in &world.rides {
                        let title = world.ride_recipe(*ride).map_or("", |r| r.title.as_str());
                        ui.selectable_value(&mut cfg.ride_id, *ride, format!("{title} #{ride} · 余 {count} 次"));
                    }
                });
        }
        match world.recent_ride_balance(id, aoqi_telemetry::unix_millis()) {
            Some(0) if snapshot.state != QueueRunState::Running => {
                if world.ride_recipe(id).is_some() && mini_action_button(ui, palette, "已耗尽 · 补 1 份").clicked() {
                    actions.push(UiAction::ChargeRide { ride_id: id, count: 1 });
                }
            }
            Some(n) => { ui.label(format!("剩余 {n} 次")); }
            None => { ui.weak("次数待核对"); }
        }
        if snapshot.state != QueueRunState::Running && mini_action_button(ui, palette, "刷新灵骑").clicked() {
            actions.push(UiAction::RefreshRides);
        }
    });
    if !active {
        ui.horizontal_wrapped(|ui| {
            let mut automatic = cfg.ride_refill_limit != 0;
            if ui.checkbox(&mut automatic, "耗尽时自动充能").changed() {
                cfg.ride_refill_limit = u32::from(automatic);
            }
            if automatic {
                ui.label("本轮最多");
                ui.add(DragValue::new(&mut cfg.ride_refill_limit).range(1..=50).suffix(" 份"));
            } else {
                ui.weak("耗尽后暂停");
            }
        });
        if cfg.ride_refill_limit != 0 {
            ui.weak("启动前确认费用。每次补 1 份，核实扣料与余量后继续。断线或停止会取消授权。");
        }
    }
    ride_cost(ui, world, id);
}

pub(super) fn ride_cost(ui: &mut Ui, world: &aoqi_protocol::WorldSnapshot, id: u32) {
    if let Some(recipe) = world.ride_recipe(id) {
        let left = world.ride_stock.unused.get(&recipe.material).map_or(0, Vec::len);
        ui.label(format!("{} · 每份 +{} 场，消耗 {} 经验和 {} 张 #{} 卡",
            recipe.title, recipe.battles, recipe.exp, recipe.cards, recipe.material));
        if let Some((pool, _)) = world.ride_exp {
            ui.weak(format!("经验池 {pool} · 仓库可用 {left} 张 · 仅使用未培养卡"));
        }
    } else if world.rides.contains_key(&id) {
        ui.weak("未找到可用配方，请打开游戏内灵骑面板后刷新。");
    }
}

fn draw_single_grind_controls(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    state.single_stage_index = state.single_stage_index.min(view.settings.queue.stages.len().saturating_sub(1));
    let snapshot = &view.automation.queue;
    card(ui, palette, Some("单关挑战"), None, |ui| {
        if view.settings.queue.stages.is_empty() {
            ui.label("请先在「刷关队列」添加关卡。");
            return;
        }
        ComboBox::from_id_salt("single_stage")
            .width(ui.available_width().min(310.0))
            .selected_text(&view.settings.queue.stages[state.single_stage_index].name)
            .show_ui(ui, |ui| {
                for (i, stage) in view.settings.queue.stages.iter().enumerate() {
                    if ui.selectable_value(&mut state.single_stage_index, i, format!("#{}  {}", i + 1, stage.name)).changed() {
                        state.confirm_single_stage = None;
                    }
                }
            });
        let stage = &view.settings.queue.stages[state.single_stage_index];
        let limit = if stage.effective_stop_condition() == QueueStopCondition::Unlimited {
            "不限次数".to_string()
        } else {
            format!("最多 {} 次", stage.repeat)
        };
        ui.label(format!("{}  ·  {}  ·  {}", stage.effective_stop_condition().label_zh(), limit,
            stage.recorded_summary().unwrap_or_else(|| "尚未录制".to_owned())));
        if !snapshot.last_message.is_empty() {
            ui.label(&snapshot.last_message);
        }
        ride_controls(ui, palette, snapshot, &mut view.settings.queue, view.world, actions);
        if queue_active(snapshot.state) {
            if snapshot.state != QueueRunState::Running && primary_button(ui, palette, "继续队列").clicked() {
                actions.push(UiAction::ResumeQueue);
            }
            if danger_button(ui, palette, "停止当前队列").clicked() {
                actions.push(UiAction::CancelQueue);
            }
        } else if state.confirm_single_stage == Some(state.single_stage_index) {
            ui.label(RichText::new("连续挑战可能消耗次数和资源，确认只运行此关？").color(palette.warning));
            ui.horizontal_wrapped(|ui| {
                if primary_button(ui, palette, "确认开始").clicked() {
                    state.confirm_single_stage = None;
                    actions.push(UiAction::StartSingleQueue(state.single_stage_index));
                }
                if secondary_button(ui, palette, "取消").clicked() {
                    state.confirm_single_stage = None;
                }
            });
        } else if primary_button(ui, palette, "只刷当前关卡").clicked() {
            state.confirm_single_stage = Some(state.single_stage_index);
        }
    });
    let target_idx = state.single_stage_index;
    let rec_normal = matches!(state.record_mode, PacketRecordMode::NormalChallenge(_));
    let rec_reset = matches!(state.record_mode, PacketRecordMode::ResetAction(_));

    // 1. 录制与快捷单关操作
    card(ui, palette, Some("单关录制与重置"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            if (if rec_normal {
                danger_button(ui, palette, "停止录制")
            } else {
                primary_button(ui, palette, "录制常规")
            })
            .clicked()
            {
                let next = if rec_normal {
                    PacketRecordMode::Idle
                } else {
                    PacketRecordMode::NormalChallenge(target_idx)
                };
                state.record_mode = next;
                actions.push(UiAction::ToggleRecordPacket(next));
            }
            if (if rec_reset {
                danger_button(ui, palette, "停录重置")
            } else {
                secondary_button(ui, palette, "录制重置")
            })
            .clicked()
            {
                let next = if rec_reset {
                    PacketRecordMode::Idle
                } else {
                    PacketRecordMode::ResetAction(target_idx)
                };
                state.record_mode = next;
                actions.push(UiAction::ToggleRecordPacket(next));
            }
            if secondary_button(ui, palette, "发送重置").clicked() {
                actions.push(UiAction::SendStageReset(target_idx));
            }
            if secondary_button(ui, palette, "医院回血").clicked() {
                actions.push(UiAction::HealAtHospital);
            }
            if secondary_button(ui, palette, "回到上次挑战界面").clicked() {
                actions.push(UiAction::ReturnLastChallenge);
            }
        });

        ui.add_space(5.0);
        ui.label(
            RichText::new("特殊关卡重置（[神运]时空龙尊等，每次消耗 3000 金币）")
                .size(10.5)
                .color(palette.text_secondary),
        );
        ui.horizontal_wrapped(|ui| {
            for grp in 1u8..=3 {
                if mini_action_button(ui, palette, &format!("重置第{grp}组小关")).clicked() {
                    state.confirm_stage_reset = Some(grp);
                }
            }
        });
        if let Some(grp) = state.confirm_stage_reset {
            ui.horizontal_wrapped(|ui| {
                if danger_button(ui, palette, &format!("确认消耗 3000 金币重置第 {grp} 组")).clicked() {
                    state.confirm_stage_reset = None;
                    actions.push(UiAction::ResetSpecialStage(grp));
                }
                if secondary_button(ui, palette, "取消").clicked() {
                    state.confirm_stage_reset = None;
                }
            });
        }
    });

    ui.add_space(6.0);

    // 2. 一键送死专区 (exact MyPura 2.0.1 copy & safety guard!)
    card(ui, palette, Some("一键送死"), None, |ui| {
        Grid::new("aoqi_suicide_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("核对精灵").size(12.0).color(palette.text_secondary));
                ui.add(
                    DragValue::new(&mut view.settings.queue.suicide_pet_id)
                        .range(0..=999_999)
                        .prefix("ID: "),
                );
                ui.end_row();
                ui.label(RichText::new("开始前等待").size(12.0).color(palette.text_secondary));
                ui.add(
                    DragValue::new(&mut view.settings.queue.suicide_interval_ms)
                        .range(200..=10_000)
                        .suffix(" ms"),
                );
                ui.end_row();
            });
        ui.label(
            RichText::new("填写精灵 ID 后仅在该精灵单独上阵时允许启动。填 0 跳过核对。请先关闭自动回血和医院回血。")
                .size(12.0)
                .color(palette.text_muted),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if secondary_button(ui, palette, "获取阵型宠物").clicked() {
                actions.push(UiAction::ReadLiveFormation);
            }
            if secondary_button(ui, palette, "打开奇迹修挑战").clicked() {
                actions.push(UiAction::OpenMiracleShuraChallenge);
            }
            if danger_button(ui, palette, "执行一键送死").clicked() {
                actions.push(UiAction::TriggerSuicideGrind);
            }
        });
    });
}
