//! Tab 6 — 协议与诊断 (ExternalInterface live stream, SmartFox/Xt packet tap &
//! custom Xt sender, Asset Cache stats & cleanup, Rolling Log viewer).

use aoqi_protocol::{format_mb, PacketDirection};
use aoqi_telemetry::LogLevel;
use egui::{
    Button, Color32, CornerRadius, Frame, Grid, Margin, RichText, ScrollArea, Slider, Stroke, Ui,
    Vec2,
};

use crate::state::{DiagnosticsSubTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, danger_button, metric_tile, primary_button, progress_bar_rounded, secondary_button,
    section_label, status_pill, tag_badge,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Segmented sub-tab selector
    Frame::new()
        .fill(palette.canvas_bg)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(4))
        .show(ui, |ui| {
            let btn_w = ((ui.available_width() - 16.0) / 4.0).max(66.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for sub in DiagnosticsSubTab::ALL {
                    let sel = state.diag_sub_tab == sub;
                    if ui
                        .add(
                            Button::new(
                                RichText::new(sub.label_zh())
                                    .size(11.5)
                                    .strong()
                                    .color(if sel {
                                        palette.accent
                                    } else {
                                        palette.text_secondary
                                    }),
                            )
                            .fill(if sel {
                                palette.accent_soft
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(if sel {
                                Stroke::new(1.0, palette.accent)
                            } else {
                                Stroke::NONE
                            })
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(btn_w, 25.0)),
                        )
                        .clicked()
                    {
                        state.diag_sub_tab = sub;
                    }
                }
            });
        });

    ui.add_space(8.0);

    match state.diag_sub_tab {
        DiagnosticsSubTab::ExternalInterface => draw_ei_stream(ui, palette, state, view),
        DiagnosticsSubTab::XtPackets => draw_xt_packets(ui, palette, state, view, actions),
        DiagnosticsSubTab::AssetCache => draw_asset_cache(ui, palette, view, actions),
        DiagnosticsSubTab::Logs => draw_logs(ui, palette, state, view, actions),
    }
}

fn draw_ei_stream(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
) {
    card(
        ui,
        palette,
        Some(&format!("ExternalInterface 调用流 ({})", view.recent_ei_calls.len())),
        Some("实时捕获 SWF 发起的 showWebLogin / getCookie / 游戏脚本桥接调用"),
        |ui| {
            ui.horizontal(|ui| {
                ui.label("筛选");
                ui.add(
                    egui::TextEdit::singleline(&mut state.ei_filter)
                        .desired_width(f32::INFINITY)
                        .hint_text("按方法名或参数关键字过滤..."),
                );
            });

            ui.add_space(6.0);
            let needle = state.ei_filter.trim().to_ascii_lowercase();

            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("aoqi_ei_scroll")
                        .max_height(360.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut count = 0usize;
                            for entry in view.recent_ei_calls.iter().rev() {
                                if !needle.is_empty()
                                    && !entry.method.to_ascii_lowercase().contains(&needle)
                                    && !entry.args_summary.to_ascii_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                count += 1;
                                Frame::new()
                                    .fill(palette.card_elevated_bg)
                                    .stroke(Stroke::new(1.0, palette.border))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&entry.method)
                                                    .size(12.0)
                                                    .strong()
                                                    .monospace()
                                                    .color(palette.accent),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if entry.handled {
                                                        tag_badge(ui, palette.success, "已接管");
                                                    } else {
                                                        tag_badge(ui, palette.warning, "未接管");
                                                    }
                                                },
                                            );
                                        });
                                        if !entry.args_summary.is_empty() {
                                            ui.label(
                                                RichText::new(format!("参数: {}", entry.args_summary))
                                                    .size(11.0)
                                                    .monospace()
                                                    .color(palette.text_secondary),
                                            );
                                        }
                                        if !entry.result_summary.is_empty() {
                                            ui.label(
                                                RichText::new(format!("返回: {}", entry.result_summary))
                                                    .size(11.0)
                                                    .monospace()
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    });
                                ui.add_space(4.0);
                            }

                            if count == 0 {
                                ui.label(
                                    RichText::new("暂无 ExternalInterface 调用记录")
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                            }
                        });
                });
        },
    );
}

