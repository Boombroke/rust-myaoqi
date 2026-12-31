//! Daily plans. Only an observed, correlated response advances live execution.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::world::unwrap_payload_object;
use aoqi_protocol::{
    DailyItemId, DailyItemProgress, DailyPresetConfig, DailyRunSnapshot, TaskRunStatus, XtPacket,
};
use aoqi_telemetry::unix_millis;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub fn is_rejected(obj: &Map<String, Value>) -> bool {
    rejected_fields(obj)
        || ["task", "data", "info"]
            .iter()
            .filter_map(|key| obj.get(*key).and_then(Value::as_object))
            .any(rejected_fields)
}

fn rejected_fields(obj: &Map<String, Value>) -> bool {
    ["ok", "success"].iter().any(|key| {
        obj.get(*key).is_some_and(|v| {
            v == false
                || v == 0
                || v.as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("false") || s == "0")
        })
    }) || ["error", "err", "errorCode", "errCode"].iter().any(|key| {
        obj.get(*key).is_some_and(|v| {
            !v.is_null() && v != false && v != 0 && !matches!(v.as_str(), Some("" | "0"))
        })
    }) || obj.get("code").is_some_and(|v| v != 0 && v != "0")
}

/// Sgsv3Model expects the refreshed mask and either a drop or experience.
/// A generic success flag, or the mask on its own, cannot confirm a paid hunt.
pub fn hunt_confirmed(obj: &Map<String, Value>) -> bool {
    let has_result = |key: &str| match obj.get(key) {
        Some(Value::Array(values)) => !values.is_empty(),
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Number(_)) => true,
        _ => false,
    };
    !is_rejected(obj)
        && !has_server_error(obj)
        && obj.get("sgms").is_some_and(Value::is_number)
        && ((has_result("pisa") && has_result("pisan"))
            || obj.get("exp").and_then(Value::as_f64).is_some_and(|exp| exp > 0.0))
}

fn has_server_error(obj: &Map<String, Value>) -> bool {
    std::iter::once(obj)
        .chain(["task", "data", "info"].iter().filter_map(|key| obj.get(*key)?.as_object()))
        .any(|source| source.contains_key("$"))
}

// The league camp has its own attendance flag. General daily sign-in (39_0)
// and the entrance marquee (1015_2_M) are unrelated.
fn league_signed(obj: &Map<String, Value>) -> Option<bool> {
    match obj.get("ihs")? {
        Value::Bool(value) => Some(*value),
        value if value == 1 || value == "1" => Some(true),
        value if value == 0 || value == "0" => Some(false),
        _ => None,
    }
}

/// A read response can carry data without an explicit success flag. For writes
/// keep waiting unless the server has explicitly confirmed the operation.
fn confirmed(cmd: &str, obj: &Map<String, Value>) -> bool {
    let success = ["ok", "success"]
        .iter()
        .any(|k| obj.get(*k).and_then(Value::as_bool) == Some(true));
    match cmd {
        "2_4_B" => hunt_confirmed(obj),
        "1015_1_1" => league_signed(obj).is_some(),
        "1015_1_2" => obj.get("sv").and_then(Value::as_array).is_some_and(|sv| !sv.is_empty()),
        "6_0" => ["tasks", "tl", "list", "data"]
            .iter()
            .any(|k| obj.get(*k).is_some_and(Value::is_array)),
        "62_1" => ["mails", "ml", "list"]
            .iter()
            .any(|k| obj.get(*k).is_some_and(Value::is_array)),
        "1015_2A" | "1015_2B" => obj
            .get("leagueId")
            .and_then(Value::as_i64)
            .is_some_and(|v| v > 0),
        "39_0" => sign_in_confirmed(obj) == Some(true),
        "1008_20170623_dt_0" => ["av", "active", "active_daily_points"]
            .iter()
            .any(|k| obj.get(*k).is_some_and(Value::is_number)),
        "16_24_A" => ["rank", "score", "chances"]
            .iter()
            .any(|k| obj.get(*k).is_some_and(Value::is_number)),
        _ => success,
    }
}

