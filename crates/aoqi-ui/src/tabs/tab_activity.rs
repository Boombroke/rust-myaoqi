//! Activity catalog, single submissions and local chat notifications.

use aoqi_protocol::{
    RankedGoal, SPIRIT_ACTIVITY_CATALOG, WEEKLY_ACTIVITY_CATALOG,
};
use egui::{Button, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{ActivitySubTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, danger_button, mini_action_button, primary_button, secondary_button,
    tag_badge,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Sub-tab switcher: 精灵 | 周活 | 特殊活动
    ui.columns(ActivitySubTab::ALL.len(), |cols| {
        for (idx, sub) in ActivitySubTab::ALL.iter().copied().enumerate() {
            let selected = state.activity_sub_tab == sub;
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
                state.activity_sub_tab = sub;
            }
        }
    });
    ui.add_space(6.0);

    if !view.automation.socket_connected {
        ui.colored_label(palette.text_secondary, "离线可查看目录、准备队列。进入服务器后可提交请求。");
    }
    match state.activity_sub_tab {
        ActivitySubTab::Spirit => draw_spirit_activities(ui, palette, state, view, actions),
        ActivitySubTab::Weekly => draw_weekly_activities(ui, palette, state, view, actions),
        ActivitySubTab::Special => draw_special_activities(ui, palette, state, view, actions),
    }
}

fn draw_spirit_activities(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("精灵活动"), None, |ui| {
        ui.weak("活动开放情况以游戏为准。加入队列后默认停用，请先核对关卡与消耗。");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.activity_spirit_search)
                    .desired_width((ui.available_width() - 48.0).max(120.0))
                    .hint_text("请输入精灵名称"),
            );
            if !state.activity_spirit_search.is_empty()
                && mini_action_button(ui, palette, "清空").clicked()
            {
                state.activity_spirit_search.clear();
            }
        });

        ui.add_space(5.0);
        let q = state.activity_spirit_search.trim().to_ascii_lowercase();
        let mut shown = 0usize;
        for entry in SPIRIT_ACTIVITY_CATALOG {
            if !q.is_empty() && !entry.name.to_ascii_lowercase().contains(&q) {
                continue;
            }
            shown += 1;
            Frame::new()
                .fill(palette.card_elevated_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(entry.name).size(12.0).strong().color(palette.text_primary));
                        tag_badge(ui, palette.accent, entry.category);
                    });
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled_ui(view.automation.socket_connected, |ui|
                            primary_button(ui, palette, "提交活动请求").clicked()).inner {
                            actions.push(UiAction::OpenActivityEntry {
                                id: entry.id.to_owned(),
                                name: entry.name.to_owned(),
                                ext: entry.ext.to_owned(),
                                cmd: entry.cmd.to_owned(),
                            });
                        }
                        if secondary_button(ui, palette, "加入刷关队列").clicked() {
                            actions.push(UiAction::EnqueueActivityStage {
                                id: entry.id.to_owned(),
                                name: entry.name.to_owned(),
                                ext: entry.ext.to_owned(),
                                cmd: entry.cmd.to_owned(),
                            });
                        }
                    });
                });
            ui.add_space(4.0);
        }
        if shown == 0 {
            ui.label(RichText::new("没有匹配的精灵活动。").size(11.5).color(palette.text_muted));
        }
    });
}

fn draw_weekly_activities(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("每周活动"), None, |ui| {
        ui.weak("每次只提交一项查询。最新状态和可领取内容请在游戏内核对。");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.activity_weekly_search)
                    .desired_width((ui.available_width() - 48.0).max(120.0))
                    .hint_text("请输入活动名称"),
            );
            if !state.activity_weekly_search.is_empty()
                && mini_action_button(ui, palette, "清空").clicked()
            {
                state.activity_weekly_search.clear();
            }
        });

        ui.add_space(5.0);
        let q = state.activity_weekly_search.trim().to_ascii_lowercase();
        let mut shown = 0usize;
        for entry in WEEKLY_ACTIVITY_CATALOG {
            if !q.is_empty() && !entry.name.to_ascii_lowercase().contains(&q) {
                continue;
            }
            shown += 1;
            Frame::new()
                .fill(palette.card_elevated_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(entry.name).size(12.0).strong().color(palette.text_primary));
                        tag_badge(ui, palette.secondary_accent, entry.category);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add_enabled_ui(view.automation.socket_connected, |ui|
                                mini_action_button(ui, palette, "查询").clicked()).inner {
                                actions.push(UiAction::OpenActivityEntry {
                                    id: entry.id.to_owned(),
                                    name: entry.name.to_owned(),
                                    ext: entry.ext.to_owned(),
                                    cmd: entry.cmd.to_owned(),
                                });
                            }
                        });
                    });
                    let latest = match entry.id {
                        "timeliness_daily" => view.world.active_daily_points.map(|v| format!("最近同步的活跃积分 {v}")),
                        "arena_weekly" => view.world.arena_weekly_active.map(|v| format!("最近同步的周活跃 {v}")),
                        _ => None,
                    };
                    if let Some(latest) = latest {
                        ui.label(RichText::new(latest).size(11.5).color(palette.text_secondary));
                    }
                });
            ui.add_space(4.0);
        }
        if shown == 0 {
            ui.label(RichText::new("没有匹配的周常活动。").size(11.5).color(palette.text_muted));
        }
    });
}