fn draw_xt_packets(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // 1. Live SmartFox/Xt Packet Tap Viewer
    card(
        ui,
        palette,
        Some(&format!("SmartFox / Xt 实时抓包 ({})", view.recent_packets.len())),
        Some("只读旁路观察游戏协议帧，支持按扩展名与指令码实时过滤"),
        |ui| {
            let filter_w = (ui.available_width() - 48.0).clamp(110.0, 220.0);
            Grid::new("aoqi_xt_filter_grid")
                .num_columns(2)
                .spacing(Vec2::new(8.0, 4.0))
                .show(ui, |ui| {
                    ui.label("扩展");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.packet_ext_filter)
                            .desired_width(filter_w)
                            .hint_text("TaskExtension"),
                    );
                    ui.end_row();
                    ui.label("指令");
                    ui.add(
                        egui::TextEdit::singleline(&mut state.packet_cmd_filter)
                            .desired_width(filter_w)
                            .hint_text("1019_1_0"),
                    );
                    ui.end_row();
                });

            ui.add_space(6.0);
            let ext_q = state.packet_ext_filter.trim().to_ascii_lowercase();
            let cmd_q = state.packet_cmd_filter.trim().to_ascii_lowercase();

            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("aoqi_xt_packets_scroll")
                        .max_height(210.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut shown = 0usize;
                            for pkt in view.recent_packets.iter().rev() {
                                if !ext_q.is_empty()
                                    && !pkt.ext.to_ascii_lowercase().contains(&ext_q)
                                {
                                    continue;
                                }
                                if !cmd_q.is_empty()
                                    && !pkt.cmd.to_ascii_lowercase().contains(&cmd_q)
                                {
                                    continue;
                                }
                                shown += 1;
                                let (dir_col, dir_lbl) = match pkt.direction {
                                    PacketDirection::Inbound => (palette.success, "IN"),
                                    PacketDirection::Outbound => (palette.secondary_accent, "OUT"),
                                };

                                Frame::new()
                                    .fill(palette.card_elevated_bg)
                                    .stroke(Stroke::new(1.0, palette.border))
                                    .corner_radius(CornerRadius::same(7))
                                    .inner_margin(Margin::symmetric(7, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            tag_badge(ui, dir_col, dir_lbl);
                                            ui.label(
                                                RichText::new(&pkt.ext)
                                                    .size(11.5)
                                                    .strong()
                                                    .monospace()
                                                    .color(palette.text_primary),
                                            );
                                            ui.label(
                                                RichText::new(&pkt.cmd)
                                                    .size(11.5)
                                                    .monospace()
                                                    .color(palette.accent),
                                            );
                                            if let Some(r) = pkt.room_id {
                                                ui.label(
                                                    RichText::new(format!("r={r}"))
                                                        .size(10.5)
                                                        .monospace()
                                                        .color(palette.text_muted),
                                                );
                                            }
                                        });
                                        if !pkt.raw_preview.is_empty() {
                                            ui.label(
                                                RichText::new(&pkt.raw_preview)
                                                    .size(10.5)
                                                    .monospace()
                                                    .color(palette.text_secondary),
                                            );
                                        }
                                    });
                                ui.add_space(3.0);
                            }

                            if shown == 0 {
                                ui.label(
                                    RichText::new("暂无匹配的 Xt 协议帧")
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                            }
                        });
                });
        },
    );

    ui.add_space(8.0);

    // 2. Custom Xt Packet Sender Form
    card(
        ui,
        palette,
        Some("自定义 Xt 指令调试发送器"),
        Some("手动构造并发送扩展指令包 (JSON 参数)"),
        |ui| {
            Grid::new("aoqi_xt_send_grid")
                .num_columns(2)
                .spacing(Vec2::new(8.0, 5.0))
                .show(ui, |ui| {
                    ui.label("扩展名 (ext)");
                    ui.text_edit_singleline(&mut state.xt_send_ext);
                    ui.end_row();
                    ui.label("指令码 (cmd)");
                    ui.text_edit_singleline(&mut state.xt_send_cmd);
                    ui.end_row();
                });

            section_label(ui, palette, "参数对象 (params JSON)");
            ui.add(
                egui::TextEdit::multiline(&mut state.xt_send_params_json)
                    .code_editor()
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            let json_valid = match serde_json::from_str::<serde_json::Value>(&state.xt_send_params_json) {
                Ok(_) => {
                    tag_badge(ui, palette.success, "JSON 语法有效");
                    true
                }
                Err(err) => {
                    ui.label(
                        RichText::new(format!("JSON 语法错误：{err}"))
                            .size(11.0)
                            .color(palette.danger),
                    );
                    false
                }
            };

            ui.add_space(4.0);
            if ui
                .add_enabled_ui(json_valid, |ui| primary_button(ui, palette, "发送 Xt 指令"))
                .inner
                .clicked()
            {
                let ext = state.xt_send_ext.trim();
                let cmd = state.xt_send_cmd.trim();
                if !ext.is_empty() && !cmd.is_empty() {
                    actions.push(UiAction::SendCustomXt {
                        ext: ext.to_owned(),
                        cmd: cmd.to_owned(),
                        params_json: state.xt_send_params_json.clone(),
                    });
                }
            }
        },
    );
}

