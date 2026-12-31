//! Distinguish a submitted request from server data. Never retry a write on
//! timeout: a missing acknowledgement cannot tell us whether it took effect.
use super::app::ClientRuntime;
use aoqi_protocol::{PacketDirection, XtPacket};
use aoqi_telemetry::unix_millis;
use serde_json::Value;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Feedback {
    pub bag: Option<super::bag::BagRequest>,
    pub ranked: Option<super::ranked::Ranked>,
    pending: Vec<Pending>,
    rare_beasts: aoqi_automation::world::RareBeastMonitor,
    pub lineup_request: Option<super::lineup::LineupRequest>,
    pub evolution_record: Option<aoqi_automation::evolution::ActiveTeam>,
    pub elite: aoqi_automation::elite::EliteWatch,
    pub queue_checks_due: bool,
    pub ride: super::ride::RideSession,
    last_notice: Option<Instant>,
}

struct Pending {
    label: String,
    ext: String,
    cmd: String,
    sent_ms: u64,
    deadline: Instant,
}

fn object(data: &Value) -> Option<&serde_json::Map<String, Value>> {
    data.as_object()
        .or_else(|| data.as_array()?.iter().find_map(Value::as_object))
}

impl Feedback {
    pub fn waiting(&self, ext: &str, cmd: &str) -> bool {
        self.pending.iter().any(|p| p.ext == ext && p.cmd == cmd)
    }

    fn submit(
        &mut self,
        label: &str,
        ext: &str,
        cmd: &str,
        now: Instant,
        send: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.waiting(ext, cmd),
            "同类请求正在等待回包，请勿重复提交"
        );
        anyhow::ensure!(self.pending.len() < 16, "待确认操作过多，请稍候");
        let sent_ms = unix_millis();
        send()?;
        self.pending.push(Pending {
            label: label.into(),
            ext: ext.into(),
            cmd: cmd.into(),
            sent_ms,
            deadline: now + Duration::from_secs(12),
        });
        Ok(())
    }

    fn observe(&mut self, packet: &XtPacket) -> Option<String> {
        if packet.direction != PacketDirection::Inbound {
            return None;
        }
        let data = object(&packet.params)?;
        let i = self.pending.iter().position(|p| {
            p.ext == packet.ext && p.cmd == packet.cmd && packet.timestamp_ms >= p.sent_ms
        })?;
        let pending = self.pending.remove(i);
        let outcome = if aoqi_automation::daily::is_rejected(data) {
            "服务器返回错误，请核对游戏内状态"
        } else if packet.cmd == "2_4_B" {
            if aoqi_automation::daily::hunt_confirmed(data) {
                "收到猎星结果，请在猎星仓核对奖励"
            } else {
                "猎星结果未确认，未重试"
            }
        } else if ["ok", "success"]
            .iter()
            .any(|key| data.get(*key).and_then(Value::as_bool) == Some(true))
        {
            "收到同类操作的成功回包"
        } else {
            "已收到数据，操作结果请以游戏为准"
        };
        Some(format!("{} · {outcome}", pending.label))
    }

    fn expire(&mut self, now: Instant, connected: bool) -> Option<String> {
        let i = self
            .pending
            .iter()
            .position(|p| !connected || now >= p.deadline)?;
        let pending = self.pending.remove(i);
        if pending.ext == "PJXExtension" && pending.cmd == "2_2_10" {
            self.lineup_request = None;
        }
        if pending.ext == "PJXExtension" && matches!(pending.cmd.as_str(), "2_1_10" | "2_1_11") {
            self.bag = None;
        }
        let label = pending.label;
        let why = if connected { "超时" } else { "连接中断" };
        Some(format!("{label} · {why}，结果未知，未自动重试"))
    }

    // Notify locally without persisting chat content or claiming anything.
    fn chat_notice(&mut self, packet: &XtPacket, now: Instant) -> bool {
        if packet.direction != PacketDirection::Inbound
            || !(packet.ext.to_ascii_lowercase().contains("chat")
                || packet.cmd.to_ascii_lowercase().contains("chat"))
        {
            return false;
        }
        let Some(data) = object(&packet.params) else {
            return false;
        };
        let matched = ["text", "content", "message", "msg"].iter().any(|key| {
            data.get(*key)
                .and_then(Value::as_str)
                .is_some_and(|v| v.contains("红包"))
        });
        if !matched
            || self
                .last_notice
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(3))
        {
            return false;
        }
        self.last_notice = Some(now);
        true
    }
}

