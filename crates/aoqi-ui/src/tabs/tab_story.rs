//! Tab 7 — 剧情 (1:1 aligned with MyPura 2.0.1:
//! 剧情搜索、状态筛选「全部 / 未完成 / 进行中 / 已完成 / 已放弃」、勾选未完成、取消全部勾选、一键推进与执行剧情任务).

use egui::{Button, CornerRadius, Frame, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{StoryFilter, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card_with_header_actions, mini_action_button, primary_button, secondary_button, status_pill,
    tag_badge,
};

fn classify_task_state(state: Option<i64>) -> (StoryFilter, &'static str) {
    match state {
        Some(2) | Some(3) => (StoryFilter::Completed, "已完成"),
        Some(1) => (StoryFilter::InProgress, "进行中"),
        Some(-1) | Some(4) => (StoryFilter::Abandoned, "已放弃"),
        _ => (StoryFilter::Unfinished, "未完成"),
    }
}

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card_with_header_actions(
        ui,
        palette,
        Some("剧情任务"),
        None,
        |ui| {
            status_pill(
                ui,
                if view.world.tasks.is_empty() {
                    palette.text_muted
                } else {
                    palette.success
                },
                &format!("共 {} 项", view.world.tasks.len()),
            );
            mini_action_button(ui, palette, "刷新").clicked()
        },
        |ui, refresh| {
            if refresh {
                actions.push(UiAction::RefreshStoryTasks);
            }

            // Search box ("请输入剧情名称搜索")
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.story_search)
                        .desired_width((ui.available_width() - 48.0).max(120.0))
                        .hint_text("请输入剧情名称搜索"),
                );
                if !state.story_search.is_empty() && mini_action_button(ui, palette, "清空").clicked() {
                    state.story_search.clear();
                }
            });

            ui.add_space(4.0);
            // Status filter pills (全部 / 未完成 / 进行中 / 已完成 / 已放弃)
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for f in StoryFilter::ALL {
                    let sel = state.story_filter == f;
                    if ui
                        .add(
                            Button::new(
                                RichText::new(f.label_zh())
                                    .size(10.5)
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
                            .corner_radius(CornerRadius::same(4))
                            .min_size(Vec2::new(0.0, 21.0)),
                        )
                        .clicked()
                    {
                        state.story_filter = f;
                    }
                }
            });

            ui.add_space(5.0);
            // Batch action bar
            ui.horizontal_wrapped(|ui| {
                if primary_button(ui, palette, "执行已选剧情").clicked() {
                    actions.push(UiAction::RunStoryTasks(state.story_selected_ids.clone()));
                }
                if secondary_button(ui, palette, "勾选未完成").clicked() {
                    state.story_selected_ids = view
                        .world
                        .tasks
                        .iter()
                        .filter_map(|t| {
                            let (cat, _) = classify_task_state(t.state);
                            if matches!(cat, StoryFilter::Unfinished | StoryFilter::InProgress) {
                                t.task_id.or_else(|| t.id.parse::<i64>().ok())
                            } else {
                                None
                            }
                        })
                        .collect();
                }
                if secondary_button(ui, palette, "取消全部勾选").clicked() {
                    state.story_selected_ids.clear();
                }
            });

            ui.add_space(5.0);
            let q = state.story_search.trim().to_ascii_lowercase();
            let filtered: Vec<_> = view
                .world
                .tasks
                .iter()
                .filter(|t| {
                    let (cat, _) = classify_task_state(t.state);
                    let match_cat = state.story_filter == StoryFilter::All || state.story_filter == cat;
                    let match_q = q.is_empty()
                        || t.id.to_ascii_lowercase().contains(&q)
                        || t.task_id.is_some_and(|id| id.to_string().contains(&q));
                    match_cat && match_q
                })
                .collect();

            if view.world.tasks.is_empty() {
                ui.label(
                    RichText::new("游戏里暂未读取到剧情任务。进入游戏后点击右上角「刷新」即可通过 TaskExtension (6_0) 实时同步。")
                        .size(11.5)
                        .color(palette.text_muted),
                );
            } else if filtered.is_empty() {
                ui.label(
                    RichText::new("没有符合搜索条件的剧情任务。")
                        .size(11.5)
                        .color(palette.text_muted),
                );
            } else {
                ui.label(
                    RichText::new(format!(
                        "已选 {} 项 · 当前显示 {} 项",
                        state.story_selected_ids.len(),
                        filtered.len()
                    ))
                    .size(10.5)
                    .color(palette.text_secondary),
                );
                ui.add_space(3.0);

                for task in filtered.into_iter().take(50) {
                    let tid = task.task_id.or_else(|| task.id.parse::<i64>().ok()).unwrap_or(0);
                    let (cat, badge_txt) = classify_task_state(task.state);
                    let badge_col = match cat {
                        StoryFilter::Completed => palette.success,
                        StoryFilter::InProgress => palette.accent,
                        StoryFilter::Abandoned => palette.danger,
                        _ => palette.warning,
                    };
                    let mut checked = state.story_selected_ids.contains(&tid);

                    Frame::new()
                        .fill(palette.card_elevated_bg)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(7, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut checked, "").changed() {
                                    if checked {
                                        if !state.story_selected_ids.contains(&tid) {
                                            state.story_selected_ids.push(tid);
                                        }
                                    } else {
                                        state.story_selected_ids.retain(|&x| x != tid);
                                    }
                                }
                                ui.label(
                                    RichText::new(format!("剧情 #{}", task.id))
                                        .size(11.5)
                                        .strong()
                                        .color(palette.text_primary),
                                );
                                tag_badge(ui, badge_col, badge_txt);
                                if let Some(step) = task.cur_step_id {
                                    ui.label(
                                        RichText::new(format!("步骤 {step}"))
                                            .size(10.5)
                                            .color(palette.text_muted),
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if mini_action_button(ui, palette, "推进").clicked() {
                                            actions.push(UiAction::AdvanceStoryTaskStep(tid));
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(3.0);
                }
            }
        },
    );
}