/// A successful query by itself says nothing about whether today was signed.
/// Check the same fields the world snapshot consumes. A negative status wins
/// over another alias that says the opposite.
pub(crate) fn sign_in_confirmed(obj: &Map<String, Value>) -> Option<bool> {
    let mut signed = None;
    for source in std::iter::once(obj)
        .chain(["data", "info"].iter().filter_map(|key| obj.get(*key)?.as_object()))
    {
        if source.get("ret").is_some_and(|v| v != 0 && v != "0") {
            return Some(false);
        }
        for key in ["signed", "signed_today", "signedToday", "isSigned", "isSign", "hasSigned", "todaySign", "signState"] {
            let Some(v) = source.get(key) else { continue };
            if v == false || v == 0 || v == "0" || v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("false")) {
                return Some(false);
            }
            if v == true || v == 1 || v == "1" || v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true")) {
                signed = Some(true);
            }
        }
    }
    signed
}

/// Maximum number of retries per step before marking a daily item `Failed` and
/// advancing safely to the next item.
pub const MAX_DAILY_STEP_RETRIES: u32 = 2;

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Concrete protocol or bridge action emitted by [`DailyEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DailyStepAction {
    SendXt {
        ext: String,
        cmd: String,
        params: Value,
    },
    InvokeBridge {
        command: String,
        args: Value,
    },
    WaitEvent {
        expected_cmd: String,
        timeout_ms: u64,
    },
    DelayMs(u64),
}

impl DailyStepAction {
    /// The native hunt button sends the request through the game itself.
    fn reply_route(&self) -> Option<(&str, &str)> {
        match self {
            Self::SendXt { ext, cmd, .. } => Some((ext, cmd)),
            Self::InvokeBridge { command, .. } if command == "hunt_once" => {
                Some(("UserExtension", "2_4_B"))
            }
            Self::InvokeBridge { command, .. } if command == "league_sign_once" => {
                Some(("LeagueExtension", "1015_1_2"))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct PlannedStep {
    idempotency_key: String,
    action: DailyStepAction,
}

#[derive(Debug, Clone)]
struct PlannedItem {
    item: DailyItemId,
    item_key: String,
    steps: Vec<PlannedStep>,
    progress: DailyItemProgress,
}

#[derive(Debug, Clone)]
struct InFlightStep {
    item_index: usize,
    step_index: usize,
    step_key: String,
    action: DailyStepAction,
}

/// Daily preset state machine for protocol and in-game actions.
#[derive(Debug, Default)]
pub struct DailyEngine {
    active: bool,
    paused: bool,
    run_id: Option<String>,
    plan: Vec<PlannedItem>,
    current_item_index: usize,
    current_step_index: usize,
    current_step_retries: u32,
    in_flight: Option<InFlightStep>,
    sent_at_ms: u64,
    completed_item_keys: HashSet<String>,
    completed_step_keys: HashSet<String>,
}

impl DailyEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    /// Build an ordered, deduplicated, idempotent execution plan for `preset` and
    /// begin running it.
    pub fn start(&mut self, preset: DailyPresetConfig) {
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let run_id = format!("daily-{}-{seq}", unix_millis());

        self.run_id = Some(run_id.clone());
        self.paused = false;
        self.current_item_index = 0;
        self.current_step_index = 0;
        self.current_step_retries = 0;
        self.in_flight = None;
        self.sent_at_ms = 0;
        self.completed_item_keys.clear();
        self.completed_step_keys.clear();

        // Preserve user-configured order while deduplicating repeated items so
        // no daily reward or task can ever be double-claimed in the same run.
        let mut seen = HashSet::new();
        let mut plan = Vec::new();
        for item in &preset.items {
            if !seen.insert(*item) {
                continue;
            }
            let item_key = format!("{run_id}:{}", item.key());
            let raw_actions = build_actions_for_item(*item, &preset);
            let steps: Vec<PlannedStep> = raw_actions
                .into_iter()
                .enumerate()
                .map(|(idx, action)| PlannedStep {
                    idempotency_key: format!("{item_key}:step:{idx}"),
                    action,
                })
                .collect();

            let total_steps = steps.len() as u32;
            let (status, message) = if total_steps == 0 {
                (TaskRunStatus::Skipped, "无可执行步骤，已跳过".to_owned())
            } else {
                (TaskRunStatus::Pending, "等待执行".to_owned())
            };

            plan.push(PlannedItem {
                item: *item,
                item_key,
                steps,
                progress: DailyItemProgress {
                    item: *item,
                    status,
                    done_steps: 0,
                    total_steps,
                    message,
                    attempts: 0,
                },
            });
        }

        self.plan = plan;
        self.active = true;
        self.advance_to_next_runnable();
    }

    /// Pause execution without discarding progress or idempotency state.
    pub fn pause(&mut self) {
        if self.active {
            self.paused = true;
        }
    }

    /// Resume a paused daily run.
    pub fn resume(&mut self) {
        if self.active {
            self.paused = false;
        }
    }

    /// Immediately cancel the active run, marking pending/running items as
    /// `Cancelled` while preserving already completed/failed/skipped items.
    pub fn cancel(&mut self) {
        self.active = false;
        self.paused = false;
        self.in_flight = None;
        self.current_step_retries = 0;

        for planned in &mut self.plan {
            if matches!(
                planned.progress.status,
                TaskRunStatus::Pending | TaskRunStatus::Running
            ) {
                planned.progress.status = TaskRunStatus::Cancelled;
                planned.progress.message = "用户已取消".to_owned();
            }
        }
    }

    /// Emit the next concrete [`DailyStepAction`] if the engine is active, not
    /// paused, and not waiting on an in-flight step.
    pub fn next_action(&mut self) -> Option<(DailyItemId, DailyStepAction)> {
        if !self.active || self.paused || self.in_flight.is_some() {
            return None;
        }

        self.advance_to_next_runnable();
        if !self.active {
            return None;
        }

        let item_idx = self.current_item_index;
        let step_idx = self.current_step_index;

        let planned = self.plan.get_mut(item_idx)?;
        let step = planned.steps.get(step_idx)?;

        planned.progress.status = TaskRunStatus::Running;
        let action_desc = describe_action_zh(&step.action);
        if self.current_step_retries == 0 {
            planned.progress.message = format!(
                "{} ({}/{}): {}",
                planned.item.label_zh(),
                planned.progress.done_steps + 1,
                planned.progress.total_steps,
                action_desc
            );
        } else {
            planned.progress.message = format!(
                "{} 重试第 {}/{} 次 ({}/{}): {}",
                planned.item.label_zh(),
                self.current_step_retries,
                MAX_DAILY_STEP_RETRIES,
                planned.progress.done_steps + 1,
                planned.progress.total_steps,
                action_desc
            );
        }

        let item_id = planned.item;
        let action = step.action.clone();
        self.in_flight = Some(InFlightStep {
            item_index: item_idx,
            step_index: step_idx,
            step_key: step.idempotency_key.clone(),
            action: action.clone(),
        });

        Some((item_id, action))
    }

    /// Arm before handing the request to the VM, so even an immediate reply
    /// cannot fall in the gap between sending and polling the next UI frame.
    pub(crate) fn arm_reply(&mut self, now_ms: u64) -> Option<u64> {
        self.in_flight_action()?.1.reply_route()?;
        self.sent_at_ms = now_ms;
        self.on_action_result(true, "准备发送".into());
        match self.next_action()? {
            (_, DailyStepAction::WaitEvent { timeout_ms, .. }) => Some(timeout_ms),
            _ => None,
        }
    }

    /// A timeout or explicit server error must never cause a replay of a write.
    pub(crate) fn stop_unconfirmed(&mut self, reason: String) {
        let Some(flight) = self.in_flight.take() else {
            return;
        };
        let p = &mut self.plan[flight.item_index].progress;
        p.status = TaskRunStatus::Failed;
        p.message = reason;
        p.attempts = p.attempts.saturating_add(1);
        self.cancel();
        for item in self.plan.iter_mut().skip(flight.item_index + 1) {
            if item.progress.status == TaskRunStatus::Cancelled {
                item.progress.message = "前一项目未确认，已停止后续操作".into();
            }
        }
    }

    pub fn on_packet(&mut self, pkt: &XtPacket) -> bool {
        let Some(ref flight) = self.in_flight else {
            return false;
        };
        let DailyStepAction::WaitEvent {
            expected_cmd,
            timeout_ms,
        } = &flight.action
        else {
            return false;
        };
        let item = &self.plan[flight.item_index];
        let Some((ext, cmd)) = flight
            .step_index
            .checked_sub(1)
            .and_then(|i| item.steps.get(i))
            .and_then(|s| s.action.reply_route())
        else {
            return false;
        };
        if pkt.direction != aoqi_protocol::PacketDirection::Inbound
            || pkt.timestamp_ms < self.sent_at_ms
            || (self.sent_at_ms > 0
                && pkt.timestamp_ms >= self.sent_at_ms.saturating_add(*timeout_ms))
            || pkt.ext != ext
            || expected_cmd.is_empty()
        {
            return false;
        }
        let Some(obj) = unwrap_payload_object(&pkt.params) else {
            return false;
        };
        let unsigned = pkt.cmd == "39_0" && sign_in_confirmed(obj) == Some(false);
        let server_error = matches!(pkt.cmd.as_str(), "2_4_B" | "1015_1_1" | "1015_1_2")
            && has_server_error(obj);
        if (is_rejected(obj) || unsigned || server_error) && (pkt.cmd == cmd || pkt.cmd == *expected_cmd) {
            self.stop_unconfirmed(format!(
                "服务器未确认 {}/{}，已停止，请核对游戏内状态",
                pkt.ext, pkt.cmd
            ));
            return true;
        }
        if pkt.cmd != *expected_cmd || !confirmed(expected_cmd, obj) {
            return false;
        }
        if item.item == DailyItemId::Sign && pkt.cmd == "1015_1_1" {
            let signed = league_signed(obj) == Some(true);
            if flight.step_index == 1 && signed {
                // Finish the query as the last step. No click, call or prize action.
                let planned = &mut self.plan[flight.item_index];
                planned.steps.truncate(2);
                planned.progress.total_steps = 2;
                self.on_action_result(true, "联盟今日已报到，跳过重复操作".into());
                return true;
            }
            if flight.step_index > 1 && !signed {
                self.stop_unconfirmed("联盟报到复查未通过，已停止，未重复点击".into());
                return true;
            }
        }
        let msg = match (item.item, pkt.cmd.as_str()) {
            (DailyItemId::Sign, "1015_1_1") if flight.step_index > 1 => "联盟报到已完成，已复查今日状态".into(),
            (DailyItemId::Hunt, "2_4_B") => "天之境界已猎取一次，详情见资源变动日志".into(),
            _ => format!("{} 收到服务器确认 {}/{}（精确匹配）", item.item.label_zh(), pkt.ext, pkt.cmd),
        };
        self.on_action_result(true, msg);
        true
    }

    /// Record the outcome of the currently in-flight step.
    ///
    /// - On `ok == true`: records the step's idempotency key, advances to the
    ///   next step (or marks the item `Succeeded` and records its item-level
    ///   idempotency key).
    /// - On `ok == false`: stops a paid hunt immediately. For other items,
    ///   retries the failed step up to [`MAX_DAILY_STEP_RETRIES`]
    ///   (2) times; once retries are exhausted, marks the item `Failed` and
    ///   advances safely to the next pending item.
    pub fn on_action_result(&mut self, ok: bool, msg: String) {
        // A failed bridge call may already have consumed coins. Never replay it.
        if !ok && matches!(self.in_flight_action(), Some((DailyItemId::Hunt | DailyItemId::Sign, _))) {
            self.stop_unconfirmed(msg);
            return;
        }
        let Some(flight) = self.in_flight.take() else {
            return;
        };
        if !self.active {
            return;
        }

        let Some(planned) = self.plan.get_mut(flight.item_index) else {
            self.active = false;
            return;
        };

        planned.progress.attempts = planned.progress.attempts.saturating_add(1);

        if ok {
            self.completed_step_keys.insert(flight.step_key);
            self.current_step_retries = 0;
            planned.progress.done_steps = planned.progress.done_steps.saturating_add(1);
            planned.progress.message = if msg.is_empty() {
                "步骤完成".to_owned()
            } else {
                msg
            };

            if flight.step_index + 1 >= planned.steps.len() {
                planned.progress.status = TaskRunStatus::Succeeded;
                if planned.progress.message == "步骤完成" {
                    planned.progress.message = format!("{} 已完成", planned.item.label_zh());
                }
                self.completed_item_keys.insert(planned.item_key.clone());
                self.current_item_index = flight.item_index + 1;
                self.current_step_index = 0;
                self.advance_to_next_runnable();
            } else {
                self.current_step_index = flight.step_index + 1;
                self.advance_to_next_runnable();
            }
        } else {
            self.current_step_retries = self.current_step_retries.saturating_add(1);
            if self.current_step_retries <= MAX_DAILY_STEP_RETRIES {
                planned.progress.status = TaskRunStatus::Running;
                planned.progress.message = format!(
                    "步骤失败，准备重试 ({}/{}): {}",
                    self.current_step_retries, MAX_DAILY_STEP_RETRIES, msg
                );
                // Keep current_item_index and current_step_index unchanged so
                // the next `next_action()` re-emits the same step safely.
            } else {
                planned.progress.status = TaskRunStatus::Failed;
                planned.progress.message = format!(
                    "重试 {} 次后仍失败，已安全跳过: {}",
                    MAX_DAILY_STEP_RETRIES, msg
                );
                self.current_step_retries = 0;
                self.current_item_index = flight.item_index + 1;
                self.current_step_index = 0;
                self.advance_to_next_runnable();
            }
        }
    }

    /// Return the item-level idempotency key for `item` in the current run.
    pub fn idempotency_key_for(&self, item: DailyItemId) -> Option<String> {
        self.run_id
            .as_ref()
            .map(|run_id| format!("{run_id}:{}", item.key()))
    }

    /// Return `true` if `item` has already completed in the current run and is
    /// protected against double-claiming.
    pub fn is_item_completed_in_run(&self, item: DailyItemId) -> bool {
        self.idempotency_key_for(item)
            .map(|k| self.completed_item_keys.contains(&k))
            .unwrap_or(false)
    }

    /// Mark an item as already claimed/completed in the current run so it will
    /// be skipped if not yet executed (idempotency guard).
    pub fn mark_item_already_claimed(&mut self, item: DailyItemId) {
        if let Some(key) = self.idempotency_key_for(item) {
            self.completed_item_keys.insert(key);
        }
        for planned in &mut self.plan {
            if planned.item == item && planned.progress.status == TaskRunStatus::Pending {
                planned.progress.status = TaskRunStatus::Skipped;
                planned.progress.message = "本轮已完成，跳过重复领取".to_owned();
            }
        }
        if self.in_flight.is_none() && self.active {
            self.advance_to_next_runnable();
        }
    }

    /// Produce a UI/IPC-ready [`DailyRunSnapshot`].
    pub fn snapshot(&self) -> DailyRunSnapshot {
        let mut completed = 0u32;
        let mut failed = 0u32;
        let items: Vec<DailyItemProgress> = self
            .plan
            .iter()
            .map(|p| {
                match p.progress.status {
                    TaskRunStatus::Succeeded => completed += 1,
                    TaskRunStatus::Failed => failed += 1,
                    _ => {}
                }
                p.progress.clone()
            })
            .collect();

        DailyRunSnapshot {
            active: self.active,
            paused: self.paused,
            run_id: self.run_id.clone(),
            total: items.len() as u32,
            items,
            completed,
            failed,
        }
    }

    /// Return the action currently awaiting a result/packet, if any.
    pub fn in_flight_action(&self) -> Option<(DailyItemId, &DailyStepAction)> {
        let flight = self.in_flight.as_ref()?;
        let planned = self.plan.get(flight.item_index)?;
        Some((planned.item, &flight.action))
    }

    fn advance_to_next_runnable(&mut self) {
        while self.current_item_index < self.plan.len() {
            let item_key = self.plan[self.current_item_index].item_key.clone();
            let status = self.plan[self.current_item_index].progress.status;

            // Skip items that are already terminal or protected by idempotency key.
            if matches!(
                status,
                TaskRunStatus::Succeeded
                    | TaskRunStatus::Skipped
                    | TaskRunStatus::Failed
                    | TaskRunStatus::Cancelled
            ) {
                self.current_item_index += 1;
                self.current_step_index = 0;
                continue;
            }

            if self.completed_item_keys.contains(&item_key) {
                self.plan[self.current_item_index].progress.status = TaskRunStatus::Skipped;
                self.plan[self.current_item_index].progress.message =
                    "幂等校验命中，跳过重复领取".to_owned();
                self.current_item_index += 1;
                self.current_step_index = 0;
                continue;
            }

            // Skip any steps whose step-level idempotency key is already recorded.
            while self.current_step_index < self.plan[self.current_item_index].steps.len() {
                let step_key = &self.plan[self.current_item_index].steps[self.current_step_index]
                    .idempotency_key;
                if self.completed_step_keys.contains(step_key) {
                    self.current_step_index += 1;
                } else {
                    return;
                }
            }

            // All steps in this item were already satisfied.
            self.plan[self.current_item_index].progress.status = TaskRunStatus::Succeeded;
            self.completed_item_keys.insert(item_key);
            self.current_item_index += 1;
            self.current_step_index = 0;
        }

        // Reached the end of the execution plan.
        self.active = false;
        self.paused = false;
    }
}

fn describe_action_zh(action: &DailyStepAction) -> String {
    match action {
        DailyStepAction::SendXt { ext, cmd, .. } => format!("发送协议 {ext}/{cmd}"),
        DailyStepAction::InvokeBridge { command, .. } if command == "hunt_once" => {
            "等待确认天之境界单次猎取，消耗 150 金币".into()
        }
        DailyStepAction::InvokeBridge { command, .. } if command == "league_sign_once" => {
            "请打开联盟的报到营地，保持报到按钮可见".into()
        }
        DailyStepAction::InvokeBridge { command, .. } => format!("触发桥接 {command}"),
        DailyStepAction::WaitEvent { expected_cmd, .. } => format!("等待回包 {expected_cmd}"),
        DailyStepAction::DelayMs(ms) => format!("冷却等待 {ms}ms"),
    }
}

/// Preserve explicit response events. Require a positive reply for any request
/// that previously fell through directly to a delay, another send or completion.
pub fn build_actions_for_item(
    item: DailyItemId,
    preset: &DailyPresetConfig,
) -> Vec<DailyStepAction> {
    let mut source = plan_actions(item, preset).into_iter().peekable();
    let mut result = Vec::new();
    while let Some(action) = source.next() {
        let extra = match &action {
            DailyStepAction::SendXt { cmd, .. }
                if !matches!(source.peek(), Some(DailyStepAction::WaitEvent { .. })) =>
            {
                let expected = match cmd.as_str() {
                    "1008_20170623_dt_1" => "1008_20170623_dt_3",
                    "62_5" => "62_A",
                    _ => cmd,
                };
                Some(DailyStepAction::WaitEvent {
                    expected_cmd: expected.to_owned(),
                    timeout_ms: 6_000,
                })
            }
            _ => None,
        };
        result.push(action);
        result.extend(extra);
    }
    result
}

fn plan_actions(item: DailyItemId, preset: &DailyPresetConfig) -> Vec<DailyStepAction> {
    let count = preset.count.max(1);
    let ratio = preset.ratio;

    match item {
        // --- 联盟日常 (9 项 · 使用官方 LeagueExtension / LeagueTaskExtension 真实协议) ---
        DailyItemId::Sign => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_1_1".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_1_1".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::InvokeBridge {
                command: "league_sign_once".into(),
                args: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_1_2".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_1_1".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_1_1".to_owned(),
                timeout_ms: 5_000,
            },
        ],
        DailyItemId::Lucky => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2A".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2A".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "GiftBoxExtension".to_owned(),
                cmd: "98_1".to_owned(),
                params: json!({ "count": count }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "98_1".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "GiftBoxExtension".to_owned(),
                cmd: "98_2".to_owned(),
                params: json!({ "count": count }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "98_2".to_owned(),
                timeout_ms: 5_000,
            },
        ],
        DailyItemId::Sweep => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2B".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2B".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "DailyTaskExtension".to_owned(),
                cmd: "67_1".to_owned(),
                params: json!({
                    "classic": preset.classic,
                    "legend": preset.legend,
                }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "67_1".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "DailyTaskExtension".to_owned(),
                cmd: "67_5".to_owned(),
                params: json!({ "claim_all": true }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "67_5".to_owned(),
                timeout_ms: 6_000,
            },
            DailyStepAction::DelayMs(400),
        ],
        DailyItemId::Diamonds => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2A".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2A".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_5_2".to_owned(),
                params: json!({ "item": "diamonds", "count": 5 }),
            },
            DailyStepAction::DelayMs(350),
        ],
        DailyItemId::Beans => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2A".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2A".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_5_2".to_owned(),
                params: json!({ "item": "beans", "count": count }),
            },
            DailyStepAction::DelayMs(350),
        ],
        DailyItemId::Withdraw => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2B".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2B".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_5_3".to_owned(),
                params: json!({ "op": "withdraw_wudi" }),
            },
            DailyStepAction::DelayMs(350),
        ],
        DailyItemId::Donate => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2B".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2B".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "DonateExtension".to_owned(),
                cmd: "1015_5_1".to_owned(),
                params: json!({ "op": "donate_wudi" }),
            },
            DailyStepAction::DelayMs(350),
        ],
        DailyItemId::Fruit => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2B".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2B".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "DonateExtension".to_owned(),
                cmd: "1015_5_1".to_owned(),
                params: json!({ "op": "donate_exp_fruit_10w" }),
            },
            DailyStepAction::DelayMs(350),
        ],
        DailyItemId::Assist => vec![
            DailyStepAction::SendXt {
                ext: "LeagueExtension".to_owned(),
                cmd: "1015_2A".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1015_2A".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "LeagueTaskExtension".to_owned(),
                cmd: "1015_4A".to_owned(),
                params: json!({ "training": preset.training }),
            },
            DailyStepAction::DelayMs(350),
        ],

        // --- 日常资源与福利 (10 项 · 官方真实扩展协议) ---
        DailyItemId::Rewards => vec![
            DailyStepAction::SendXt {
                ext: "TimelinessActExtension".to_owned(),
                cmd: "1008_20170623_dt_0".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "1008_20170623_dt_0".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "TimelinessActExtension".to_owned(),
                cmd: "1008_20170623_dt_1".to_owned(),
                params: json!({ "claim_all": true }),
            },
            DailyStepAction::SendXt {
                ext: "TaskExtension".to_owned(),
                cmd: "6_0".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "6_0".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "MailBoxExtension".to_owned(),
                cmd: "62_1".to_owned(),
                params: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "62_1".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "MailBoxExtension".to_owned(),
                cmd: "62_5".to_owned(),
                params: json!({ "claim_all": true }),
            },
        ],
        DailyItemId::Tree => vec![
            DailyStepAction::SendXt {
                ext: "FarmExtension".to_owned(),
                cmd: "42_1".to_owned(),
                params: json!({ "farm_tier": preset.farm }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "42_1".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "FarmExtension".to_owned(),
                cmd: "42_1g".to_owned(),
                params: json!({ "farm_tier": preset.farm, "ratio": ratio }),
            },
            DailyStepAction::DelayMs(300),
        ],
        DailyItemId::Hunt => vec![
            DailyStepAction::InvokeBridge {
                command: "hunt_once".into(),
                args: json!({}),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "2_4_B".into(),
                timeout_ms: 6_000,
            },
        ],
        DailyItemId::FossilGet => vec![
            DailyStepAction::SendXt {
                ext: "MaterialExtension".to_owned(),
                cmd: "3_4_0".to_owned(),
                params: json!({ "count": count, "mine": preset.mine }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "3_4_0".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "MaterialExtension".to_owned(),
                cmd: "3_4_1".to_owned(),
                params: json!({ "count": count, "mine": preset.mine }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "3_4_1".to_owned(),
                timeout_ms: 6_000,
            },
            DailyStepAction::DelayMs(350),
        ],
        DailyItemId::FossilSell => vec![
            DailyStepAction::SendXt {
                ext: "MaterialExtension".to_owned(),
                cmd: "3_4_0".to_owned(),
                params: json!({ "ratio": ratio }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "3_4_0".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "MaterialExtension".to_owned(),
                cmd: "3_4_2".to_owned(),
                params: json!({ "ratio": ratio }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "3_4_2".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::DelayMs(300),
        ],
        DailyItemId::StarGift => vec![
            DailyStepAction::SendXt {
                ext: "MaterialExtension".to_owned(),
                cmd: "3_11".to_owned(),
                params: json!({ "op": "star_gift_check" }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "3_11".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "GiftBagExtension".to_owned(),
                cmd: "buyStarGift".to_owned(),
                params: json!({ "count": count }),
            },
            DailyStepAction::DelayMs(300),
        ],
        DailyItemId::Beast => vec![
            DailyStepAction::SendXt {
                ext: "RideExtension".to_owned(),
                cmd: "129_0".to_owned(),
                params: json!({
                    "ride": preset.ride,
                    "beast_choice": preset.beast_choice,
                }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "129_0".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "TaskExtension".to_owned(),
                cmd: "6_8".to_owned(),
                params: json!({
                    "beast_choice": preset.beast_choice,
                    "count": count,
                }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "6_8".to_owned(),
                timeout_ms: 6_000,
            },
        ],
        DailyItemId::Wheel => vec![
            DailyStepAction::SendXt {
                ext: "LuckGodExtension".to_owned(),
                cmd: "queryWheel".to_owned(),
                params: json!({ "count": count, "ratio": ratio }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "queryWheel".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "LuckGodExtension".to_owned(),
                cmd: "spinWheel".to_owned(),
                params: json!({ "count": count, "ratio": ratio }),
            },
            DailyStepAction::DelayMs(400),
        ],
        DailyItemId::Treasure => vec![
            DailyStepAction::SendXt {
                ext: "TreasureExtension".to_owned(),
                cmd: "queryTreasure".to_owned(),
                params: json!({ "mine": preset.mine, "ratio": ratio }),
            },
            DailyStepAction::WaitEvent {
                expected_cmd: "queryTreasure".to_owned(),
                timeout_ms: 5_000,
            },
            DailyStepAction::SendXt {
                ext: "TreasureExtension".to_owned(),
                cmd: "exploreTreasure".to_owned(),
                params: json!({ "five_pull": true, "mine": preset.mine }),
            },
            DailyStepAction::DelayMs(400),
        ],
        DailyItemId::Duel => {
            let mut steps = vec![
                DailyStepAction::SendXt {
                    ext: "ArenaExtension".to_owned(),
                    cmd: "16_24_A".to_owned(),
                    params: json!({}),
                },
                DailyStepAction::WaitEvent {
                    expected_cmd: "16_24_A".to_owned(),
                    timeout_ms: 5_000,
                },
            ];
            if preset.arena > 0 {
                steps.push(DailyStepAction::SendXt {
                    ext: "ArenaExtension".to_owned(),
                    cmd: "16_24_V".to_owned(),
                    params: json!({ "challenges": preset.arena }),
                });
                steps.push(DailyStepAction::WaitEvent {
                    expected_cmd: "16_24_V".to_owned(),
                    timeout_ms: 8_000,
                });
            }
            steps.push(DailyStepAction::SendXt {
                ext: "ArenaExtension".to_owned(),
                cmd: "16_24_K".to_owned(),
                params: json!({ "claim_reward": true }),
            });
            steps.push(DailyStepAction::SendXt {
                ext: "RobMedalArenaExtension".to_owned(),
                cmd: "60_1".to_owned(),
                params: json!({ "challenges": preset.arena }),
            });
            steps.push(DailyStepAction::WaitEvent {
                expected_cmd: "60_1".to_owned(),
                timeout_ms: 5_000,
            });
            steps
        }
    }
}