impl ClientRuntime {
    pub(super) fn run_single_hunt(&mut self, daily: bool) -> anyhow::Result<()> {
        let snapshot = self.hub.status_snapshot();
        anyhow::ensure!(
            self.feedback.ranked.is_none() && (daily || !snapshot.daily.active)
                && !self.feedback.waiting("UserExtension", "2_4_B")
                && self.ui_app.state.record_mode == aoqi_protocol::PacketRecordMode::Idle
                && !snapshot.story.active
                && !matches!(snapshot.queue.state, aoqi_protocol::QueueRunState::Running | aoqi_protocol::QueueRunState::Paused),
            "请先结束其他任务或等待上次猎星回执"
        );
        self.engine.as_ref().filter(|e| e.has_active_socket())
            .ok_or_else(|| anyhow::anyhow!("请先进入游戏"))?.hunt_once(false)?;
        anyhow::ensure!(self.confirm_cost("在游戏中点击一次天之境界，将花费 150 金币。仅猎取一次，不执行连猎。继续吗？"), "已取消单次猎星");
        let engine = self.engine.as_ref().filter(|e| e.has_active_socket())
            .ok_or_else(|| anyhow::anyhow!("服务器未连接"))?;
        let now = Instant::now();
        if daily {
            let timeout = self.hub.arm_daily_reply().ok_or_else(|| anyhow::anyhow!("缺少猎星确认步骤"))?;
            self.daily_event_deadline = Some(now + Duration::from_millis(timeout));
            engine.hunt_once(true)?;
        } else {
            self.feedback.submit("天之境界", "UserExtension", "2_4_B", now, || engine.hunt_once(true))?;
            self.ui_app.state.hunt_status = "已点击天之境界，等待猎星回执".into();
            self.show_toast(self.ui_app.state.hunt_status.clone());
        }
        Ok(())
    }

