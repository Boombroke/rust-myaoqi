//! Ordinary pack (ppt=0) uses ordered instance IDs, distinct from formation slots
//! and the follow-pet command. Check both the acknowledgement and a fresh read.
use super::app::ClientRuntime;
use aoqi_protocol::{PacketRecordMode, QueueRunState, XtPacket};
use serde_json::{json, Value};

pub enum BagRequest {
    Save(String),
    Prepare(Vec<u32>),
    Write(Vec<u32>),
    Verify(Vec<u32>),
}

fn valid(ids: &[u32]) -> bool {
    ids.len() <= 9
        && ids
            .iter()
            .enumerate()
            .all(|(i, id)| *id > 0 && !ids[..i].contains(id))
}
fn sequence(o: &Value) -> Option<Vec<u32>> {
    let text = o.get("pps")?.as_array()?.first()?.as_str()?;
    if text.is_empty() {
        return Some(Vec::new());
    }
    let ids = text
        .split('#')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    valid(&ids).then_some(ids)
}
fn encoded(ids: &[u32]) -> String {
    if ids.is_empty() {
        "空".into()
    } else {
        ids.iter().map(u32::to_string).collect::<Vec<_>>().join("#")
    }
}

impl ClientRuntime {
    fn bag_busy(&self) -> bool {
        let s = self.hub.status_snapshot();
        self.lineup_write_pending()
            || self.feedback.waiting("PJXExtension", "2_1_10")
            || self.feedback.waiting("PJXExtension", "2_2_10")
            || self.ui_app.state.elite_active
            || self.feedback.ranked.is_some()
            || self.ui_app.state.record_mode != PacketRecordMode::Idle
            || s.story.active
            || s.daily.active
            || matches!(
                s.queue.state,
                QueueRunState::Running | QueueRunState::Paused
            )
            || self.queue_in_flight.is_some()
    }
    pub(super) fn request_bag(&mut self, req: BagRequest) {
        if self.bag_busy() {
            return self.show_toast("请先结束其他任务并等待背包或阵容操作完成".into());
        }
        let (label, cmd, args) = if let BagRequest::Write(ids) = &req {
            if !valid(ids) {
                return self.show_toast("背包含无效或重复编号".into());
            }
            self.hub.discard_lineup();
            let text = if ids.is_empty() {
                String::new()
            } else {
                encoded(ids)
            };
            ("设置普通背包", "2_1_11", json!({"pps":text,"ppt":0}))
        } else {
            ("读取普通背包", "2_1_10", json!({}))
        };
        self.submit_action(label, "PJXExtension", cmd, args);
        if self.feedback.waiting("PJXExtension", cmd) {
            self.feedback.bag = Some(req)
        }
    }
    pub(super) fn handle_bag_reply(&mut self, req: BagRequest, p: &XtPacket) {
        let o = p
            .params
            .as_array()
            .and_then(|a| a.iter().find(|v| v.is_object()))
            .unwrap_or(&p.params);
        let ok = o["r"].as_f64() == Some(1.0) || o["r"] == "1";
        if !o
            .as_object()
            .is_some_and(|obj| !aoqi_automation::daily::is_rejected(obj))
            || !o["$"].is_null()
            || (!ok && (!o["r"].is_null() || matches!(req, BagRequest::Write(_))))
        {
            return self.show_toast("背包回执异常，请在游戏内核对，未自动重试".into());
        }
        let Some(actual) = sequence(o) else {
            return self.show_toast("无法识别普通背包顺序，请在游戏内核对".into());
        };
        match req {
            BagRequest::Save(name) => {
                if actual.is_empty() {
                    return self.show_toast("普通背包为空，未保存".into());
                }
                let msg = self.save_live_bag(name, actual);
                self.show_toast(msg);
            }
            BagRequest::Prepare(ids) => {
                if ids == actual {
                    return self.show_toast("普通背包顺序已一致，无需替换".into());
                }
                if !valid(&ids) || o["ppc"].as_f64().is_some_and(|cap| cap < ids.len() as f64) {
                    return self.show_toast("精灵编号重复、无效或超过背包容量".into());
                }
                if !self.bag_busy()
                    && self.confirm_cost(&format!(
                        "确认更改普通背包？\n当前  {}\n改为  {}\n将影响出战阵容。",
                        encoded(&actual),
                        encoded(&ids)
                    ))
                {
                    self.request_bag(BagRequest::Write(ids));
                }
            }
            BagRequest::Write(ids) if ids == actual => self.request_bag(BagRequest::Verify(ids)),
            BagRequest::Verify(ids) if ids == actual => {
                self.show_toast("普通背包已回读，顺序与目标一致".into())
            }
            _ => self.show_toast("普通背包实际顺序与目标不符，停止操作，请在游戏内核对".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn primary_pack_is_ordered_and_never_inferred_from_formation() {
        assert_eq!(sequence(&json!({"pps":["41#8","77"]})), Some(vec![41, 8]));
        assert_eq!(sequence(&json!({"pps":["","77"]})), Some(vec![]));
        for bad in [
            json!({"pps":["3#3"]}),
            json!({"pps":["0"]}),
            json!({"pps":[]}),
            json!({"pl":[{"id":6}]}),
        ] {
            assert!(sequence(&bad).is_none())
        }
    }
}
