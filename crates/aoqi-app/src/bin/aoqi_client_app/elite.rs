//! Session-only authorization. Persisted or imported preferences never arm
//! a write on their own. The underlying machine only accepts observed traffic.
use super::app::ClientRuntime;
use aoqi_automation::elite::Step;
use aoqi_protocol::{PacketRecordMode, QueueRunState, XtPacket};
use aoqi_telemetry::unix_millis;

impl ClientRuntime {
    fn elite_block(&self) -> Option<&'static str> {
        if !self.settings.game.auto_elite {
            return Some("已关闭自动设置精英");
        }
        if !self.engine.as_ref().is_some_and(|e| e.has_active_socket())
            || !self.hub.world_snapshot().player.logged_in
        {
            return Some("未连接游戏，无法监听");
        }
        let status = self.hub.status_snapshot();
        if self.ui_app.state.record_mode != PacketRecordMode::Idle
            || self.feedback.ranked.is_some()
            || self.lineup_write_pending()
            || self.queue_in_flight.is_some()
            || status.queue.state == QueueRunState::Running
            || status.daily.active
            || status.story.active
        {
            return Some("录制、布阵或执行任务时无法监听，请结束后重新开启");
        }
        None
    }

    pub(super) fn toggle_elite_watch(&mut self, start: bool) {
        let step = if !start {
            self.feedback.elite.stop("已停止监听")
        } else if self.feedback.elite.active() {
            return;
        } else if let Some(reason) = self.elite_block() {
            self.feedback.elite.stop(reason)
        } else {
            self.feedback.elite.start(unix_millis())
        };
        self.apply_elite_step(step);
    }

    pub(super) fn advance_elite_watch(&mut self, packet: Option<&XtPacket>) {
        if !self.feedback.elite.active() {
            return;
        }
        let now = unix_millis();
        let step = if let Some(packet) = packet {
            self.feedback.elite.observe(packet, now)
        } else if !self.settings.game.auto_elite
            || self.ui_app.state.record_mode != PacketRecordMode::Idle
            || !self.engine.as_ref().is_some_and(|e| e.has_active_socket())
        {
            // Keep the per-frame check cheap. Recheck full task/login state
            // immediately before each request without cloning it every frame.
            Some(self.feedback.elite.stop("连接或任务状态改变，监听结束"))
        } else {
            self.feedback.elite.expire(now)
        };
        if let Some(step) = step {
            self.apply_elite_step(step);
        }
    }

    fn apply_elite_step(&mut self, mut step: Step) {
        if let Some((cmd, ref params)) = step.send {
            if let Some(reason) = self.elite_block() {
                step = self.feedback.elite.stop(reason);
            } else if self.feedback.waiting("PJXExtension", cmd)
                || !self
                    .engine
                    .as_ref()
                    .is_some_and(|e| e.send_xt("PJXExtension", cmd, params).is_ok())
            {
                step = self
                    .feedback
                    .elite
                    .stop("同类请求未完成或发送失败，监听结束");
            }
        }
        let active = self.feedback.elite.active();
        if active != self.ui_app.state.elite_active {
            if let Some(engine) = self.engine.as_ref() {
                if active {
                    engine.watch_evolution();
                } else {
                    engine.set_record_outbound_xt(false);
                }
            }
        }
        self.ui_app.state.elite_active = active;
        self.ui_app.state.elite_status = step.status.clone();
        self.mark_tool_window_dirty();
        if step.send.is_none() {
            self.show_toast(step.status);
        }
    }
}
