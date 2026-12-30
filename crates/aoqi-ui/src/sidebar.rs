//! Collapsible right-side Aoqi Control Center aligned 1:1 with MyPura 2.0.1's
//! 8 primary tabs: 「设置 | 资源 | 日常 | 刷关 | 活动 | 阵容 | 剧情 | 其它」.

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
        .size_range(312.0..=380.0)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.set_max_width(ui.available_width());

            // In consumer mode, show the exact 8-tab MyPura navigation bar:
            // Row 1: 设置 | 资源 | 日常 | 刷关
            // Row 2: 活动 | 阵容 | 剧情 | 其它
            if !state.dev_mode {
                if matches!(
                    view.settings.display.panel_tab,
                    PanelTab::Dashboard | PanelTab::Diagnostics
                ) {
                    view.settings.display.panel_tab = PanelTab::Daily;
                }
                draw_mypura_eight_tab_grid(ui, palette, state, view);
            } else {
                draw_dev_tab_strip(ui, palette, state, view);
            }
            ui.add_space(6.0);

            // Reserve space for sticky footer bar at bottom
            let footer_h = 36.0;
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
                        PanelTab::Accounts => {
                            tabs::tab_accounts::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Resources => {
                            tabs::tab_resources::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Daily => {
                            tabs::tab_daily::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Queue => {
                            tabs::tab_queue::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Activity => {
                            tabs::tab_activity::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Battle => {
                            tabs::tab_battle::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Story => {
                            tabs::tab_story::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Other => {
                            tabs::tab_other::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Dashboard if state.dev_mode => {
                            tabs::tab_dashboard::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Diagnostics if state.dev_mode => {
                            tabs::tab_diagnostics::draw(ui, palette, state, view, actions);
                        }
                        PanelTab::Dashboard | PanelTab::Diagnostics => {
                            tabs::tab_daily::draw(ui, palette, state, view, actions);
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
                        && secondary_button(ui, palette, "退出诊断").clicked()
                    {
                        state.dev_mode = false;
                        actions.push(UiAction::ToggleDevMode);
                    }
                });
            });
        });

    let measured = resp.response.rect.width();
    if measured.is_finite() && measured >= 300.0 {
        state.sidebar_width = measured.clamp(312.0, 380.0);
    }
}

fn tab_live_indicator(
    tab: PanelTab,
    palette: &ThemePalette,
    state: &UiState,
    view: &UiViewData<'_>,
) -> Option<Color32> {
    match tab {
        PanelTab::Daily if view.automation.daily.active => Some(palette.success),
        PanelTab::Queue if view.automation.queue.state == QueueRunState::Running => {
            Some(palette.warning)
        }
        PanelTab::Activity
            if state.ranked_script_active || state.star_hunt_active || state.red_packet_listening =>
        {
            Some(palette.secondary_accent)
        }
        PanelTab::Resources if !view.world.material_changes.is_empty() => {
            Some(palette.secondary_accent)
        }
        _ => None,
    }
}

/// Exact MyPura 2.0.1 8-tab 4×2 navigation strip (`设置 | 资源 | 日常 | 刷关` / `活动 | 阵容 | 剧情 | 其它`).
fn draw_mypura_eight_tab_grid(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &UiState,
    view: &mut UiViewData<'_>,
) {
    let active_tab = view.settings.display.panel_tab;
    let cell_w = ((ui.available_width() - 20.0) / 4.0).clamp(58.0, 88.0);

    Frame::new()
        .fill(palette.canvas_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            Grid::new("aoqi_mypura_8tab_grid")
                .num_columns(4)
                .spacing(Vec2::new(3.0, 3.0))
                .show(ui, |ui| {
                    for (idx, tab) in PanelTab::CONSUMER_EIGHT.iter().copied().enumerate() {
                        let selected = active_tab == tab;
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
                        let text_color = if selected {
                            palette.on_accent
                        } else {
                            palette.text_primary
                        };
                        let resp = ui.add_sized(
                            Vec2::new(cell_w, 26.0),
                            Button::new(
                                RichText::new(tab.label_zh())
                                    .size(12.0)
                                    .strong()
                                    .color(text_color),
                            )
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(4)),
                        );
                        if let Some(dot) = tab_live_indicator(tab, palette, state, view) {
                            let p = Pos2::new(resp.rect.max.x - 6.5, resp.rect.min.y + 6.5);
                            ui.painter().circle_filled(p, 2.8, dot);
                        }
                        if resp.clicked() {
                            view.settings.display.panel_tab = tab;
                        }
                        if idx == 3 || idx == 7 {
                            ui.end_row();
                        }
                    }
                });
        });
}

fn draw_dev_tab_strip(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &UiState,
    view: &mut UiViewData<'_>,
) {
    draw_mypura_eight_tab_grid(ui, palette, state, view);
    ui.add_space(4.0);
    let active_tab = view.settings.display.panel_tab;
    let half_w = ((ui.available_width() - 6.0) / 2.0).max(110.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (tab, label) in [
            (PanelTab::Dashboard, "性能监控"),
            (PanelTab::Diagnostics, "协议与日志"),
        ] {
            let selected = active_tab == tab;
            let resp = ui.add_sized(
                Vec2::new(half_w, 22.0),
                Button::new(
                    RichText::new(label)
                        .size(11.0)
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
            );
            if resp.clicked() {
                view.settings.display.panel_tab = tab;
            }
        }
    });
}
