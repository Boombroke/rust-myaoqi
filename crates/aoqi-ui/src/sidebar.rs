//! Collapsible right-side Humane Control Center with 6 modular tabs.

use aoqi_protocol::{PanelTab, QueueRunState};
use egui::{
    Align, Button, Color32, CornerRadius, Frame, Grid, Layout, Margin, Panel, Pos2, RichText,
    ScrollArea, Stroke, Ui, Vec2,
};

use crate::state::{UiAction, UiState, UiViewData};
use crate::tabs;
use crate::theme::ThemePalette;
use crate::widgets::{primary_button, secondary_button, status_pill};

pub fn draw_sidebar(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    if view.settings.display.sidebar_collapsed || state.fullscreen_cinema {
        return;
    }

    let frame = Frame::new()
        .fill(palette.sidebar_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .inner_margin(Margin::symmetric(8, 8));

    let resp = Panel::right("aoqi_sidebar")
        .resizable(true)
        .default_size(state.sidebar_width)
        .size_range(300.0..=380.0)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.set_max_width(ui.available_width());

            // In consumer release mode, hide developer perf & diagnostics tabs and
            // present 2 crisp primary entries:「日常与刷关」and「战斗与设置」.
            if !state.dev_mode {
                if matches!(
                    view.settings.display.panel_tab,
                    PanelTab::Dashboard | PanelTab::Diagnostics
                ) {
                    view.settings.display.panel_tab = PanelTab::Daily;
                }
                draw_consumer_two_entry_strip(ui, palette, view);
            } else {
                draw_tab_strip(ui, palette, view);
            }
            ui.add_space(8.0);

            // Reserve space for sticky footer bar at bottom
            let footer_h = 38.0;
            let body_h = (ui.available_height() - footer_h).max(100.0);

            // 2. Scrollable Tab Body
            ScrollArea::vertical()
                .id_salt(("aoqi_sidebar_scroll", view.settings.display.panel_tab))
                .max_height(body_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let body_w = ui.available_width();
                    ui.set_width(body_w);
                    ui.set_max_width(body_w);
                    match view.settings.display.panel_tab {
                        PanelTab::Dashboard if state.dev_mode => {
                            tabs::tab_dashboard::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Diagnostics if state.dev_mode => {
                            tabs::tab_diagnostics::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Daily | PanelTab::Dashboard | PanelTab::Diagnostics => {
                            tabs::tab_daily::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Queue => {
                            tabs::tab_queue::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Battle => {
                            tabs::tab_battle::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Accounts => {
                            tabs::tab_accounts::draw(ui, palette, state, view, actions);
                        }
                    }
                    ui.add_space(8.0);
                });

            // 3. Sticky Footer Bar
            ui.separator();
            ui.horizontal(|ui| {
                let (player_badge, badge_color) = if view.world.player.logged_in {
                    let name = view
                        .world
                        .player
                        .nickname
                        .as_deref()
                        .or(view.world.player.duoduo_id.as_deref())
                        .unwrap_or("已登录");
                    (format!("角色：{name}"), palette.success)
                } else {
                    ("未登录".to_owned(), palette.text_muted)
                };
                status_pill(ui, badge_color, &player_badge);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if primary_button(ui, palette, "保存配置").clicked() {
                        actions.push(UiAction::SaveSettings);
                    }
                    if state.dev_mode
                        && secondary_button(
                            ui,
                            palette,
                            if state.compact_mode { "标准" } else { "紧凑" },
                        )
                        .on_hover_text("切换紧凑 / 标准信息密度")
                        .clicked()
                    {
                        state.compact_mode = !state.compact_mode;
                        actions.push(UiAction::ToggleCompactMode);
                    }
                });
            });
        });

    let measured = resp.response.rect.width();
    if measured.is_finite() && measured >= 290.0 {
        state.sidebar_width = measured.clamp(300.0, 380.0);
    }
}

fn draw_consumer_two_entry_strip(
    ui: &mut Ui,
    palette: &ThemePalette,
    view: &mut UiViewData<'_>,
) {
    let active_tab = view.settings.display.panel_tab;
    let in_automation = matches!(active_tab, PanelTab::Daily | PanelTab::Queue);
    let daily_running = view.automation.daily.active;
    let queue_running = view.automation.queue.state == QueueRunState::Running;
    let primary_w = ((ui.available_width() - 14.0) / 2.0).max(116.0);

    // 1. Two primary top-level entries: 「日常 · 刷关」 & 「战斗 · 设置」
    //    Styled like Aoqi's in-game gold-rimmed primary navigation tabs.
    Frame::new()
        .fill(palette.canvas_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (label, selected, target_tab, live_dot) in [
                    (
                        "日常 · 刷关",
                        in_automation,
                        PanelTab::Daily,
                        if daily_running {
                            Some(palette.success)
                        } else if queue_running {
                            Some(palette.warning)
                        } else {
                            None
                        },
                    ),
                    ("战斗 · 设置", !in_automation, PanelTab::Battle, None),
                ] {
                    let fill = if selected {
                        palette.accent
                    } else {
                        Color32::TRANSPARENT
                    };
                    let stroke = if selected {
                        Stroke::new(1.0, palette.accent_hover)
                    } else {
                        Stroke::NONE
                    };
                    let text_color = if selected {
                        palette.on_accent
                    } else {
                        palette.text_secondary
                    };
                    let resp = ui.add(
                        Button::new(
                            RichText::new(label)
                                .size(12.5)
                                .strong()
                                .color(text_color),
                        )
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(4))
                        .min_size(Vec2::new(primary_w, 28.0)),
                    );
                    if let Some(dot_color) = live_dot {
                        let p = Pos2::new(resp.rect.max.x - 9.0, resp.rect.center().y);
                        ui.painter().circle_filled(p, 3.2, dot_color);
                    }
                    if resp.clicked() && !selected {
                        view.settings.display.panel_tab = target_tab;
                    }
                }
            });
        });

    ui.add_space(4.0);

    // 2. Aoqi Pet-Bag style frost-blue sub-tabs inside the active entry
    let sub_w = ((ui.available_width() - 6.0) / 2.0).max(116.0);
    let sub_items: [(&str, PanelTab, Option<Color32>); 2] = if in_automation {
        [
            (
                "一键日常",
                PanelTab::Daily,
                daily_running.then_some(palette.success),
            ),
            (
                "刷关队列",
                PanelTab::Queue,
                queue_running.then_some(palette.warning),
            ),
        ]
    } else {
        [
            ("战斗 · 战报", PanelTab::Battle, None),
            ("账号 · 外观", PanelTab::Accounts, None),
        ]
    };

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (label, tab, live_dot) in sub_items {
            let selected = active_tab == tab;
            let fill = if selected {
                if palette.is_dark {
                    Color32::from_rgb(0x1E, 0x4A, 0x8A)
                } else {
                    Color32::from_rgb(0xD8, 0xEC, 0xFF)
                }
            } else {
                Color32::TRANSPARENT
            };
            let stroke = if selected {
                Stroke::new(1.0, palette.secondary_accent)
            } else {
                Stroke::new(1.0, palette.border)
            };
            let text_color = if selected {
                if palette.is_dark {
                    Color32::from_rgb(0xE8, 0xF7, 0xFF)
                } else {
                    palette.text_primary
                }
            } else {
                palette.text_secondary
            };
            let resp = ui.add(
                Button::new(RichText::new(label).size(11.5).strong().color(text_color))
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(5))
                    .min_size(Vec2::new(sub_w, 23.0)),
            );
            if let Some(dot_color) = live_dot {
                let p = Pos2::new(resp.rect.max.x - 8.0, resp.rect.center().y);
                ui.painter().circle_filled(p, 2.8, dot_color);
            }
            if resp.clicked() {
                view.settings.display.panel_tab = tab;
            }
        }
    });
}

