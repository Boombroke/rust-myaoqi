//! Tab 8 — 其它 (1:1 aligned with MyPura 2.0.1:
//! 「改模系统」战斗/背包改模 + 同步改模通灵兽 + MYMODEL改模码导入/分享 ·
//! 「灵骑充能 & 源兽转换」· 「往期活动 & 服饰 (带花钻安全确认)」· 「联盟成员战力」· 「多多号查询 & 诊断」).

use aoqi_protocol::{
    ModelTransmogRule, CLOTHES_CATALOG_ITEMS, PAST_ACTIVITY_CATALOG,
};
use egui::{ComboBox, CornerRadius, DragValue, Frame, Grid, Margin, RichText, Stroke, Ui, Vec2};

use crate::state::{UiAction, UiState, UiViewData};
use crate::theme::ThemePalette;
use crate::widgets::{
    card, card_with_header_actions, danger_button, mini_action_button, primary_button,
    secondary_button, tag_badge, toggle_row,
};

pub fn draw(
    ui: &mut Ui,
    palette: &ThemePalette,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
    actions: &mut Vec<UiAction>,
) {
    ui.collapsing("战斗场景与背包高清立绘", |ui| {
        let g = &mut view.settings.game;
        ui.weak("替换默认、白虎回合及兼容的编号战场背景，保留站位、回合与技能动画。图片按 12∶7 居中裁切，只在本机显示。");
        ui.horizontal_wrapped(|ui| {
            if secondary_button(ui, palette, "选择战场图片").clicked() {
                actions.push(UiAction::Browse(crate::state::LocalFile::BattleScene));
            }
            if g.battle_scene_path.is_empty() {
                ui.weak("使用游戏原图");
            } else {
                if ui.small_button("还原").clicked() { g.battle_scene_path.clear(); }
                if let Some(name) = std::path::Path::new(&g.battle_scene_path).file_name() {
                    ui.label(name.to_string_lossy().as_ref()).on_hover_text(&g.battle_scene_path);
                }
            }
        });
        toggle_row(ui, palette, "背包 H5 高清立绘", None, &mut g.backpack_hd);
        ui.weak("可与背包改模规则联用。保存配置后下次加载生效，已经载入的素材需刷新游戏。缺少官方海报或图层不兼容时使用原图。");
        for source in ["battle_scene", "h5_poster"] {
            if let Some(entry) = view.recent_logs.iter().rev().find(|e| e.source == source) {
                ui.label(format!("最近加载 · {}", entry.message));
            }
        }
    });
    ui.collapsing("服饰、昵称卡和技能特效", |ui| {
        ui.weak("从这个账号的缓存中选择同版本资源。影响本机所有使用相同资源的角色，保存后下次加载生效。");
        if secondary_button(ui, palette, "扫描本地资源").clicked() {
            actions.push(UiAction::ScanVisualAssets);
        }
        for (k, family) in ["服饰素材", "昵称卡", "技能特效"].iter().enumerate() {
            let [src, dst] = &mut view.settings.game.local_visual_pairs[k];
            let groups = state.local_assets.as_ref().map(|g| g[k].as_slice()).unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                ui.label(*family);
                let ids = |items: Vec<u32>, value: &mut u32, ui: &mut Ui, key| {
                    let prev = *value;
                    egui::ComboBox::from_id_salt((family,key)).width(78.)
                        .selected_text(if prev == 0 { "选择".into() } else { format!("#{prev}") })
                        .show_ui(ui, |ui| {
                            for id in items { ui.selectable_value(value, id, format!("#{id}")); }
                        });
                    *value != prev
                };
                if !groups.is_empty() {
                    let mut sources: Vec<_> = groups.iter().flatten().copied().collect();
                    sources.sort_unstable();
                    sources.dedup();
                    if ids(sources, src, ui, 0) { *dst = 0; }
                    ui.label("→");
                    let mut targets: Vec<_> = groups.iter().filter(|g| g.contains(src))
                        .flatten().copied().filter(|id| *id != *src).collect();
                    targets.sort_unstable();
                    targets.dedup();
                    ids(targets, dst, ui, 1);
                } else if *src > 0 {
                    ui.label(format!("#{src} → #{dst}"));
                } else if state.local_assets.is_some() {
                    ui.weak("缺少同版本资源");
                }
                if *src > 0 && ui.small_button("还原").clicked() { *src = 0; *dst = 0; }
            });
        }
    });
    // 1. 改模系统 (战斗改模 / 背包改模 / 同步改模通灵兽 / MYMODEL 改模码)
    card(ui, palette, Some("本地外观替换"), None, |ui| {
        let g = &mut view.settings.game;
        ui.horizontal_wrapped(|ui| {
            toggle_row(ui, palette, "战斗动作", None, &mut g.model_battle);
            toggle_row(ui, palette, "精灵小图标", None, &mut g.model_bag);
        });
        ui.label(RichText::new("保存配置后在下次加载时应用。仅替换本账号已缓存的同版本资源，缺失时保留原样。")
            .size(11.5).color(palette.text_secondary));

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if mini_action_button(
                ui,
                palette,
                if state.model_rules_for_bag {
                    "当前：背包改模 (切换)"
                } else {
                    "当前：战斗改模 (切换)"
                },
            )
            .clicked()
            {
                state.model_rules_for_bag = !state.model_rules_for_bag;
            }
            if mini_action_button(ui, palette, "分享改模码").clicked() {
                actions.push(UiAction::CopyModelRulesCode {
                    for_bag: state.model_rules_for_bag,
                });
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("原型").size(11.0).color(palette.text_secondary));
            ui.add(DragValue::new(&mut state.new_model_src_id).range(0..=999_999));
            ui.label(RichText::new("-> 目标").size(11.0).color(palette.text_secondary));
            ui.add(DragValue::new(&mut state.new_model_dst_id).range(0..=999_999));
            if primary_button(ui, palette, "添加规则").clicked()
                && state.new_model_src_id > 0
                && state.new_model_dst_id > 0
                && state.new_model_src_id != state.new_model_dst_id
            {
                let rules = if state.model_rules_for_bag {
                    &mut view.settings.game.bag_transmog_rules
                } else {
                    &mut view.settings.game.model_rules
                };
                if let Some(existing) = rules
                    .iter_mut()
                    .find(|r| r.source_id == state.new_model_src_id)
                {
                    existing.target_id = state.new_model_dst_id;
                } else {
                    rules.push(ModelTransmogRule {
                        source_id: state.new_model_src_id,
                        target_id: state.new_model_dst_id,
                    });
                }
            }
        });

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.model_code_input)
                    .desired_width((ui.available_width() - 110.0).max(110.0))
                    .hint_text("粘贴 MYMODEL 或 原型>目标 改模码"),
            );
            if secondary_button(ui, palette, "导入改模码").clicked()
                && !state.model_code_input.trim().is_empty()
            {
                actions.push(UiAction::ImportModelRulesCode {
                    code: state.model_code_input.trim().to_owned(),
                    for_bag: state.model_rules_for_bag,
                    overwrite: state.model_import_overwrite,
                });

            }
        });
        ui.checkbox(
            &mut state.model_import_overwrite,
            RichText::new("全覆盖导入（关闭则合并导入并保留已有规则）")
                .size(10.5)
                .color(palette.text_muted),
        );

        let rules = if state.model_rules_for_bag {
            &mut view.settings.game.bag_transmog_rules
        } else {
            &mut view.settings.game.model_rules
        };
        if rules.is_empty() {
            ui.label(
                RichText::new("还没有规则，选择原型和目标后即可添加。")
                    .size(10.5)
                    .color(palette.text_muted),
            );
        } else {
            let mut remove_idx = None;
            for (idx, rule) in rules.iter().enumerate() {
                ui.horizontal(|ui| {
                    tag_badge(
                        ui,
                        palette.secondary_accent,
                        &format!("#{} -> #{}", rule.source_id, rule.target_id),
                    );
                    if mini_action_button(ui, palette, "删除").clicked() {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(i) = remove_idx {
                rules.remove(i);
            }
        }
    });

    ui.add_space(6.0);

    // 2. 灵骑充能 & 源兽转换
    card(ui, palette, Some("灵骑充能 · 源兽转换"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            ComboBox::from_id_salt("charge_ride")
                .selected_text(if view.world.rides.contains_key(&state.ride_selected_id) {
                    format!("灵骑 #{}", state.ride_selected_id)
                } else { "选择灵骑".into() })
                .show_ui(ui, |ui| {
                    if view.world.rides.is_empty() { ui.weak("请先刷新灵骑"); }
                    for (id, balance) in &view.world.rides {
                        let title = view.world.ride_recipe(*id).map_or("", |r| r.title.as_str());
                        ui.selectable_value(&mut state.ride_selected_id, *id, format!("{title} #{id} · 余 {balance} 次"));
                    }
                });
            if mini_action_button(ui, palette, "刷新灵骑").clicked() {
                actions.push(UiAction::RefreshRides);
            }
        });
        if let Some(remaining) = view.world.recent_ride_balance(state.ride_selected_id, aoqi_telemetry::unix_millis()) {
            ui.label(format!("剩余 {remaining} / 500 次"));
            super::tab_queue::ride_cost(ui, view.world, state.ride_selected_id);
            ui.horizontal_wrapped(|ui| {
                let Some(recipe) = view.world.ride_recipe(state.ride_selected_id) else { return; };
                let max = recipe.ceiling.saturating_sub(remaining) / recipe.battles;
                for count in [1, 10, max].into_iter().collect::<std::collections::BTreeSet<_>>() {
                    if count == 0 || count > max { continue; }
                    if secondary_button(ui, palette, &format!("补 {count} 份")).clicked() {
                        actions.push(UiAction::ChargeRide { ride_id: state.ride_selected_id, count });
                    }
                }
            });
        } else {
            ui.weak("请刷新并选择灵骑，次数有效期为 30 秒。");
        }

        ui.add_space(5.0);
        if let Some(status) = &state.ride_status {
            ui.weak(status);
        }
        const BEAST_MODES: [&str; 3] = ["源兽转换", "五连猎神使", "五十连猎神使"];
        let b_idx = (state.beast_convert_mode as usize).min(BEAST_MODES.len() - 1);
        ui.horizontal_wrapped(|ui| {
            ComboBox::from_id_salt("aoqi_other_beast_mode")
                .width(120.0)
                .selected_text(BEAST_MODES[b_idx])
                .show_ui(ui, |ui| {
                    for (i, &m) in BEAST_MODES.iter().enumerate() {
                        ui.selectable_value(&mut state.beast_convert_mode, i as u8, m);
                    }
                });
            if mini_action_button(ui, palette, "刷新源兽").clicked() {
                actions.push(UiAction::RefreshBeasts);
            }
            if primary_button(ui, palette, "执行转换").clicked() {
                actions.push(UiAction::ConvertBeast {
                    mode: state.beast_convert_mode,
                });
            }
        });
    });

    ui.add_space(6.0);

    // 3. 往期活动 & 服饰 (带花钻安全确认)
    card(ui, palette, Some("往期活动 · 绝版服饰"), None, |ui| {
        ui.horizontal_wrapped(|ui| {
            for act in PAST_ACTIVITY_CATALOG {
                if secondary_button(ui, palette, act.name)
                    .on_hover_text(act.desc)
                    .clicked()
                {
                    actions.push(UiAction::OpenActivityEntry {
                        id: act.id.to_owned(),
                        name: act.name.to_owned(),
                        ext: act.ext.to_owned(),
                        cmd: act.cmd.to_owned(),
                    });
                }
            }
        });

        ui.add_space(4.0);
        ui.label(
            RichText::new("经典服饰快捷购买（涉及钻石消耗前需二次确认）")
                .size(10.5)
                .color(palette.text_secondary),
        );
        ui.horizontal_wrapped(|ui| {
            for cloth in CLOTHES_CATALOG_ITEMS {
                if mini_action_button(
                    ui,
                    palette,
                    &format!("{} ({}钻)", cloth.name, cloth.diamond_cost),
                )
                .clicked()
                {
                    state.pending_clothes_confirm =
                        Some((cloth.id, cloth.name.to_owned(), cloth.diamond_cost));
                }
            }
        });

        if let Some((cid, cname, cost)) = state.pending_clothes_confirm.clone() {
            ui.add_space(4.0);
            Frame::new()
                .fill(palette.canvas_bg)
                .stroke(Stroke::new(1.0, palette.warning))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "执行当前操作「{cname}」需要消耗钻石（{cost} 钻），确定继续吗？"
                        ))
                        .size(11.0)
                        .color(palette.warning),
                    );
                    ui.horizontal(|ui| {
                        if danger_button(ui, palette, "确认购买").clicked() {
                            actions.push(UiAction::PurchaseClothes {
                                item_id: cid,
                                name: cname,
                                diamond_cost: cost,
                            });
                            state.pending_clothes_confirm = None;
                        }
                        if secondary_button(ui, palette, "取消").clicked() {
                            state.pending_clothes_confirm = None;
                        }
                    });
                });
        }
    });

    ui.add_space(6.0);

    // 4. 联盟成员战力
    card_with_header_actions(
        ui,
        palette,
        Some("联盟成员战力"),
        None,
        |ui| mini_action_button(ui, palette, "刷新联盟详情").clicked(),
        |ui, refresh| {
            if refresh {
                actions.push(UiAction::RefreshAlliancePower);
            }
            ui.add(
                egui::TextEdit::singleline(&mut state.alliance_member_search)
                    .desired_width((ui.available_width() - 8.0).max(120.0))
                    .hint_text("搜索成员名称（按灵初总战斗力由高到低排序）"),
            );
            ui.add_space(4.0);
            let q = state.alliance_member_search.trim().to_ascii_lowercase();
            let filtered: Vec<_> = view
                .world
                .alliance_members
                .iter()
                .filter(|m| q.is_empty() || m.name.to_ascii_lowercase().contains(&q))
                .collect();

            if filtered.is_empty() {
                ui.label(
                    RichText::new(if view.world.alliance_members.is_empty() {
                        "点击右上角「刷新联盟详情」查询联盟成员灵初总战力排行。"
                    } else {
                        "没有找到匹配的成员。"
                    })
                    .size(11.0)
                    .color(palette.text_muted),
                );
            } else {
                Grid::new("aoqi_alliance_power_grid")
                    .num_columns(3)
                    .striped(true)
                    .max_col_width((ui.available_width() * 0.48).max(96.0))
                    .spacing(Vec2::new(8.0, 3.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new("排名").size(10.5).strong().color(palette.text_secondary));
                        ui.label(RichText::new("成员名称").size(10.5).strong().color(palette.text_secondary));
                        ui.label(RichText::new("灵初总战力").size(10.5).strong().color(palette.text_secondary));
                        ui.end_row();
                        for m in filtered.into_iter() {
                            ui.label(RichText::new(format!("#{}", m.rank)).size(11.0).color(palette.accent));
                            ui.add(egui::Label::new(RichText::new(&m.name).size(11.0).color(palette.text_primary)).truncate());
                            ui.label(RichText::new(format!("{}", m.total_power)).size(11.0).strong().color(palette.secondary_accent));
                            ui.end_row();
                        }
                    });
            }
        },
    );

    ui.add_space(6.0);

    // 5. 多多号快捷查询 & 高级诊断开关
    card(ui, palette, Some("杂项工具"), None, |ui| {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.lucky_did_input)
                    .desired_width((ui.available_width() - 80.0).max(110.0))
                    .hint_text("请输入其它多多号"),
            );
            if primary_button(ui, palette, "查询").clicked() {
                actions.push(UiAction::QueryLuckyDid(state.lucky_did_input.trim().to_owned()));
            }
        });
        if let Some((did,name))=&view.world.queried_player {
            if did == state.lucky_did_input.trim() { ui.label(format!("{name}  ·  {did}")); }
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if secondary_button(
                ui,
                palette,
                if state.dev_mode {
                    "关闭性能与协议诊断"
                } else {
                    "开启性能与协议诊断"
                },
            )
            .on_hover_text("展开或收起开发者性能监控、接口流、Xt 协议监听与运行日志面板")
            .clicked()
            {
                state.dev_mode = !state.dev_mode;
                actions.push(UiAction::ToggleDevMode);
            }
            if secondary_button(ui, palette, "打开配置目录").clicked() {
                actions.push(UiAction::OpenConfigFolder);
            }
            if secondary_button(ui, palette, "打开日志目录").clicked() {
                actions.push(UiAction::OpenLogsFolder);
            }
        });
    });
}
