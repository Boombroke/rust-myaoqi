//! Tab 2 — 资源 (1:1 aligned with MyPura 2.0.1:
//! 「资源面板」6大分类实时监控 · 「变动日志」本次/历史/导出CSV · 「养成与兑换」养成缺口检查 + 11大兑换中心商店).

use aoqi_protocol::{
    classify_resource_name, ExchangeShopId, ResourceCategory, SHOP_CATALOG_ITEMS,
};
use egui::{Button, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{ResourceSubTab, ShopTab, UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, card_with_header_actions, danger_button, mini_action_button, primary_button,
    secondary_button, status_pill, tag_badge,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // Sub-tab switcher: 资源面板 | 变动日志 | 养成与兑换
    ui.columns(ResourceSubTab::ALL.len(), |cols| {
        for (idx, sub) in ResourceSubTab::ALL.iter().copied().enumerate() {
            let selected = state.resource_sub_tab == sub;
            let fill = if selected {
                palette.secondary_accent
            } else {
                palette.card_elevated_bg
            };
            let text_col = if selected {
                palette.on_accent
            } else {
                palette.text_secondary
            };
            if cols[idx]
                .add_sized(
                    Vec2::new(cols[idx].available_width(), 24.0),
                    Button::new(RichText::new(sub.label_zh()).size(11.5).strong().color(text_col))
                        .fill(fill)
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
                state.resource_sub_tab = sub;
            }
        }
    });
    ui.add_space(6.0);

    match state.resource_sub_tab {
        ResourceSubTab::Panel => draw_resource_panel(ui, palette, state, view, actions),
        ResourceSubTab::Logs => draw_resource_logs(ui, palette, state, view, actions),
        ResourceSubTab::Exchange => draw_cultivation_and_exchange(ui, palette, state, view, actions),
    }
}

const RESOURCE_PAGE_SIZE: usize = 30;

fn page_start(ui: &mut Ui, page: &mut usize, total: usize) -> usize {
    let pages = total.div_ceil(RESOURCE_PAGE_SIZE).max(1);
    *page = (*page).min(pages - 1);
    if pages > 1 {
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(*page > 0, Button::new("上一页")).clicked() {
                *page -= 1;
            }
            ui.label(format!("{} / {pages} 页 · 共 {total} 条", *page + 1));
            if ui.add_enabled(*page + 1 < pages, Button::new("下一页")).clicked() {
                *page += 1;
            }
        });
    }
    *page * RESOURCE_PAGE_SIZE
}

fn draw_resource_panel(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card_with_header_actions(
        ui,
        palette,
        Some("资源面板"),
        None,
        |ui| {
            let refresh = mini_action_button(ui, palette, "刷新")
                .on_hover_text("向游戏请求最新背包与材料资源快照")
                .clicked();
            refresh
        },
        |ui, refresh| {
            if refresh {
                actions.push(UiAction::RefreshResources);
            }

            // Search box ("搜索资源名称")
            ui.horizontal(|ui| {
                if ui.add(
                    egui::TextEdit::singleline(&mut state.resource_search)
                        .desired_width((ui.available_width() - 48.0).max(120.0))
                        .hint_text("搜索资源名称"),
                ).changed() {
                    state.resource_page = 0;
                }
                if !state.resource_search.is_empty() && mini_action_button(ui, palette, "清空").clicked() {
                    state.resource_search.clear();
                    state.resource_page = 0;
                }
            });

            ui.add_space(4.0);
            // Exact MyPura 6 categories + All
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for cat in ResourceCategory::ALL {
                    let sel = state.resource_category == cat;
                    if ui
                        .add(
                            Button::new(
                                RichText::new(cat.label_zh())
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
                        state.resource_category = cat;
                        state.resource_page = 0;
                    }
                }
            });

            ui.add_space(6.0);
            let q = state.resource_search.trim().to_ascii_lowercase();
            let mut rows: Vec<(&str, u64, ResourceCategory)> = view
                .world
                .materials
                .iter()
                .filter(|(k, _)| !k.starts_with("arena_") && k.as_str() != "mail_unread")
                .map(|(k, &v)| (k.as_str(), v, classify_resource_name(k)))
                .filter(|(name, _, cat)| {
                    (state.resource_category == ResourceCategory::All
                        || *cat == state.resource_category)
                        && (q.is_empty() || name.to_ascii_lowercase().contains(&q))
                })
                .collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

            if rows.is_empty() {
                ui.label(
                    RichText::new(if view.world.player.logged_in {
                        "没有匹配的资源，点击右上角「刷新」读取最新背包资源。"
                    } else {
                        "正在等待进入游戏，登录后将自动同步货币、材料、元魂、星轮、星神与源兽资源。"
                    })
                    .size(11.5)
                    .color(palette.text_muted),
                );
            } else {
                let start = page_start(ui, &mut state.resource_page, rows.len());
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        Grid::new("aoqi_resource_table")
                            .num_columns(3)
                            .striped(true)
                            .max_col_width((ui.available_width() * 0.50).max(96.0))
                            .spacing(Vec2::new(8.0, 4.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new("资源名称").size(11.0).strong().color(palette.text_secondary));
                                ui.label(RichText::new("分类").size(11.0).strong().color(palette.text_secondary));
                                ui.label(RichText::new("持有").size(11.0).strong().color(palette.text_secondary));
                                ui.end_row();
                                for (name, qty, cat) in rows.into_iter().skip(start).take(RESOURCE_PAGE_SIZE) {
                                    ui.add(egui::Label::new(RichText::new(name).size(11.5).color(palette.text_primary)).truncate());
                                    tag_badge(ui, palette.secondary_accent, cat.label_zh());
                                    ui.label(RichText::new(format!("{qty}")).size(11.5).strong().color(palette.accent));
                                    ui.end_row();
                                }
                            });
                    });
            }
        },
    );
}