fn draw_asset_cache(
    ui: &mut Ui,
    palette: &ThemePalette,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(
        ui,
        palette,
        Some("本地 SWF 资源缓存统计"),
        Some("磁盘热缓存大幅减少切图与重进战斗时的网络加载卡顿"),
        |ui| {
            let hits = view.telemetry.cache_hits;
            let misses = view.telemetry.cache_misses;
            let total = hits + misses;
            let rate = if total > 0 {
                (hits as f64 / total as f64) * 100.0
            } else {
                0.0
            };

            let used_mb = view.telemetry.cache_bytes as f64 / (1024.0 * 1024.0);
            let max_mb = view.settings.cache_max_mb.max(32) as f64;
            let usage_frac = (used_mb / max_mb).clamp(0.0, 1.0) as f32;

            ui.columns(3, |cols| {
                metric_tile(
                    &mut cols[0],
                    palette,
                    "命中率",
                    &format!("{rate:.1}%"),
                    &format!("命中 {hits}"),
                    palette.success,
                );
                metric_tile(
                    &mut cols[1],
                    palette,
                    "网络回源",
                    &misses.to_string(),
                    "未命中次数",
                    palette.warning,
                );
                metric_tile(
                    &mut cols[2],
                    palette,
                    "缓存占用",
                    &format!("{} MB", format_mb(view.telemetry.cache_bytes)),
                    &format!("上限 {} MB", view.settings.cache_max_mb),
                    palette.accent,
                );
            });

            ui.add_space(8.0);
            progress_bar_rounded(
                ui,
                palette,
                usage_frac,
                &format!(
                    "磁盘配额：{:.1} MB / {} MB",
                    used_mb, view.settings.cache_max_mb
                ),
                if usage_frac > 0.85 {
                    palette.warning
                } else {
                    palette.accent
                },
            );

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("缓存容量上限");
                ui.add(Slider::new(&mut view.settings.cache_max_mb, 64..=4096).suffix(" MB"));
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if danger_button(ui, palette, "清空资源缓存").clicked() {
                    actions.push(UiAction::ClearAssetCache);
                }
                if secondary_button(ui, palette, "打开配置目录").clicked() {
                    actions.push(UiAction::OpenConfigFolder);
                }
                if secondary_button(ui, palette, "打开日志目录").clicked() {
                    actions.push(UiAction::OpenLogsFolder);
                }
                if secondary_button(ui, palette, "打开战报目录").clicked() {
                    actions.push(UiAction::OpenReplaysFolder);
                }
            });
        },
    );
}