fn draw_tab_strip(ui: &mut Ui, palette: &ThemePalette, view: &mut UiViewData<'_>) {
    let active_tab = view.settings.display.panel_tab;
    let daily_running = view.automation.daily.active;
    let queue_running = view.automation.queue.state == QueueRunState::Running;
    let col_w = ((ui.available_width() - 18.0) / 3.0).max(76.0);

    Frame::new()
        .fill(palette.canvas_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(4))
        .show(ui, |ui| {
            Grid::new("aoqi_sidebar_tabs")
                .num_columns(3)
                .spacing(Vec2::new(4.0, 4.0))
                .show(ui, |ui| {
                    for (idx, tab) in PanelTab::ALL.iter().copied().enumerate() {
                        let selected = tab == active_tab;
                        let fill = if selected {
                            palette.accent_soft
                        } else {
                            Color32::TRANSPARENT
                        };
                        let stroke = if selected {
                            Stroke::new(1.1, palette.accent)
                        } else {
                            Stroke::NONE
                        };
                        let text_color = if selected {
                            palette.accent
                        } else {
                            palette.text_secondary
                        };

                        let resp = ui.add(
                            Button::new(
                                RichText::new(tab.label_zh())
                                    .size(12.0)
                                    .strong()
                                    .color(text_color),
                            )
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(col_w, 27.0)),
                        );

                        // Live pulsing indicator dot for active Daily / Queue
                        let live_dot = match tab {
                            PanelTab::Daily if daily_running => Some(palette.success),
                            PanelTab::Queue if queue_running => Some(palette.warning),
                            _ => None,
                        };
                        if let Some(dot_color) = live_dot {
                            let p = Pos2::new(resp.rect.max.x - 8.0, resp.rect.min.y + 8.0);
                            ui.painter().circle_filled(p, 3.2, dot_color);
                        }

                        if resp.clicked() {
                            view.settings.display.panel_tab = tab;
                        }
                        if idx % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
        });
}
