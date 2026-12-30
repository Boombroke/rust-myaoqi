//! Search and page through synchronized tasks. Only submit known runnable IDs.

use aoqi_protocol::{QueueRunState, TaskItem};
use egui::{Button, CornerRadius, Frame, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{StoryFilter, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card_with_header_actions, danger_button, mini_action_button, primary_button, secondary_button,
    status_pill, tag_badge,
};

fn classify_task_state(state: Option<i64>) -> (StoryFilter, &'static str) {
    match state {
        Some(2) | Some(3) => (StoryFilter::Completed, "已完成"),
        Some(1) => (StoryFilter::InProgress, "进行中"),
        Some(-1) | Some(4) => (StoryFilter::Abandoned, "已放弃"),
        Some(0) => (StoryFilter::Unfinished, "未完成"),
        _ => (StoryFilter::All, "未知状态"),
    }
}

const PAGE_SIZE: usize = 30;

fn filtered_tasks<'a>(
    tasks: &'a [TaskItem],
    query: &str,
    filter: StoryFilter,
) -> Vec<&'a TaskItem> {
    let q = query.trim().to_ascii_lowercase();
    tasks
        .iter()
        .filter(|task| {
            let (cat, _) = classify_task_state(task.state);
            (filter == StoryFilter::All || filter == cat)
                && (q.is_empty()
                    || task.id.to_ascii_lowercase().contains(&q)
                    || task.task_id.is_some_and(|id| id.to_string().contains(&q)))
        })
        .collect()
}

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    let run = &view.automation.story;
    let connected = view.automation.socket_connected;
    let queue_busy = matches!(
        view.automation.queue.state,
        QueueRunState::Running | QueueRunState::Paused
    );
    let may_start = connected && !run.active && !view.automation.daily.active && !queue_busy;
    let eligible: std::collections::HashSet<_> = view
        .world
        .tasks
        .iter()
        .filter(|t| t.can_advance_story())
        .filter_map(TaskItem::story_id)
        .collect();
    state.story_selected_ids.retain(|id| eligible.contains(id));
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
            ui.add_enabled_ui(connected && !run.active, |ui| {
                mini_action_button(ui, palette, "刷新").clicked()
            })
            .inner
        },
        |ui, refresh| {
            if refresh {
                actions.push(UiAction::RefreshStoryTasks);
            }

            if !run.message.is_empty() {
                ui.colored_label(
                    palette.text_primary,
                    format!(
                        "已确认 {}/{} 项 · {}",
                        run.confirmed, run.total, run.message
                    ),
                );
            }
            if !connected {
                ui.colored_label(palette.text_secondary, "进入游戏服务器后可同步剧情任务。");
            } else if view.automation.daily.active {
                ui.colored_label(palette.warning, "日常正在执行，结束后可推进剧情。");
            } else if queue_busy {
                ui.colored_label(palette.warning, "刷关队列仍在运行或暂停，停止后可推进剧情。");
            } else if let Some((task_id, step)) = run.follow_up {
                if view.world.tasks.iter().any(|t| t.story_id() == Some(task_id)
                    && t.state == Some(1) && t.cur_step_id == Some(step))
                {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("剧情 #{task_id} · 当前步骤 {step}"));
                        if secondary_button(ui, palette, "继续下一步").clicked() {
                            actions.push(UiAction::ContinueStoryTask { task_id, step });
                        }
                    });
                }
            }
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut state.story_search)
                            .desired_width((ui.available_width() - 48.0).max(120.0))
                            .hint_text("按任务编号或标识搜索"),
                    )
                    .changed()
                {
                    state.story_page = 0;
                }
                if !state.story_search.is_empty()
                    && mini_action_button(ui, palette, "清空").clicked()
                {
                    state.story_search.clear();
                    state.story_page = 0;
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
                            Button::new(RichText::new(f.label_zh()).size(10.5).strong().color(
                                if sel {
                                    palette.on_accent
                                } else {
                                    palette.text_secondary
                                },
                            ))
                            .fill(if sel {
                                palette.accent
                            } else {
                                palette.card_elevated_bg
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if sel {
                                    palette.accent_hover
                                } else {
                                    palette.border
                                },
                            ))
                            .corner_radius(CornerRadius::same(4))
                            .min_size(Vec2::new(0.0, 21.0)),
                        )
                        .clicked()
                    {
                        state.story_filter = f;
                        state.story_page = 0;
                    }
                }
            });

            ui.add_space(5.0);
            let filtered =
                filtered_tasks(&view.world.tasks, &state.story_search, state.story_filter);
            ui.horizontal_wrapped(|ui| {
                if run.active {
                    if danger_button(ui, palette, "停止后续任务").clicked() {
                        actions.push(UiAction::CancelStoryTasks);
                    }
                    return;
                }
                ui.add_enabled_ui(may_start && !state.story_selected_ids.is_empty(), |ui| {
                    if primary_button(ui, palette, "逐项推进一步").clicked() {
                        actions.push(UiAction::RunStoryTasks(state.story_selected_ids.clone()));
                    }
                });
                if secondary_button(ui, palette, "勾选筛选内未完成").clicked() {
                    let mut seen = std::collections::HashSet::new();
                    state.story_selected_ids = filtered
                        .iter()
                        .filter(|t| t.can_advance_story())
                        .filter_map(|t| t.story_id())
                        .filter(|id| seen.insert(*id))
                        .collect();
                }
                if secondary_button(ui, palette, "取消全部勾选").clicked() {
                    state.story_selected_ids.clear();
                }
            });

            ui.add_space(5.0);
            if view.world.tasks.is_empty() {
                ui.label(
                    RichText::new("尚无任务。进入游戏后点击右上角「刷新」。")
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

                let pages = filtered.len().div_ceil(PAGE_SIZE);
                state.story_page = state.story_page.min(pages - 1);
                if pages > 1 {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(state.story_page > 0, Button::new("上一页"))
                            .clicked()
                        {
                            state.story_page -= 1;
                        }
                        ui.label(format!("第 {} / {pages} 页", state.story_page + 1));
                        if ui
                            .add_enabled(state.story_page + 1 < pages, Button::new("下一页"))
                            .clicked()
                        {
                            state.story_page += 1;
                        }
                    });
                }
                for task in filtered
                    .into_iter()
                    .skip(state.story_page * PAGE_SIZE)
                    .take(PAGE_SIZE)
                {
                    let tid = task.story_id().unwrap_or(0);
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
                                if ui
                                    .add_enabled(
                                        task.can_advance_story() && !run.active,
                                        egui::Checkbox::without_text(&mut checked),
                                    )
                                    .changed()
                                {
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
                                        ui.add_enabled_ui(
                                            may_start && task.can_advance_story(),
                                            |ui| {
                                                if mini_action_button(ui, palette, "推进").clicked()
                                                {
                                                    actions
                                                        .push(UiAction::AdvanceStoryTaskStep(tid));
                                                }
                                            },
                                        );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_last_of_463_and_excludes_ambiguous_state() {
        let tasks: Vec<_> = (1..=463)
            .map(|id| TaskItem {
                id: format!("story_{id}"),
                task_id: Some(id),
                state: (id != 1).then_some(1),
                cur_step_id: Some(1),
            })
            .collect();
        let all = filtered_tasks(&tasks, "", StoryFilter::All);
        assert_eq!(
            all.chunks(PAGE_SIZE)
                .last()
                .unwrap()
                .last()
                .unwrap()
                .story_id(),
            Some(463)
        );
        assert!(!all[0].can_advance_story());
        assert_eq!(
            filtered_tasks(&tasks, "STORY_463", StoryFilter::InProgress).len(),
            1
        );
        assert_eq!(
            filtered_tasks(&tasks, "463", StoryFilter::Completed).len(),
            0
        );
    }
}
