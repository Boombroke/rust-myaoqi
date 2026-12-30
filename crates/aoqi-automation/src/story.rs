//! Serial progression of *known* tasks. Never infer success from a socket write.
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use aoqi_protocol::{PacketDirection, StoryRunSnapshot, TaskItem, XtPacket};
use serde_json::Value;

use crate::daily::is_rejected;
use crate::world::{parse_task_item, unwrap_payload_object};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct Pending {
    id: i64,
    state: Option<i64>,
    step: Option<i64>,
    sent_ms: u64,
    deadline: Instant,
    readback_ms: Option<u64>,
}

#[derive(Default)]
pub(crate) struct StoryRun {
    remaining: VecDeque<i64>,
    pending: Option<Pending>,
    expected_step: Option<i64>,
    pub snapshot: StoryRunSnapshot,
}

impl StoryRun {
    pub fn start(&mut self, ids: Vec<i64>, tasks: &[TaskItem]) -> Result<usize, &'static str> {
        if self.snapshot.active {
            return Err("已有剧情在执行，请先停止。");
        }
        let mut seen = HashSet::new();
        let ids: VecDeque<_> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Err("请先勾选可推进的剧情。");
        }
        if !ids.iter().all(|id| current_task(tasks, *id).is_some()) {
            return Err("选中任务状态已变化或无法识别，请刷新后重新选择。");
        }
        self.snapshot = StoryRunSnapshot {
            active: true,
            total: ids.len(),
            confirmed: 0,
            message: "已排队，每项仅推进一步".into(),
            follow_up: None,
        };
        self.remaining = ids;
        self.expected_step = None;
        Ok(self.snapshot.total)
    }

    pub fn stop(&mut self, reason: String) {
        self.snapshot.active = false;
        self.snapshot.follow_up = None;
        self.snapshot.message = reason;
        self.pending = None;
        self.expected_step = None;
        self.remaining.clear();
    }

    pub fn poll(&mut self, now: Instant, sent_ms: u64, tasks: &[TaskItem]) -> Option<i64> {
        if let Some(p) = &self.pending {
            if now >= p.deadline {
                self.stop(format!(
                    "剧情 #{} 等待更新超时，已停止。请刷新核对，未重试。",
                    p.id
                ));
            }
            return None;
        }
        let id = self.remaining.pop_front()?;
        let Some(task) = current_task(tasks, id) else {
            self.stop(format!("剧情 #{id} 状态已变化，已停止。请刷新核对。"));
            return None;
        };
        if self.expected_step.take().is_some_and(|step| task.state != Some(1) || task.cur_step_id != Some(step)) {
            self.stop(format!("剧情 #{id} 的步骤已变化，请刷新后核对。"));
            return None;
        }
        self.pending = Some(Pending {
            id,
            state: task.state,
            step: task.cur_step_id,
            sent_ms,
            deadline: now + REPLY_TIMEOUT,
            readback_ms: None,
        });
        self.snapshot.message = format!("剧情 #{id} 等待服务器更新");
        Some(id)
    }

    /// A 6_2 response can be just an echo. Ask for a fresh task list once,
    /// without resending the write or extending its deadline.
    pub fn request_readback(&mut self, now: Instant, sent_ms: u64) -> bool {
        let Some(p) = self.pending.as_mut() else { return false };
        if p.readback_ms.is_some() || now >= p.deadline
            || p.deadline.saturating_duration_since(now) > Duration::from_secs(6)
        {
            return false;
        }
        p.readback_ms = Some(sent_ms);
        self.snapshot.message = format!("剧情 #{} 等待任务列表复核，未重复提交", p.id);
        true
    }

    pub fn continue_task(&mut self, id: i64, step: i64, tasks: &[TaskItem]) -> Result<(), &'static str> {
        if self.snapshot.follow_up != Some((id, step))
            || !current_task(tasks, id).is_some_and(|t| t.state == Some(1) && t.cur_step_id == Some(step))
        {
            return Err("步骤已变化，请先刷新剧情。");
        }
        self.start(vec![id], tasks)?;
        self.expected_step = Some(step);
        Ok(())
    }

    pub fn observe(&mut self, pkt: &XtPacket) {
        let Some(p) = &self.pending else { return };
        if pkt.direction != PacketDirection::Inbound
            || pkt.ext != "TaskExtension"
            || !matches!(pkt.cmd.as_str(), "6_4" | "6_2" | "6_0")
            || (pkt.cmd == "6_0" && !p.readback_ms.is_some_and(|sent| pkt.timestamp_ms >= sent))
            || pkt.timestamp_ms < p.sent_ms
            || pkt.timestamp_ms >= p.sent_ms.saturating_add(REPLY_TIMEOUT.as_millis() as u64)
        {
            return;
        }
        let Some(obj) = unwrap_payload_object(&pkt.params) else {
            return;
        };
        let is_match = |t: &TaskItem| t.story_id() == Some(p.id);
        let mut updates = ["tasks", "tl", "list", "data"]
            .iter()
            .filter_map(|k| obj.get(*k).and_then(Value::as_array))
            .flatten()
            .chain(obj.get("task").filter(|_| pkt.cmd != "6_0"))
            .filter_map(|row| {
                parse_task_item(row).map(|task| (task, row.as_object().is_some_and(is_rejected)))
            })
            .filter(|(task, _)| is_match(task));
        let update = updates.next().or_else(|| {
                if pkt.cmd == "6_0" { return None; }
                parse_task_item(&Value::Object(obj.clone()))
                    .filter(is_match)
                    .map(|task| (task, false))
            });
        let Some((task, row_rejected)) = update else {
            return;
        };
        let id = p.id;
        if updates.next().is_some() {
            self.stop(format!("剧情 #{id} 收到重复记录，请重新同步。"));
            return;
        }
        if row_rejected || is_rejected(obj) || matches!(task.state, Some(-1 | 4)) {
            self.stop(format!("剧情 #{id} 被拒绝或已放弃，已停止。"));
            return;
        }
        // A 6_2 echo, repeated 6_4, or a missing field isn't a state transition.
        if pkt.cmd == "6_2" {
            return;
        }
        let advanced = matches!(task.state, Some(2 | 3))
            || (p.state == Some(0) && task.state == Some(1))
            || (task.state == p.state
                && matches!((p.step, task.cur_step_id), (Some(a), Some(b)) if b > a));
        if !advanced {
            return;
        }
        self.pending = None;
        self.snapshot.confirmed += 1;
        self.snapshot.active = !self.remaining.is_empty();
        if self.snapshot.total == 1 && task.state == Some(1) {
            self.snapshot.follow_up = task.cur_step_id.filter(|step| *step >= 0).map(|step| (id, step));
        }
        self.snapshot.message = if self.snapshot.active {
            format!("剧情 #{id} 已更新，准备下一项")
        } else {
            "所有选中剧情均已收到进度更新".into()
        };
    }
}