fn draw_special_activities(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // 1. 砸金蛋
    card(ui, palette, Some("砸金蛋"), None, |ui| {
        ui.label(
            RichText::new("仅提交一次免费砸蛋请求。剩余次数、冷却和奖励请在游戏内核对。")
                .size(10.5)
                .color(palette.text_secondary),
        );
        ui.add_space(4.0);
        if ui.add_enabled_ui(view.automation.socket_connected, |ui|
            primary_button(ui, palette, "请求免费砸蛋一次").clicked()).inner {
            actions.push(UiAction::RunGoldenEgg);
        }
    });

    ui.add_space(6.0);

    // 2. 访客福袋 / 集卡分享领取
    card(ui, palette, Some("访客福袋"), None, |ui| {
        ui.label(
            RichText::new("仅检查分享链接的格式和官网域名。提交后请在游戏内核对领取结果。")
                .size(10.5)
                .color(palette.text_secondary),
        );
        ui.add_space(3.0);
        ui.horizontal_wrapped(|ui| {
            let input_w = (ui.available_width() - 104.0).clamp(110.0, 220.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.gift_share_url_input)
                    .desired_width(input_w)
                    .hint_text("在这里粘贴官网活动的分享链接"),
            );
            if ui.add_enabled_ui(view.automation.socket_connected && !state.gift_share_url_input.trim().is_empty(), |ui|
                primary_button(ui, palette, "提交领取").clicked()).inner {
                actions.push(UiAction::ClaimGuestGiftBag(
                    state.gift_share_url_input.trim().to_owned(),
                ));
            }
        });
    });

    ui.add_space(6.0);

    card(ui, palette, Some("排位赛"), None, |ui| {
        ui.label("先在游戏中打开排位主面板并设置守阵。每场自动匹配、准备，结算后复核累计场次。");
        ui.weak("传说、王者、未定级或资料不全时停止。停止后不会自动退赛。");
        if !state.rank_active {
            ui.horizontal_wrapped(|ui| {
                for goal in [RankedGoal::Weekly100, RankedGoal::Weekly150, RankedGoal::MatchesOnly] {
                    ui.selectable_value(&mut state.rank_goal, goal, goal.label());
                }
            });
            if state.rank_goal == RankedGoal::MatchesOnly {
                ui.weak("不因周活跃达标停止，本轮最多 2 场。");
            } else {
                ui.weak("达到所选周活跃目标或场次上限即停止。");
            }
        }
        ui.horizontal_wrapped(|ui| {
            if state.rank_active {
                if danger_button(ui, palette, "停止连续排位").clicked() {
                    actions.push(UiAction::StopRanked);
                }
            } else {
                ui.label("最多");
                let max = state.rank_goal.max_matches();
                state.rank_limit = state.rank_limit.clamp(1, max);
                ui.add(DragValue::new(&mut state.rank_limit).range(1..=max).suffix(" 场"));
                ui.add_enabled_ui(view.automation.socket_connected, |ui| {
                    if primary_button(ui, palette, "核对并开始").clicked() {
                        actions.push(UiAction::RequestRankedMatch(state.rank_limit, state.rank_goal));
                    }
                });
            }
        });
        if !state.rank_status.is_empty() {
            ui.colored_label(palette.text_primary, &state.rank_status);
        }
    });
    ui.add_space(6.0);

    // 4. 星神猎取 + 聊天红包监听
    card(ui, palette, Some("星神猎取 · 聊天红包"), None, |ui| {
        Grid::new("aoqi_star_hunt_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("金币参数").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut state.star_hunt_gold_limit).range(0..=999_999_999));
                ui.end_row();
                ui.label(RichText::new("目标编号").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut state.star_hunt_stop_id).range(0..=999_999));
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.colored_label(palette.warning, "只提交一次请求。尚未确认服务器是否执行金币上限或按编号停止。");
        ui.horizontal_wrapped(|ui| {
            let ready = view.automation.socket_connected && state.star_hunt_gold_limit > 0 && state.star_hunt_stop_id > 0;
            if ui.add_enabled_ui(ready, |ui| primary_button(ui, palette, "提交猎星请求").clicked()).inner {
                actions.push(UiAction::RequestStarHunt {
                    gold_limit: state.star_hunt_gold_limit,
                    stop_id: state.star_hunt_stop_id,
                });
            }
        });
        ui.label(RichText::new("本地提醒仅匹配聊天中的“红包”字样，不自动领取。").size(11.5).color(palette.text_secondary));
        ui.horizontal_wrapped(|ui| {
            let on=state.red_packet_listening;
            if ui.add_enabled_ui(on || view.automation.socket_connected, |ui|
                (if on { danger_button(ui, palette, "停止提醒") } else { secondary_button(ui,palette,"开启红包提醒") }).clicked()).inner {
                actions.push(UiAction::ToggleRedPacketListen(!on));
            }
            ui.label(format!("已提醒 {} 次",state.red_packet_count));
        });
    });
}