fn draw_logs(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card(
        ui,
        palette,
        Some(&format!("滚动运行日志 ({})", view.recent_logs.len())),
        Some("敏感凭据已自动脱敏，支持按级别与关键字实时检索"),
        |ui| {
            // Level filter pills
            ui.horizontal_wrapped(|ui| {
                for lvl in [
                    LogLevel::Debug,
                    LogLevel::Info,
                    LogLevel::Warn,
                    LogLevel::Error,
                ] {
                    let sel = state.log_min_level == lvl;
                    let col = log_level_color(palette, lvl);
                    if ui
                        .add(
                            Button::new(
                                RichText::new(lvl.label())
                                    .size(11.0)
                                    .strong()
                                    .color(if sel { col } else { palette.text_muted }),
                            )
                            .fill(if sel {
                                palette.tint_bg(col)
                            } else {
                                palette.card_elevated_bg
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if sel {
                                    palette.tint_border(col)
                                } else {
                                    palette.border
                                },
                            ))
                            .corner_radius(CornerRadius::same(7))
                            .min_size(Vec2::new(54.0, 22.0)),
                        )
                        .clicked()
                    {
                        state.log_min_level = lvl;
                    }
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.log_search)
                        .desired_width(f32::INFINITY)
                        .hint_text("搜索日志来源或正文..."),
                );
            });

            ui.add_space(6.0);
            let search = state.log_search.trim().to_ascii_lowercase();

            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("aoqi_logs_scroll")
                        .max_height(300.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut shown = 0usize;
                            for entry in view.recent_logs.iter().rev() {
                                if entry.level < state.log_min_level {
                                    continue;
                                }
                                if !search.is_empty()
                                    && !entry.message.to_ascii_lowercase().contains(&search)
                                    && !entry.source.to_ascii_lowercase().contains(&search)
                                {
                                    continue;
                                }
                                shown += 1;
                                let col = log_level_color(palette, entry.level);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(&entry.timestamp)
                                            .size(10.0)
                                            .monospace()
                                            .color(palette.text_muted),
                                    );
                                    tag_badge(ui, col, entry.level.label());
                                    if !entry.source.is_empty() {
                                        ui.label(
                                            RichText::new(format!("[{}]", entry.source))
                                                .size(10.5)
                                                .monospace()
                                                .color(palette.secondary_accent),
                                        );
                                    }
                                    ui.label(
                                        RichText::new(&entry.message)
                                            .size(11.0)
                                            .monospace()
                                            .color(palette.text_primary),
                                    );
                                });
                            }

                            if shown == 0 {
                                ui.label(
                                    RichText::new("暂无符合条件的日志记录")
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                            }
                        });
                });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if secondary_button(ui, palette, "打开日志目录").clicked() {
                    actions.push(UiAction::OpenLogsFolder);
                }
                if secondary_button(ui, palette, "打开配置目录").clicked() {
                    actions.push(UiAction::OpenConfigFolder);
                }
                status_pill(
                    ui,
                    if view.automation.connected {
                        palette.success
                    } else {
                        palette.text_muted
                    },
                    if view.automation.connected {
                        "自动化桥已就绪"
                    } else {
                        "自动化桥待连接"
                    },
                );
            });
        },
    );
}

fn log_level_color(palette: &ThemePalette, level: LogLevel) -> Color32 {
    match level {
        LogLevel::Debug => palette.text_muted,
        LogLevel::Info => palette.accent,
        LogLevel::Warn => palette.warning,
        LogLevel::Error => palette.danger,
    }
}
