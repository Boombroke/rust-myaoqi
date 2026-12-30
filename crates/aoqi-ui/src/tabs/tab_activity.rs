//! Tab 5 — 活动 (1:1 aligned with MyPura 2.0.1:
//! 「精灵」挑战直达与一键入队 · 「周活」每周常驻活动与脚本 · 「特殊活动」砸金蛋/访客福袋/排位脚本/星神猎取/聊天红包).

use aoqi_protocol::{
    check_ranked_fairplay_guard, SPIRIT_ACTIVITY_CATALOG, WEEKLY_ACTIVITY_CATALOG,
};
use egui::{Button, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{ActivitySubTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, danger_button, mini_action_button, primary_button, secondary_button, status_pill,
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

    match state.activity_sub_tab {
        ActivitySubTab::Spirit => draw_spirit_activities(ui, palette, state, actions),
        ActivitySubTab::Weekly => draw_weekly_activities(ui, palette, state, actions),
        ActivitySubTab::Special => draw_special_activities(ui, palette, state, view, actions),
    }
}

fn draw_spirit_activities(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("精灵活动"), None, |ui| {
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
                    ui.label(RichText::new(entry.desc).size(10.5).color(palette.text_secondary));
                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        if primary_button(ui, palette, "打开精灵活动").clicked() {
                            actions.push(UiAction::OpenActivityEntry {
                                id: entry.id.to_owned(),
                                name: entry.name.to_owned(),
                                ext: entry.ext.to_owned(),
                                cmd: entry.cmd.to_owned(),
                            });
                        }
                        if secondary_button(ui, palette, "加入刷关队列").clicked() {
                            actions.push(UiAction::EnqueueActivityStage {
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
    actions: &mut Vec<UiAction>,
) {
    card(ui, palette, Some("每周活动"), None, |ui| {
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
                            if mini_action_button(ui, palette, "打开活动").clicked() {
                                actions.push(UiAction::OpenActivityEntry {
                                    id: entry.id.to_owned(),
                                    name: entry.name.to_owned(),
                                    ext: entry.ext.to_owned(),
                                    cmd: entry.cmd.to_owned(),
                                });
                            }
                        });
                    });
                    ui.label(RichText::new(entry.desc).size(10.5).color(palette.text_secondary));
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
            RichText::new("一次处理今日剩余免费次数；有冷却时等待结束后自动继续。不购买次数、不付费复活、不自动兑换代币。")
                .size(10.5)
                .color(palette.text_secondary),
        );
        ui.add_space(4.0);
        if primary_button(ui, palette, "完成今日砸蛋").clicked() {
            actions.push(UiAction::RunGoldenEgg);
        }
    });

    ui.add_space(6.0);

    // 2. 访客福袋 / 集卡分享领取
    card(ui, palette, Some("访客福袋"), None, |ui| {
        ui.label(
            RichText::new("粘贴集卡活动分享链接，核验后领取当前可用福袋。")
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
            if primary_button(ui, palette, "核验并领取").clicked() {
                actions.push(UiAction::ClaimGuestGiftBag(
                    state.gift_share_url_input.trim().to_owned(),
                ));
            }
        });
    });

    ui.add_space(6.0);

    // 3. 排位脚本 (exact MyPura PVP fairplay guard!)
    card(ui, palette, Some("排位脚本"), None, |ui| {
        let rank_str = view
            .world
            .arena_rank_label
            .as_deref()
            .unwrap_or("待同步");
        let weekly = view.world.arena_weekly_active;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("当前段位：{rank_str}")).size(11.0).color(palette.text_primary));
            ui.label(
                RichText::new(format!(
                    "本周活跃：{}",
                    weekly.map_or_else(|| "待同步".to_owned(), |v| format!("{v}"))
                ))
                .size(11.0)
                .color(palette.text_secondary),
            );
        });
        let guard = check_ranked_fairplay_guard(view.world.arena_rank_label.as_deref(), weekly);
        ui.label(
            RichText::new("PS: 为保证PVP公平，传说段位及以上(排位当周活跃奖章已满)的用户无法使用脚本。")
                .size(10.0)
                .color(palette.warning),
        );
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            if state.ranked_script_active {
                if danger_button(ui, palette, "停止排位脚本").clicked() {
                    state.ranked_script_active = false;
                    actions.push(UiAction::ToggleRankedScript(false));
                }
                status_pill(ui, palette.success, "运行中");
            } else if ui
                .add_enabled(
                    guard.is_ok(),
                    Button::new(RichText::new("开始排位脚本").size(11.5).strong().color(palette.on_accent))
                        .fill(palette.accent)
                        .corner_radius(CornerRadius::same(5)),
                )
                .clicked()
            {
                state.ranked_script_active = true;
                actions.push(UiAction::ToggleRankedScript(true));
            }
        });
    });

    ui.add_space(6.0);

    // 4. 星神猎取 + 聊天红包监听
    card(ui, palette, Some("星神猎取 · 聊天红包"), None, |ui| {
        Grid::new("aoqi_star_hunt_grid")
            .num_columns(2)
            .spacing(Vec2::new(6.0, 4.0))
            .show(ui, |ui| {
                ui.label(RichText::new("金币限制").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut state.star_hunt_gold_limit).range(0..=999_999_999));
                ui.end_row();
                ui.label(RichText::new("停止编号").size(11.0).color(palette.text_secondary));
                ui.add(DragValue::new(&mut state.star_hunt_stop_id).range(0..=999_999));
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if state.star_hunt_active {
                if danger_button(ui, palette, "停止猎星").clicked() {
                    state.star_hunt_active = false;
                    actions.push(UiAction::ToggleStarHunt {
                        start: false,
                        gold_limit: state.star_hunt_gold_limit,
                        stop_id: state.star_hunt_stop_id,
                    });
                }
            } else if primary_button(ui, palette, "开始猎星").clicked() {
                state.star_hunt_active = true;
                actions.push(UiAction::ToggleStarHunt {
                    start: true,
                    gold_limit: state.star_hunt_gold_limit,
                    stop_id: state.star_hunt_stop_id,
                });
            }

            if state.red_packet_listening {
                if danger_button(ui, palette, "结束监听红包").clicked() {
                    state.red_packet_listening = false;
                    actions.push(UiAction::ToggleRedPacketListen(false));
                }
            } else if secondary_button(ui, palette, "领聊天红包 · 开始监听").clicked() {
                state.red_packet_listening = true;
                actions.push(UiAction::ToggleRedPacketListen(true));
            }
        });
    });
}