fn current_task(tasks: &[TaskItem], id: i64) -> Option<&TaskItem> {
    let mut matches = tasks.iter().filter(|t| t.story_id() == Some(id));
    let task = matches.next()?;
    (task.can_advance_story() && matches.next().is_none()).then_some(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aoqi_protocol::parse_xt_frame;
    use serde_json::json;

    fn tasks() -> Vec<TaskItem> {
        (1..=3)
            .map(|id| parse_task_item(&json!({"taskId":id, "state":1, "curStepId":2})).unwrap())
            .collect()
    }

    fn reply(cmd: &str, obj: Value) -> XtPacket {
        let frame = format!("%xt%TaskExtension%{cmd}%1%{obj}%");
        parse_xt_frame(&frame, PacketDirection::Inbound, 101).unwrap()
    }

    #[test]
    fn story_requires_distinct_confirmation_for_each_known_task() {
        let now = Instant::now();
        let mut run = StoryRun::default();
        assert!(run.start(vec![0, 55], &tasks()).is_err());
        assert_eq!(run.start(vec![1, 1, 2], &tasks()), Ok(2));
        assert_eq!(run.poll(now, 100, &tasks()), Some(1));
        let obj = json!({"task":{"tid":1,"s":1,"t":3}});
        let mut stale = reply("6_4", obj.clone());
        stale.timestamp_ms = 99;
        run.observe(&stale);
        stale.timestamp_ms = 10_100;
        run.observe(&stale);
        run.observe(&reply("6_2", obj.clone()));
        run.observe(&reply("6_4", json!({"tid":1,"s":1,"t":2})));
        run.observe(&reply("6_4", json!({"tid":2,"s":2})));
        let mut outbound = reply("6_4", obj.clone());
        outbound.direction = PacketDirection::Outbound;
        run.observe(&outbound);
        assert_eq!(run.snapshot.confirmed, 0);
        assert_eq!(run.poll(now, 100, &tasks()), None);
        run.observe(&reply("6_4", obj.clone()));
        assert_eq!(run.poll(now, 101, &tasks()), Some(2));
        run.observe(&reply("6_4", obj));
        assert_eq!(run.snapshot.confirmed, 1);
        run.observe(&reply("6_4", json!({"tl":[{"task_id":2,"s":2}]})));
        assert_eq!(run.snapshot.confirmed, 2);
        assert!(!run.snapshot.active);
    }

    #[test]
    fn readback_is_once_only_and_continuation_is_bound_to_the_observed_step() {
        let mut run = StoryRun::default();
        let mut tasks = tasks();
        let now = Instant::now();
        run.start(vec![1], &tasks).unwrap();
        assert_eq!(run.poll(now, 100, &tasks), Some(1));
        let mut list = reply("6_0", json!({"tl":[{"tid":1, "s":1, "t":3}]}));
        run.observe(&list);
        assert!(!run.request_readback(now + Duration::from_secs(3), 3100));
        assert!(run.request_readback(now + Duration::from_secs(4), 4100));
        assert!(!run.request_readback(now + Duration::from_secs(5), 5100));
        run.observe(&list);
        assert_eq!(run.snapshot.confirmed, 0);
        list.timestamp_ms = 4200;
        run.observe(&list);
        assert_eq!(run.snapshot.follow_up, Some((1, 3)));
        assert_eq!(run.poll(now, 4300, &tasks), None);
        assert!(run.continue_task(1, 3, &tasks).is_err());
        tasks[0].cur_step_id = Some(3);
        assert!(run.continue_task(1, 3, &tasks).is_ok());
        assert!(run.continue_task(1, 3, &tasks).is_err());
        assert_eq!(run.poll(now, 4300, &tasks), Some(1));
        let mut update = reply("6_4", json!({"tid":1,"s":1,"t":4}));
        update.timestamp_ms = 4400;
        run.observe(&update);
        tasks[0].cur_step_id = Some(4);
        run.continue_task(1, 4, &tasks).unwrap();
        tasks[0].cur_step_id = Some(5);
        assert_eq!(run.poll(now, 4500, &tasks), None);
        assert!(!run.snapshot.active);
    }

    #[test]
    fn story_times_out_or_stops_on_rejection_and_never_replays() {
        let now = Instant::now();
        let mut run = StoryRun::default();
        for rejected in [true, false] {
            run.start(vec![1, 2], &tasks()).unwrap();
            assert_eq!(run.poll(now, 100, &tasks()), Some(1));
            if rejected {
                run.observe(&reply("6_2", json!({"tid":1, "ok":false})));
                assert!(!run.snapshot.active);
            }
            assert_eq!(run.poll(now + REPLY_TIMEOUT, 101, &tasks()), None);
            assert_eq!(run.poll(now + REPLY_TIMEOUT, 102, &tasks()), None);
            assert!(!run.snapshot.active);
            assert_eq!(run.snapshot.confirmed, 0);
        }
        run.start(vec![1, 2], &tasks()).unwrap();
        run.poll(now, 100, &tasks());
        run.observe(&reply("6_4", json!({"tasks":[{"tid":1,"s":2,"ok":false}]})));
        assert_eq!(run.snapshot.confirmed, 0);
        assert!(!run.snapshot.active);
    }
}
