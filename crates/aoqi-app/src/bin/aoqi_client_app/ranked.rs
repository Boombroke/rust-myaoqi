//! Bounded qualifying runs. Only the info query is sent by the launcher.
//! Matching and readiness use the game's own panels and their validation.
use super::app::ClientRuntime;
use aoqi_protocol::{PacketDirection, PacketRecordMode, QueueRunState, RankedGoal, XtPacket};
use aoqi_telemetry::unix_millis;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Query,
    Reading,
    FindMatch,
    MatchSent,
    Matching,
    FindReady,
    ReadySent,
    Fighting,
    Cooldown,
}
use Phase::*;

#[derive(Debug)]
pub struct Ranked {
    phase: Phase,
    deadline: Instant,
    next: Instant,
    since_ms: u64,
    limit: u8,
    goal: RankedGoal,
    completed: u8,
    initial_count: Option<u32>,
    initial_week: u32,
    pending_draw: bool,
    reports: Vec<(u64, u64)>,
    notice_closed_after: u8,
    closed_result: bool,
    closed_detail: bool,
    info: String,
}

fn data(p: &XtPacket) -> Option<&Value> {
    if p.params.is_object() {
        Some(&p.params)
    } else {
        p.params.as_array()?.iter().find(|v| v.is_object())
    }
}
fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok()).or_else(|| {
        let f = v.as_f64()?;
        (f >= 0. && f.fract() == 0. && f <= 9_007_199_254_740_991.).then_some(f as u64)
    })
}
fn tier(stars: u32, king: bool) -> Option<&'static str> {
    const RANKS: [&str; 10] = [
        "白银3", "白银2", "白银1", "黄金3", "黄金2", "黄金1", "钻石4", "钻石3", "钻石2", "钻石1",
    ];
    match stars {
        0 => None,
        1..=30 => Some(RANKS[((stars - 1) / 3) as usize]),
        _ => Some(if king { "王者" } else { "传说" }),
    }
}
impl Ranked {
    fn new(limit: u8, goal: RankedGoal, now: Instant) -> Self {
        Self {
            phase: Query,
            deadline: now,
            next: now,
            since_ms: unix_millis(),
            limit,
            goal,
            completed: 0,
            initial_count: None,
            initial_week: 0,
            pending_draw: false,
            reports: Vec::new(),
            notice_closed_after: 0,
            closed_result: false,
            closed_detail: false,
            info: String::new(),
        }
    }
    fn enter(&mut self, phase: Phase, now: Instant, seconds: u64) {
        self.phase = phase;
        self.deadline = now + Duration::from_secs(seconds);
        self.next = now;
    }
    fn can_close_result(&self) -> bool {
        self.phase == FindMatch
            && self.completed > 0
            && self.completed < self.limit
            && self.reports.len() == usize::from(self.completed)
    }
    fn progress(&self) -> String {
        let action = match self.phase {
            Query | Reading => "正在复核段位及场次",
            FindMatch if self.can_close_result() => "等待返回排位主面板后匹配下一场",
            FindMatch => "请保持游戏排位主面板可见",
            MatchSent => "等待匹配受理",
            Matching => "匹配中",
            FindReady => "等待准备按钮",
            ReadySent => "等待准备确认",
            Fighting => "等待排位战报",
            Cooldown => "已收到战报，等待播放结束。请关闭战斗提示和奖励弹窗",
        };
        format!(
            "已结算 {}/{} 场 · {} · {action}  {}",
            self.completed,
            self.limit,
            self.goal.label(),
            self.info
        )
    }
    fn observe(&mut self, p: &XtPacket, now: Instant) -> Result<(), &'static str> {
        if p.direction != PacketDirection::Inbound
            || p.timestamp_ms < self.since_ms
            || !p.cmd.starts_with("16_6_")
        {
            return Ok(());
        }
        if !matches!(p.ext.as_str(), "ArenaExtension" | "16" | "" | "xt") {
            return Ok(());
        }
        // A panel refresh can be queued between the confirmation and our first query.
        if self.phase == Query && p.cmd == "16_6_0" {
            return Ok(());
        }
        if now >= self.deadline {
            return Err("回执晚于截止时间，请在游戏内接管");
        }
        let cmd = p.cmd.as_str();
        if matches!(
            cmd,
            "16_6_6" | "16_6_13" | "16_6_14" | "16_6_19" | "16_6_20"
        ) {
            return Err("匹配取消、超时或切换模式");
        }
        if !matches!(cmd, "16_6_0" | "16_6_5" | "16_6_7" | "16_6_11" | "16_6_12") {
            return Ok(());
        }
        let o = data(p).ok_or("排位回包缺少字段")?;
        if aoqi_automation::daily::is_rejected(o.as_object().unwrap())
            || !o["$"].is_null()
            || (!o["r"].is_null() && number(&o["r"]) != Some(1))
        {
            return Err("游戏拒绝了排位请求，请检查游戏提示");
        }
        match (self.phase, cmd) {
            (Reading, "16_6_0") => {
                let field = |key: &str| {
                    number(&o[key])
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or("缺少星数、周活跃或总场次")
                };
                let rank = tier(
                    field("st")?,
                    o["isk"] == true || number(&o["isk"]) == Some(1),
                )
                .ok_or("未定级，请先手动完成定级")?;
                let week = field("wp")?;
                let count = field("tc")?;
                self.info = format!("{rank} · 周活跃 {week}");
                if let Some(old) = self.initial_count {
                    // The official model increments tc for wins/losses only. A draw
                    // must have its own report, equal survivors and the +10 credit.
                    let counted = if self.pending_draw {
                        old == count && self.initial_week.checked_add(10) == Some(week)
                    } else {
                        old.checked_add(1) == Some(count)
                    };
                    if !counted || self.reports.len() != usize::from(self.completed) + 1 {
                        return Err("战报与胜负场次或平局活跃不符，未重试，请检查排位记录");
                    }
                    if self.pending_draw {
                        self.info.push_str(" · 平局");
                    }
                    self.completed += 1;
                    self.pending_draw = false;
                }
                self.initial_count = Some(count);
                self.initial_week = week;
                if self.completed == self.limit {
                    return Ok(());
                }
                self.goal.check(rank, week)?;
                if !o["dinfo"]["p"]["cl"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
                    || o["dinfo"]["p"]["cf"].is_null()
                {
                    return Err("无法确认守阵，请先在游戏内设置");
                }
                self.enter(FindMatch, now, 55);
            }
            (MatchSent, "16_6_5") if number(&o["r"]) == Some(1) => self.enter(Matching, now, 125),
            (Matching, "16_6_11") if o["p"].is_object() && !o["rn"].is_null() => {
                self.enter(FindReady, now, 60);
                self.next = now + Duration::from_secs(2);
            }
            (ReadySent | FindReady, "16_6_7") if number(&o["r"]) == Some(1) => {
                self.enter(Fighting, now, 240)
            }
            (Fighting, "16_6_12") => {
                let rec = &o["rec"];
                let id = (
                    number(&rec["abid"]).ok_or("缺少进攻战报编号")?,
                    number(&rec["dbid"]).ok_or("缺少防守战报编号")?,
                );
                if id == (0, 0) || self.reports.contains(&id) {
                    return Err("战报重复或编号无效");
                }
                self.pending_draw = matches!(
                    (number(&rec["as"]), number(&rec["ds"])),
                    (Some(a), Some(d)) if a == d && a <= 9
                );
                self.reports.push(id);
                self.closed_result = false;
                self.closed_detail = false;
                // The official game starts playback on receipt of the report.
                // Do not poll the server or skip animation while it is playing.
                self.enter(Cooldown, now, 600);
                self.next = now
                    + Duration::from_secs(if self.completed + 1 == self.limit {
                        2
                    } else {
                        21
                    });
            }
            (_, "16_6_0") => (),
            (Cooldown, "16_6_12") => (),
            _ => return Err("排位状态与预期不符，请在游戏内接管"),
        }
        Ok(())
    }
}