fn draw_resource_logs(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    card_with_header_actions(
        ui,
        palette,
        Some("资源变动日志"),
        None,
        |ui| {
            let count = view.world.material_changes.len();
            status_pill(
                ui,
                if count > 0 { palette.success } else { palette.text_muted },
                &format!("本次 {count} 条"),
            );
        },
        |ui, ()| {
            ui.horizontal_wrapped(|ui| {
                if primary_button(ui, palette, "导出 CSV")
                    .on_hover_text("导出 MyPura 同款格式 (时间,资源名称,变动数量)")
                    .clicked()
                {
                    actions.push(UiAction::ExportResourceLogsCsv);
                }
                if secondary_button(ui, palette, "打开目录").clicked() {
                    actions.push(UiAction::OpenLogsFolder);
                }
                if danger_button(ui, palette, "清除本次记录").clicked() {
                    state.resource_log_page = 0;
                    actions.push(UiAction::ClearResourceLogs);
                }
            });

            ui.add_space(6.0);
            if view.world.material_changes.is_empty() {
                ui.label(
                    RichText::new("暂无资源变更。收到同一资源的新余额时将记录与上次的差额。")
                        .size(11.5)
                        .color(palette.text_muted),
                );
            } else {
                let start = page_start(ui, &mut state.resource_log_page, view.world.material_changes.len());
                Frame::new()
                    .fill(palette.canvas_bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        Grid::new("aoqi_resource_changes_grid")
                            .num_columns(3)
                            .striped(true)
                            .max_col_width((ui.available_width() * 0.48).max(96.0))
                            .spacing(Vec2::new(8.0, 4.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new("时间").size(10.5).strong().color(palette.text_secondary));
                                ui.label(RichText::new("资源名称").size(10.5).strong().color(palette.text_secondary));
                                ui.label(RichText::new("变动数量").size(10.5).strong().color(palette.text_secondary));
                                ui.end_row();
                                for entry in view.world.material_changes.iter().rev().skip(start).take(RESOURCE_PAGE_SIZE) {
                                    ui.label(RichText::new(&entry.time_label).size(10.5).color(palette.text_muted));
                                    ui.add(egui::Label::new(RichText::new(&entry.item_name).size(11.0).color(palette.text_primary)).truncate());
                                    let col = if entry.delta >= 0 {
                                        palette.success
                                    } else {
                                        palette.danger
                                    };
                                    ui.label(
                                        RichText::new(format!("{:+} → {}", entry.delta, entry.balance))
                                            .size(11.0)
                                            .strong()
                                            .color(col),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
            }
        },
    );
}

fn draw_cultivation_and_exchange(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    // 1. 养成详情检查
    card(ui, palette, Some("养成详情检查"), None, |ui| {
        ui.label(RichText::new("按本地目标计算差额。只收到全队总战力时，单只精灵显示待同步。").size(11.5).color(palette.text_secondary));
        ui.horizontal_wrapped(|ui| {
            ui.label("单只目标战力");
            ui.add(DragValue::new(&mut state.cultivation_target).range(1..=u32::MAX).speed(100));
            if primary_button(ui, palette, "检查当前阵容").clicked() {
                actions.push(UiAction::StartCultivationCheck(state.cultivation_target));
            }
        });
        if view.world.cultivation_results.is_empty() {
            ui.label(
                RichText::new("请先在游戏内打开阵型。")
                    .size(11.0)
                    .color(palette.text_muted),
            );
        } else {
            ui.add_space(4.0);
            for item in view.world.cultivation_results.iter().take(20) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&item.pet_name).size(11.5).strong().color(palette.text_primary));
                    tag_badge(ui, palette.accent, &item.tier_label);
                    ui.label(RichText::new(&item.gap_text).size(11.0).color(palette.text_secondary));
                });
            }
        }
    });

    ui.add_space(6.0);

    // 2. 兑换中心 (All 11 MyPura Shops)
    let header_shop = state.selected_shop;
    card_with_header_actions(
        ui,
        palette,
        Some("兑换中心"),
        None,
        |ui| match header_shop {
            ShopTab::Catalog(shop) => mini_action_button(ui, palette, "刷新商店").clicked().then_some(shop),
            ShopTab::Cultivation => {
                ui.weak("仅限游戏内操作");
                None
            }
        },
        |ui, refresh| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                let mut tabs = ExchangeShopId::ALL.map(ShopTab::Catalog).to_vec();
                tabs.insert(3, ShopTab::Cultivation);
                for shop in tabs {
                    let sel = state.selected_shop == shop;
                    if ui
                        .add(
                            Button::new(
                                RichText::new(shop.label_zh())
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
                        state.selected_shop = shop;
                    }
                }
            });

            ui.add_space(5.0);
            let ShopTab::Catalog(selected_shop) = state.selected_shop else {
                ui.colored_label(palette.warning, "养成商店含钻石商品，刷新也可能消耗金币。");
                ui.label("请在游戏内的兑换商店核对当期商品、价格和币种。底部的金币标价是刷新费用。");
                return;
            };
            if refresh == Some(selected_shop) {
                actions.push(UiAction::RefreshShop(selected_shop));
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} · 消耗 {}",
                        selected_shop.label_zh(),
                        selected_shop.currency_label_zh()
                    ))
                    .size(11.0)
                    .color(palette.secondary_accent),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(DragValue::new(&mut state.shop_buy_count).range(1..=40).prefix("数量 "));
                });
            });

            ui.add_space(4.0);
            let now = aoqi_telemetry::unix_millis();
            let mut remote = view.world.shop_listings.iter().filter(|row| row.shop == selected_shop).peekable();
            let received = remote.peek().is_some();
            if received {
                ui.label(RichText::new("服务器商品 · 仅展示已识别的条目").size(11.5).strong().color(palette.text_primary));
                for row in remote {
                    let stale = now.checked_sub(row.observed_ms).is_none_or(|age| age > 30_000);
                    let text = format!("{} · {} {} · 余 {}{}", row.name, row.price, row.currency,
                        row.remaining, if stale { " · 已过期" } else { "" });
                    ui.label(RichText::new(text).size(11.5).color(if stale { palette.text_muted } else { palette.text_secondary }));
                }
                ui.add_space(5.0);
            }
            let items: Vec<_> = SHOP_CATALOG_ITEMS
                .iter()
                .filter(|it| it.shop == selected_shop)
                .collect();

            if items.is_empty() {
                if received {
                    ui.colored_label(palette.warning, "该商店暂不支持核价兑换，请在游戏内操作。");
                    return;
                }
                ui.label(
                    RichText::new("未收到可识别的商品列表。刷新可查询，本店仅支持查看。")
                        .size(11.0)
                        .color(palette.text_muted),
                );
                if secondary_button(
                    ui,
                    palette,
                    &format!("打开 / 查询{}", selected_shop.label_zh()),
                )
                .clicked()
                {
                    actions.push(UiAction::RefreshShop(selected_shop));
                }
            } else {
                ui.label(RichText::new("本地参考目录 · 仅匹配近期报价后可兑换").size(11.5).color(palette.warning));
                for item in items {
                    Frame::new()
                        .fill(palette.card_elevated_bg)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(7, 5))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let status = match view.world.shop_offers.iter().find(|o| o.shop==item.shop && o.item_id==item.id) {
                                Some(o) if o.matches(item, state.shop_buy_count, aoqi_telemetry::unix_millis()) => format!("已核价 · 剩余 {}",o.remaining),
                                Some(_) => "价格不符、数量超限或报价过期".into(),
                                None => "等待核对价格与余量".into(),
                            };
                            ui.label(RichText::new(status).size(11.5).color(palette.text_secondary));
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(format!("{} ×{}", item.name, item.amount))
                                            .size(11.5)
                                            .strong()
                                            .color(palette.text_primary),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {} · {}限购 {}",
                                            item.price,
                                            selected_shop.currency_label_zh(),
                                            item.cadence,
                                            item.limit
                                        ))
                                        .size(10.0)
                                        .color(palette.text_muted),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let offer=view.world.shop_offers.iter().find(|o| o.shop==item.shop && o.item_id==item.id);
                                        let available=view.automation.socket_connected && offer.is_some_and(|o|o.matches(item,state.shop_buy_count,now));
                                        if ui.add_enabled_ui(available,|ui| mini_action_button(ui,palette,"核对兑换")).inner.clicked() {
                                            actions.push(UiAction::ExchangeShopItem {
                                                shop: item.shop,
                                                item_id: item.id,
                                                item_name: item.name.to_owned(),
                                                count: state.shop_buy_count,
                                            });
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