    pub fn submit_action(&mut self, label: &str, ext: &str, cmd: &str, data: Value) {
        let engine = self.engine.as_ref();
        let result = self.feedback.submit(label, ext, cmd, Instant::now(), || {
            let e = engine
                .filter(|e| e.has_active_socket())
                .ok_or_else(|| anyhow::anyhow!("请先登录并进入服务器"))?;
            e.send_xt(ext, cmd, &data)
        });
        self.show_toast(match result {
            Ok(()) => format!("{label} · 已提交，等待回包"),
            Err(e) => format!("{label} · {e}"),
        });
    }
    pub fn observe_feedback(&mut self, packet: &XtPacket) {
        self.ranked_reply(packet);
        self.advance_elite_watch(Some(packet));
        self.observe_ride(packet);
        if let Some(mut message) = self.feedback.observe(packet) {
            if packet.ext == "PJXExtension" && matches!(packet.cmd.as_str(), "2_1_10" | "2_1_11") {
                if let Some(request) = self.feedback.bag.take() {
                    self.handle_bag_reply(request, packet);
                    return;
                }
            }
            if packet.ext == "PJXExtension" && packet.cmd == "2_1_18" {
                let confirmed = object(&packet.params).is_some_and(|o| {
                    !aoqi_automation::daily::is_rejected(o) && !o.contains_key("$")
                        && o.get("r").is_some_and(|v| v.as_f64() == Some(1.0) || v == "1")
                });
                if confirmed {
                    message = "已收到免费回血成功回执".into();
                } else {
                    message = "免费回血未确认，未尝试付费恢复".into();
                    if self.hub.queue_snapshot().state == aoqi_protocol::QueueRunState::Running {
                        self.hub.suspend_queue(&message);
                    }
                }
            }
            if packet.cmd == "2_2_10" && packet.ext == "PJXExtension" {
                if let Some(request) = self.feedback.lineup_request.take() {
                    message = self.handle_lineup_reply(request, packet);
                    self.mark_tool_window_dirty();
                }
            }
            if message.starts_with("天之境界 ·") {
                self.ui_app.state.hunt_status = message.clone();
                self.mark_tool_window_dirty();
            }
            self.show_toast(message);
        }
        if self.settings.game.rare_reminder {
            if let Some(message) = self.feedback.rare_beasts.observe(packet, &self.settings.game.rare_beast_keywords) {
                self.show_toast(format!("源兽新增 · {message}"));
                self.mark_tool_window_dirty();
            }
        } else {
            self.feedback.rare_beasts = Default::default();
        }
        if self.ui_app.state.red_packet_listening
            && self.feedback.chat_notice(packet, Instant::now())
        {
            self.ui_app.state.red_packet_count =
                self.ui_app.state.red_packet_count.saturating_add(1);
            self.show_toast("聊天消息提到红包，请在游戏内查看".into());
            self.mark_tool_window_dirty();
        }
    }
    pub fn expire_feedback(&mut self, now: Instant, connected: bool) {
        self.tick_ranked(now, connected);
        self.advance_elite_watch(None);
        if !connected {
            self.clear_evolution_record();
            self.feedback.lineup_request = None;
            self.feedback.rare_beasts = Default::default();
        }
        self.expire_ride(now, connected);
        let healing = self.feedback.waiting("PJXExtension", "2_1_18");
        if let Some(message) = self.feedback.expire(now, connected) {
            if healing && !self.feedback.waiting("PJXExtension", "2_1_18")
                && self.hub.queue_snapshot().state == aoqi_protocol::QueueRunState::Running
            {
                self.hub.suspend_queue("免费回血未确认，请检查队伍状态");
            }
            if message.starts_with("天之境界 ·") {
                self.ui_app.state.hunt_status = message.clone();
                self.mark_tool_window_dirty();
            }
            self.show_toast(message);
        }
        if !connected && self.ui_app.state.red_packet_listening {
            self.ui_app.state.red_packet_listening = false;
            self.show_toast("连接已断开，聊天提醒已关闭".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn packet(ext: &str, cmd: &str, params: Value) -> XtPacket {
        XtPacket {
            direction: PacketDirection::Inbound,
            ext: ext.into(),
            cmd: cmd.into(),
            room_id: None,
            params,
            raw_preview: String::new(),
            timestamp_ms: unix_millis(),
        }
    }
    #[test]
    fn responses_require_inbound_and_fresh_data_and_never_retry() {
        let mut tracker = Feedback::default();
        let now = Instant::now();
        assert!(tracker
            .submit("资源", "bag", "get", now, || anyhow::bail!("offline"))
            .is_err());
        tracker
            .submit("资源", "bag", "get", now, || Ok(()))
            .unwrap();
        assert!(tracker
            .submit("资源", "bag", "get", now, || panic!())
            .is_err());
        let mut p = packet("bag", "get", json!({"success":false}));
        p.direction = PacketDirection::Outbound;
        assert!(tracker.observe(&p).is_none());
        p.direction = PacketDirection::Inbound;
        p.timestamp_ms = 0;
        assert!(tracker.observe(&p).is_none());
        p.timestamp_ms = unix_millis();
        assert!(tracker.observe(&p).unwrap().contains("错误"));
        tracker
            .submit("阵容", "team", "set", now, || Ok(()))
            .unwrap();
        assert!(tracker.observe(&packet("team", "get", json!({}))).is_none());
        assert!(tracker
            .expire(now + Duration::from_secs(13), true)
            .unwrap()
            .contains("未知"));
        assert!(tracker
            .observe(&packet("team", "set", json!({"ok":true})))
            .is_none());
    }
    #[test]
    fn chat_notices_are_inbound_only_and_rate_limited() {
        let mut tracker = Feedback::default();
        let now = Instant::now();
        let mut p = packet("ChatExtension", "message", json!({"content":"红包"}));
        p.direction = PacketDirection::Outbound;
        assert!(!tracker.chat_notice(&p, now));
        p.direction = PacketDirection::Inbound;
        assert!(tracker.chat_notice(&p, now));
        assert!(!tracker.chat_notice(&p, now));
        p.ext = "Shop".into();
        assert!(!tracker.chat_notice(&p, now + Duration::from_secs(4)));
    }
}