impl ClientRuntime {
    fn ranked_busy(&self) -> bool {
        let s = self.hub.status_snapshot();
        s.story.active
            || s.daily.active
            || matches!(
                s.queue.state,
                QueueRunState::Running | QueueRunState::Paused
            )
            || self.queue_in_flight.is_some()
            || self.lineup_write_pending()
            || self.ui_app.state.record_mode != PacketRecordMode::Idle
            || self.ui_app.state.elite_active
            || self.feedback.ride.busy()
            || self.feedback.waiting("PJXExtension", "2_1_18")
    }
    pub(super) fn begin_ranked(&mut self, limit: u8, goal: RankedGoal) {
        if !(1..=goal.max_matches()).contains(&limit) {
            self.show_toast(format!("当前排位模式限 1 至 {} 场", goal.max_matches()));
            return;
        }
        if self.feedback.ranked.is_some() || self.ranked_busy() {
            self.show_toast("请先结束其它自动任务、录制及阵容操作".into());
            return;
        }
        let stop = match goal {
            RankedGoal::MatchesOnly => "仅按场数，周活跃达标后仍会继续。".to_owned(),
            _ => format!("达到{}时提前停止。", goal.label()),
        };
        if !self.confirm_cost(&format!(
            "使用游戏内的守阵和当前出战阵容，最多匹配 {limit} 场并自动准备。{stop}\n续场前自动关闭上场结算和战斗详情。传说、王者或无法核对资料时停止。结果会影响段位和战绩。请保持排位主面板可见，是否继续？"
        )) {
            return;
        }
        let run = Ranked::new(limit, goal, Instant::now());
        self.ui_app.state.rank_goal = RankedGoal::default();
        self.ui_app.state.rank_status = run.progress();
        self.ui_app.state.rank_active = true;
        self.feedback.ranked = Some(run);
        self.mark_tool_window_dirty();
    }
    pub(super) fn end_ranked(&mut self, reason: &str) {
        if let Some(run) = self.feedback.ranked.take() {
            self.ui_app.state.rank_active = false;
            let msg = format!(
                "排位 {}/{} · {reason}  {}",
                run.completed, run.limit, run.info
            );
            self.ui_app.state.rank_status = msg.clone();
            self.show_toast(msg);
            self.mark_tool_window_dirty();
        }
    }
    pub(super) fn ranked_reply(&mut self, p: &XtPacket) {
        let Some(run) = self.feedback.ranked.as_mut() else {
            return;
        };
        let before = run.phase;
        if let Err(reason) = run.observe(p, Instant::now()) {
            self.end_ranked(reason)
        } else if run.completed == run.limit {
            self.end_ranked("已完成指定场次")
        } else if before != run.phase {
            self.ui_app.state.rank_status = run.progress();
            self.mark_tool_window_dirty();
        }
    }
    pub(super) fn tick_ranked(&mut self, now: Instant, connected: bool) {
        let Some(run) = self.feedback.ranked.as_ref() else {
            return;
        };
        if !connected {
            return self.end_ranked("连接断开，已停止");
        }
        if now < run.next {
            return;
        }
        if self.ranked_busy() {
            return self.end_ranked("检测到其他任务，已停止");
        }
        let run = self.feedback.ranked.as_mut().unwrap();
        if run.phase != Query && now >= run.deadline {
            return self.end_ranked("等待超时，未重试，请在游戏内接管");
        }
        let Some(engine) = self.engine.as_ref() else {
            return self.end_ranked("引擎已关闭");
        };
        match run.phase {
            Query | Cooldown => {
                if run.phase == Cooldown && !engine.ranked_playback_finished() {
                    run.next = now + Duration::from_millis(750);
                    return;
                }
                run.since_ms = unix_millis();
                if engine
                    .send_xt("ArenaExtension", "16_6_0", &json!({}))
                    .is_err()
                {
                    return self.end_ranked("无法读取排位资料");
                }
                run.enter(Reading, now, 12);
            }
            FindMatch | FindReady => {
                // Only advance after a fresh report and verified server settlement.
                // Leave the final result visible and never click a generic popup.
                if run.can_close_result() && !run.closed_detail {
                    // A native battle notice may precede the ranked result.
                    // Recheck the hit after the info reply. Only one click
                    // per verified match, and never click on the final one.
                    if !run.closed_result
                        && run.notice_closed_after < run.completed
                        && engine.close_ranked_battle_notice()
                    {
                        run.notice_closed_after = run.completed;
                        run.next = now + Duration::from_millis(900);
                        return;
                    }
                    if !run.closed_result && engine.close_ranked_result(false) {
                        run.closed_result = true;
                        run.next = now + Duration::from_millis(900);
                        return;
                    }
                    if engine.close_ranked_result(true) {
                        run.closed_detail = true;
                        run.next = now + Duration::from_millis(900);
                        return;
                    }
                }
                let ready = run.phase == FindReady;
                let sent = unix_millis();
                if !engine.click_ranked_button(ready) {
                    run.next = now + Duration::from_millis(650);
                    return;
                }
                run.since_ms = sent;
                run.enter(if ready { ReadySent } else { MatchSent }, now, 15);
            }
            _ => {
                run.next = now + Duration::from_millis(300);
                return;
            }
        }
        self.ui_app.state.rank_status = run.progress();
        self.mark_tool_window_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reply(cmd: &str, params: Value) -> XtPacket {
        XtPacket {
            direction: PacketDirection::Inbound,
            ext: "ArenaExtension".into(),
            cmd: cmd.into(),
            room_id: None,
            params,
            raw_preview: String::new(),
            timestamp_ms: u64::MAX,
        }
    }
    fn info(stars: u32, week: u32, count: u32) -> XtPacket {
        reply(
            "16_6_0",
            json!({"st":stars,"wp":week,"tc":count,"dinfo":{"p":{"cl":[{"id":1}],"cf":{}}}}),
        )
    }
    #[test]
    fn ranked_never_uses_missing_stale_wrong_direction_or_blocked_status() {
        let now = Instant::now();
        let mut run = Ranked::new(2, RankedGoal::default(), now);
        run.enter(Reading, now, 12);
        let mut p = info(1, 4, 4);
        p.direction = PacketDirection::Outbound;
        run.observe(&p, now).unwrap();
        p.direction = PacketDirection::Inbound;
        p.timestamp_ms = 0;
        run.observe(&p, now).unwrap();
        assert_eq!(run.phase, Reading);
        for p in [
            info(31, 5, 1),
            info(28, 100, 4),
            info(0, 0, 0),
            reply("16_6_0", json!({"r":1})),
            info(12, 12, 1),
        ] {
            assert!(run.observe(&p, now).is_err());
            assert_eq!(run.phase, Reading);
        }
        assert!(aoqi_protocol::check_ranked_fairplay_guard(Some("王者"), Some(0)).is_err());
    }
    #[test]
    fn ranked_goals_preserve_tier_checks_and_stop_at_weekly_limit() {
        let now = Instant::now();
        assert_eq!(RankedGoal::default(), RankedGoal::Weekly100);
        assert_eq!(RankedGoal::MatchesOnly.max_matches(), 2);
        for goal in [
            RankedGoal::Weekly100,
            RankedGoal::Weekly150,
            RankedGoal::MatchesOnly,
        ] {
            assert!(goal.check("传说", 5).is_err());
            assert!(goal.check("王者", 5).is_err());
            assert!(goal.check("未定级", 5).is_err());
        }
        let mut run = Ranked::new(2, RankedGoal::Weekly150, now);
        run.observe(&info(19, 0, 1), now).unwrap();
        assert_eq!(run.initial_count, None);
        run.enter(Reading, now, 12);
        run.observe(&info(19, 145, 50), now).unwrap();
        assert_eq!(run.phase, FindMatch);
        run.enter(Fighting, now, 240);
        run.observe(&reply("16_6_12", json!({"rec":{"abid":1,"dbid":2}})), now)
            .unwrap();
        run.enter(Reading, now, 12);
        assert!(run.observe(&info(19, 150, 51), now).is_err());
        assert_eq!(run.completed, 1);
        assert_ne!(run.phase, FindMatch);
    }
    #[test]
    fn ranked_counts_only_fresh_unique_settlements_with_one_more_fight() {
        let now = Instant::now();
        let mut run = Ranked::new(2, RankedGoal::MatchesOnly, now);
        run.enter(Reading, now, 12);
        run.observe(&info(19, 145, 50), now).unwrap();
        for i in 0..2 {
            assert_eq!(run.phase, FindMatch);
            assert_eq!(run.can_close_result(), i == 1);
            run.enter(MatchSent, now, 15);
            run.observe(&reply("16_6_5", json!({"r":1})), now).unwrap();
            run.observe(&reply("16_6_11", json!({"p":{},"rn":"opponent"})), now)
                .unwrap();
            assert_eq!(run.phase, FindReady);
            run.enter(ReadySent, now, 15);
            run.observe(&reply("16_6_7", json!({"r":1})), now).unwrap();
            let record = reply("16_6_12", json!({"rec":{"abid":3+i,"dbid":1}}));
            run.observe(&record, now).unwrap();
            run.observe(&record, now).unwrap();
            assert_eq!(run.phase, Cooldown);
            assert!(!run.can_close_result());
            assert_eq!(run.deadline, now + Duration::from_secs(600));
            assert_eq!(run.completed, i as u8);
            run.enter(Reading, now, 12);
            run.observe(&info(20, 150, 51 + i), now).unwrap();
        }
        assert_eq!(run.completed, 2);
        assert!(!run.can_close_result());
        assert_ne!(run.phase, FindMatch);
    }
    #[test]
    fn ranked_draw_requires_report_and_exact_credit_without_counting_a_win_or_loss() {
        let now = Instant::now();
        for (attack, defense, week, tc, expected) in [
            (Some(0), Some(0), 155, 0, true),
            (Some(3), Some(3), 155, 0, true),
            (None, None, 155, 0, false),
            (Some(0), Some(1), 155, 0, false),
            (Some(0), Some(0), 145, 0, false),
            (Some(0), Some(0), 155, 1, false),
        ] {
            let mut run = Ranked::new(2, RankedGoal::MatchesOnly, now);
            run.enter(Reading, now, 12);
            run.observe(&info(19, 145, 0), now).unwrap();
            run.enter(Fighting, now, 240);
            let record = reply("16_6_12", json!({"rec":{
                "abid":1, "dbid":2, "as": attack, "ds": defense
            }}));
            run.observe(&record, now).unwrap();
            run.enter(Reading, now, 12);
            assert_eq!(run.observe(&info(19, week, tc), now).is_ok(), expected);
            assert_eq!(run.can_close_result(), expected);
        }
    }
    #[test]
    fn ranked_stops_on_timeout_refusal_unrelated_and_replayed_battles() {
        let now = Instant::now();
        let mut run = Ranked::new(2, RankedGoal::default(), now);
        run.enter(MatchSent, now, 15);
        assert!(run
            .observe(&reply("16_6_5", json!({"r":5659})), now)
            .is_err());
        assert!(run
            .observe(
                &reply("16_6_5", json!({"r":1})),
                now + Duration::from_secs(16)
            )
            .is_err());
        run.enter(Fighting, now, 240);
        run.reports.extend([(3, 4), (5, 6)]);
        run.observe(&reply("1019_1_0", json!({"winner":1})), now)
            .unwrap();
        assert_eq!(run.phase, Fighting);
        assert!(run
            .observe(&reply("16_6_12", json!({"rec":{"abid":3,"dbid":4}})), now)
            .is_err());
        assert_eq!(run.completed, 0);
    }
}
