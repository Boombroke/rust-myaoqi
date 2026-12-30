//! Explicit reads for saving bags and reconciling a change after evolution.
//! Neither a preview nor a local replacement sends a formation write.
use super::app::ClientRuntime;
use aoqi_automation::evolution::ActiveTeam;
use aoqi_protocol::{BagCodePreset, FormationSpec, PacketRecordMode, XtPacket};
use aoqi_telemetry::unix_millis;

pub enum LineupRequest {
    Preview(String),
    SaveBag(String),
    Before,
    After,
}

impl ClientRuntime {
    pub(super) fn request_lineup(&mut self, request: LineupRequest) {
        if self.ui_app.state.record_mode != PacketRecordMode::Idle {
            self.show_toast("请先停止录制再读取阵容".into());
            return;
        }
        if self.lineup_write_pending() || self.feedback.waiting("PJXExtension", "2_2_10") {
            self.show_toast("正在处理阵容操作，请等待回包".into());
            return;
        }
        self.submit_action(
            "读取当前阵容",
            "PJXExtension",
            "2_2_10",
            serde_json::json!({}),
        );
        if self.feedback.waiting("PJXExtension", "2_2_10") {
            self.feedback.lineup_request = Some(request);
        }
    }

    pub(super) fn clear_evolution_record(&mut self) {
        self.feedback.evolution_record = None;
        self.ui_app.state.evolution_record = None;
    }

    pub(super) fn handle_lineup_reply(
        &mut self,
        request: LineupRequest,
        packet: &XtPacket,
    ) -> String {
        let Some(spec) = aoqi_automation::world::formation_from_reply(packet) else {
            return "回包中未找到有效的当前阵容，请在游戏里核对出战状态".into();
        };
        match request {
            LineupRequest::Preview(before) => {
                let state = &mut self.ui_app.state;
                if state.formation_code_input != before {
                    return "已收到阵容，保留了你刚编辑的内容".into();
                }
                state.formation_code_input = aoqi_protocol::encode_formation_code(&spec);
                state.parsed_formation_preview = Some(spec);
                "当前阵容已载入预览，保存前请核对站位".into()
            }
            LineupRequest::SaveBag(name) => {
                if !aoqi_automation::world::explicit_positions(packet, &spec) {
                    return "当前阵容缺少明确站位，未保存背包码".into();
                }
                self.save_live_bag(name, spec)
            }
            LineupRequest::Before | LineupRequest::After => {
                let Some(team) = ActiveTeam::from_reply(packet) else {
                    return "无法确认唯一的阵型和精灵站位，请在游戏内核对".into();
                };
                if matches!(request, LineupRequest::Before) {
                    self.ui_app.state.evolution_record = Some(team.summary());
                    self.feedback.evolution_record = Some(team);
                    "已记录进化前阵容，进化后请再次读取核对".into()
                } else {
                    self.reconcile_evolution(team)
                }
            }
        }
    }

    fn save_live_bag(&mut self, name: String, mut spec: FormationSpec) -> String {
        spec.slots.sort_by_key(|s| s.slot_index);
        let ids = spec.slots.iter().map(|s| s.pet_id).collect();
        let Some(entry) = BagCodePreset::from_pets(&name, ids, unix_millis()) else {
            return "阵容或背包名称无效，未保存".into();
        };
        let mut next = self.settings.clone();
        let bags = &mut next.game.bag_presets;
        if let Some(old) = bags.iter_mut().find(|b| b.name == name) {
            if !self.confirm_cost(&format!(
                "确认覆盖本地背包「{name}」？\n{}\n→ {}",
                old.code, entry.code
            )) {
                return "已保留原背包码".into();
            }
            *old = entry;
        } else {
            bags.push(entry);
        }
        if let Err(e) = self.profile.save(&self.paths, &next) {
            return format!("背包码保存失败：{e}");
        }
        self.settings.game.bag_presets = next.game.bag_presets;
        format!("已根据最新阵容保存本地背包「{name}」")
    }

    fn reconcile_evolution(&mut self, team: ActiveTeam) -> String {
        let Some(before) = self.feedback.evolution_record.as_ref() else {
            return "请先记录进化前阵容".into();
        };
        let change = match before.replacement(&team) {
            Ok(change) => change,
            Err(reason) => return reason.into(),
        };
        let mut next = self.settings.clone();
        let mut names = Vec::new();
        if next.game.sync_evolved_packages {
            match change.updated_bags(&next.game.bag_presets, unix_millis()) {
                Ok((bags, updated)) => {
                    next.game.bag_presets = bags;
                    names = updated;
                }
                Err(error) => return error,
            }
        }
        let preview = next.game.restore && change.previous_slot != change.current_slot;
        let ids = format!(
            "{} 位 #{} → {} 位 #{}",
            change.previous_slot, change.previous_id, change.current_slot, change.current_id
        );
        if names.is_empty() && !preview {
            return format!("{ids}，无待更新的背包码或回位预览");
        }
        let mut question = format!("阵容变化也可能是换宠。请确认确实执行了进化或继承。\n{ids}");
        if !names.is_empty() {
            question.push_str(&format!(
                "\n同步 {} 个本地背包码：{}",
                names.len(),
                names.join("、")
            ));
        }
        if preview {
            question.push_str("\n将回位方案载入阵型预览，覆盖当前输入。");
        }
        question.push_str("\n仅更新本地内容，确认继续？");
        if !self.confirm_cost(&question) {
            return "已取消，保留原记录和背包码".into();
        }
        if !names.is_empty() {
            if let Err(e) = self.profile.save(&self.paths, &next) {
                return format!("背包码保存失败：{e}");
            }
            self.settings.game.bag_presets = next.game.bag_presets;
        }
        self.clear_evolution_record();
        let mut result = format!("已同步 {} 个本地背包码", names.len());
        if preview {
            let state = &mut self.ui_app.state;
            state.formation_code_input = aoqi_protocol::encode_formation_code(&change.restored);
            state.parsed_formation_preview = Some(change.restored);
            state.lineup_sub_tab = aoqi_ui::state::LineupSubTab::Parse;
            result.push_str("，请核对回位预览后手动应用");
        }
        result
    }
}
