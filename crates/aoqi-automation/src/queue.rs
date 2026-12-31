//! Multi-stage grind queue scheduler (`QueueScheduler`) with per-stage failure
//! backoff, `stop_on_win`, 0-FPS headless coordination, completion notification
//! triggers, and crash-safe atomic checkpoint persistence.

use std::fs;
use std::path::{Path, PathBuf};

use aoqi_protocol::{
    BattleSummary, FormationSpec, GrindAction, QueueConfig, QueueRunState, QueueRuntimeSnapshot,
    QueueStage, QueueStopCondition,
};
use aoqi_telemetry::unix_millis;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{atomic_write_json, AutomationError};

/// Default checkpoint filename inside `data_dir`.
pub const QUEUE_CHECKPOINT_FILE_NAME: &str = "queue_checkpoint.json";

/// Schema version embedded in persisted [`QueueCheckpoint`] files.
pub const QUEUE_CHECKPOINT_VERSION: u32 = 1;

/// Actionable step directive emitted by [`QueueScheduler::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDirective {
    pub stage_index: usize,
    pub stage_id: String,
    pub stage_name: String,
    pub action: GrindAction,
    pub target_code: String,
    pub repeat_index: u32,
    pub target_repeat: u32,
    pub formation_name: Option<String>,
    pub cooldown_ms: u64,
    pub request_headless: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_ext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_params: Option<Value>,
}

impl QueueDirective {
    /// A recording or imported stage must never turn a manual resource or
    /// lineup operation into an unattended challenge.
    pub fn requires_manual_action(ext: &str, cmd: &str) -> bool {
        let ext = ext.trim();
        let cmd = cmd.trim();
        ext.eq_ignore_ascii_case("RideExtension") || cmd.starts_with("129_") || cmd == "2_45_0"
            || cmd.starts_with("16_6_") || cmd == "rank_match_start"
            || matches!(cmd, "2_4_B" | "2_4_N" | "2_4_T")
            || matches!(cmd, "1015_1_2" | "1015_1_3" | "1015_1_4" | "1015_2_M")
            // Retired cultivation commands still exist in older recordings.
            || cmd.eq_ignore_ascii_case("cultivation_shop_info")
            || cmd.eq_ignore_ascii_case("cultivation_shop_buy")
            || cmd.starts_with("1008_20260313_es_")
            || matches!(cmd, "ride_charge" | "ride_list" | "buy_clothes" | "2_2_10" | "2_2_11"
                | "2_1_11" | "2_1_12" | "2_1_16" | "2_1_17" | "2_1_18" | "2_1_O" | "2_1_P" | "1022_1" | "star_hunt_start" | "beast_convert" | "beast_hunt_5"
                | "beast_hunt_50")
            || aoqi_protocol::ExchangeShopId::ALL.iter().any(|shop| {
                let (shop_ext, _, buy) = shop.xt_extension_and_query();
                shop_ext == ext && buy == cmd
            })
    }

    /// Resolve this queue directive into a concrete official Aoqi SmartFox Xt
    /// `(ext, cmd, params)` tuple.
    ///
    /// Priority:
    /// 1. Live-recorded `(recorded_ext, recorded_cmd, recorded_params)` from "录制常规/录制重置"
    /// 2. Explicit `"Ext/Cmd"` syntax inside `self.target_code`
    /// 3. Verified official Aoqi extension mapping for [`GrindAction`]
    pub fn resolve_xt_command(&self) -> (String, String, Value) {
        if let (Some(ext), Some(cmd)) = (self.recorded_ext.as_deref(), self.recorded_cmd.as_deref())
        {
            if !ext.trim().is_empty() && !cmd.trim().is_empty() {
                return (
                    ext.trim().to_owned(),
                    cmd.trim().to_owned(),
                    self.recorded_params.clone().unwrap_or_else(|| json!({})),
                );
            }
        }

        let trimmed = self.target_code.trim();
        if let Some((raw_ext, raw_cmd)) = trimmed.split_once('/') {
            let ext = raw_ext.trim();
            let cmd = raw_cmd.trim();
            if !ext.is_empty() && !cmd.is_empty() {
                return (
                    ext.to_owned(),
                    cmd.to_owned(),
                    json!({
                        "stage_id": self.stage_id,
                        "stage_name": self.stage_name,
                        "action": self.action,
                        "target": trimmed,
                        "repeat": self.repeat_index,
                        "target_repeat": self.target_repeat,
                        "formation": self.formation_name,
                        "headless": self.request_headless,
                    }),
                );
            }
        }

        let (ext, cmd, op, extra_preset, extra_fast_retreat) = match self.action {
            GrindAction::Prepare => ("ChallengeExtensionV2", "1024_0", "prepare", false, false),
            GrindAction::Run => ("ChallengeExtensionV2", "1024_1", "challenge", false, false),
            GrindAction::Preset => ("ChallengeExtensionV2", "1024_1", "preset", true, false),
            GrindAction::Suicide => ("ChallengeExtensionV2", "1024_1", "suicide", false, true),
            GrindAction::Reset => ("ChallengeExtensionV2", "1024_0", "reset", false, false),
            GrindAction::Return => ("PJXExtension", "2_0_1", "return_lobby", false, false),
        };

        let mut params = json!({
            "op": op,
            "stage_id": self.stage_id,
            "stage_name": self.stage_name,
            "action": self.action,
            "target": trimmed,
            "repeat": self.repeat_index,
            "target_repeat": self.target_repeat,
            "formation": self.formation_name,
            "headless": self.request_headless,
        });
        if let Some(map) = params.as_object_mut() {
            if extra_preset {
                map.insert("preset".to_owned(), Value::Bool(true));
                map.insert("sweep".to_owned(), Value::Bool(true));
            }
            if extra_fast_retreat {
                map.insert("fast_retreat".to_owned(), Value::Bool(true));
            }
        }

        (ext.to_owned(), cmd.to_owned(), params)
    }
}

/// Evaluates a MyPura 2.0.1 smart stop condition (`刷满次数` / `不限次数` / `胜利即停` /
/// `存活条件` / `特征条件` / `获得物品`) against the live battle result.
pub fn evaluate_stage_stop_condition(
    stage: &QueueStage,
    summary: Option<&BattleSummary>,
    won: bool,
    observed_drops: &[String],
    completed_repeat: u32,
) -> (bool, Option<String>) {
    match stage.effective_stop_condition() {
        QueueStopCondition::RepeatCount => {
            if completed_repeat >= stage.repeat.max(1) {
                (true, Some(format!("刷满 {} 次", completed_repeat)))
            } else {
                (false, None)
            }
        }
        QueueStopCondition::Unlimited => (false, None),
        QueueStopCondition::OnWin => {
            if won {
                (true, Some("胜利即停触发".to_owned()))
            } else {
                (false, None)
            }
        }
        QueueStopCondition::AliveExpr => {
            let expr = stage.condition_expr.trim().to_ascii_lowercase();
            let team = summary.and_then(|s| s.survival_a).filter(|t| t.total > 0);
            if matches!(expr.as_str(), "" | "all_alive" | "全活") {
                if team.is_some_and(|t| t.alive == t.total) {
                    return (true, Some("命中全活存活条件".to_owned()));
                }
            } else if matches!(expr.as_str(), "all_dead" | "全死") {
                if team.is_some_and(|t| t.alive == 0) {
                    return (true, Some("命中全死存活条件".to_owned()));
                }
            } else if let Some(rest) = expr.strip_prefix("rounds<=") {
                if let (Ok(limit), Some(s)) = (rest.trim().parse::<usize>(), summary) {
                    if s.rounds <= limit {
                        return (true, Some(format!("命中存活/回合条件 ({expr})")));
                    }
                }
            }
            (false, None)
        }
        QueueStopCondition::TraitExpr => {
            if let Some(s) = summary {
                if eval_trait_expr(&stage.condition_expr, Some(s)) == Some(true) {
                    return (true, Some(format!("命中特征条件：{}", stage.condition_expr)));
                }
            }
            (false, None)
        }
        QueueStopCondition::OnDropItem => {
            let needle = stage.condition_expr.trim();
            if !needle.is_empty()
                && observed_drops
                    .iter()
                    .any(|d| {
                        d.eq_ignore_ascii_case(needle) || d.rsplit_once(['x', '×']).is_some_and(|(name, qty)| {
                            name.trim().eq_ignore_ascii_case(needle)
                                && qty.trim().parse::<u64>().is_ok_and(|n| n > 0)
                        })
                    })
            {
                return (true, Some(format!("目标库存增加：{needle}")));
            }
            (false, None)
        }
    }
}

// With no summary this is a syntax check. Unknown inputs must never silently
// become "condition not met, send one more challenge".
fn eval_trait_expr(raw: &str, summary: Option<&BattleSummary>) -> Option<bool> {
    let normalized = raw.trim().replace("&&", ",").replace(';', ",");
    let mut matched = true;
    for clause in normalized.split(',') {
        let c = clause.trim().to_ascii_lowercase();
        let number = |prefix| c.strip_prefix(prefix).and_then(|x| x.trim().parse::<u64>().ok());
        matched &= if let Some(v) = number("damage>=") {
            summary.is_none_or(|s| s.total_damage_dealt_a as u64 >= v)
        } else if let Some(v) = number("damage>") {
            summary.is_none_or(|s| s.total_damage_dealt_a as u64 > v)
        } else if let Some(v) = number("crit>=") {
            summary.is_none_or(|s| u64::from(s.crit_hits) >= v)
        } else if let Some(v) = number("block>=") {
            summary.is_none_or(|s| u64::from(s.block_hits) >= v)
        } else if let Some(v) = number("rounds<=") {
            summary.is_none_or(|s| s.rounds as u64 <= v)
        } else if let Some(v) = number("rounds>=") {
            summary.is_none_or(|s| s.rounds as u64 >= v)
        } else if matches!(c.as_str(), "win==1" | "win" | "win==0" | "lose") {
            match summary {
                Some(s) => s.victory_a? == matches!(c.as_str(), "win==1" | "win"),
                None => true,
            }
        } else {
            return None;
        };
    }
    Some(matched)
}

/// PetClient.sendHealPetBatchFree. Never escalate to paid healing.
pub fn build_auto_recovery_xt() -> (String, String, Value) {
    ("PJXExtension".to_owned(), "2_1_18".to_owned(), Value::Null)
}

/// Build an official `UserExtension` Xt command for post-battle full status
/// restore & player state synchronization.
pub fn build_restore_xt() -> (String, String, Value) {
    (
        "UserExtension".to_owned(),
        "restoreStatus".to_owned(),
        json!({
            "op": "post_battle_restore",
            "recover_hp": true,
            "clear_debuffs": true,
            "sync_user": true,
        }),
    )
}

/// Build an official `PJXExtension/2_2_11` (`cmdChangeFormation`) Xt command to
/// apply a [`FormationSpec`] before starting a queue stage or via 一键布阵.
pub fn build_formation_apply_xt(spec: &FormationSpec) -> (String, String, Value) {
    let mut sorted_slots = spec.slots.clone();
    sorted_slots.sort_by_key(|s| s.slot_index);

    let total_power: u64 = sorted_slots.iter().map(|s| u64::from(s.power)).sum();
    let pet_ids: Vec<u32> = sorted_slots.iter().map(|s| s.pet_id).collect();
    let slots_json: Vec<Value> = sorted_slots
        .iter()
        .map(|s| {
            json!({
                "slot_index": s.slot_index,
                "pet_id": s.pet_id,
                "pet_name": s.pet_name,
                "power": s.power,
            })
        })
        .collect();

    (
        "PJXExtension".to_owned(),
        "2_2_11".to_owned(),
        json!({
            "op": "apply_formation",
            "name": spec.name,
            "tag": spec.tag,
            "notes": spec.notes,
            "slot_count": slots_json.len(),
            "total_power": total_power,
            "pet_ids": pet_ids,
            "slots": slots_json,
        }),
    )
}

/// Atomic crash/restart checkpoint saved to `<data_dir>/queue_checkpoint.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueCheckpoint {
    pub version: u32,
    pub config: QueueConfig,
    pub state: QueueRunState,
    pub current_stage_index: usize,
    pub current_repeat: u32,
    pub total_runs: u32,
    pub total_wins: u32,
    pub consecutive_failures: u32,
    pub saved_at_ms: u64,
    pub last_message: String,
    #[serde(default)]
    pub last_battle_id: Option<u64>,
}

/// Multi-stage grind queue scheduler with atomic checkpoint recovery.
#[derive(Debug, Clone)]
pub struct QueueScheduler {
    checkpoint_path: Option<PathBuf>,
    config: QueueConfig,
    state: QueueRunState,
    current_stage_index: usize,
    current_repeat: u32,
    total_runs: u32,
    total_wins: u32,
    consecutive_failures: u32,
    in_flight: bool,
    last_message: String,
    recovered_from_checkpoint: bool,
    inventory_before: Option<(u64, u64)>,
    last_battle_id: Option<u64>,
}

impl Default for QueueScheduler {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl QueueScheduler {
    /// Create a scheduler with an optional checkpoint file path.
    pub fn new(checkpoint_path: Option<PathBuf>) -> Self {
        Self {
            checkpoint_path,
            config: QueueConfig::default(),
            state: QueueRunState::Idle,
            current_stage_index: 0,
            current_repeat: 0,
            total_runs: 0,
            total_wins: 0,
            consecutive_failures: 0,
            in_flight: false,
            last_message: String::new(),
            recovered_from_checkpoint: false,
            inventory_before: None,
            last_battle_id: None,
        }
    }

    /// Create a scheduler persisting checkpoints to `<data_dir>/queue_checkpoint.json`.
    pub fn in_data_dir(data_dir: impl AsRef<Path>) -> Self {
        Self::new(Some(data_dir.as_ref().join(QUEUE_CHECKPOINT_FILE_NAME)))
    }

    /// Create an in-memory scheduler with no disk checkpointing (useful for tests).
    pub fn in_memory() -> Self {
        Self::new(None)
    }

    /// Recover a scheduler from an existing crash/restart checkpoint file on disk,
    /// restoring the exact stage index and remaining repeats and marking
    /// `recovered_from_checkpoint = true`.
    pub fn recover_from_checkpoint(path: &Path) -> Result<Self, AutomationError> {
        if !path.exists() {
            return Err(AutomationError::NotFound(format!(
                "checkpoint file does not exist: {}",
                path.display()
            )));
        }

        let raw = fs::read_to_string(path)?;
        let cleaned = raw.trim_start_matches('\u{feff}').trim();
        let ckpt: QueueCheckpoint = serde_json::from_str(cleaned)
            .map_err(|e| AutomationError::CheckpointCorrupt(format!("invalid JSON: {e}")))?;

        if ckpt.version != QUEUE_CHECKPOINT_VERSION {
            return Err(AutomationError::CheckpointCorrupt(format!(
                "unsupported checkpoint version {} (expected {})",
                ckpt.version, QUEUE_CHECKPOINT_VERSION
            )));
        }

        let mut scheduler = Self {
            checkpoint_path: Some(path.to_path_buf()),
            config: ckpt.config,
            state: ckpt.state,
            current_stage_index: ckpt.current_stage_index,
            current_repeat: ckpt.current_repeat,
            total_runs: ckpt.total_runs,
            total_wins: ckpt.total_wins,
            consecutive_failures: ckpt.consecutive_failures,
            in_flight: false,
            last_message: if ckpt.last_message.is_empty() {
                "已从崩溃检查点恢复刷关进度".to_owned()
            } else {
                ckpt.last_message
            },
            recovered_from_checkpoint: true,
            inventory_before: None,
            last_battle_id: ckpt.last_battle_id,
        };

        // Ensure restored cursor points to a valid runnable stage if still running.
        if scheduler.state == QueueRunState::Running && !scheduler.advance_to_enabled_stage() {
            scheduler.state = QueueRunState::Completed;
            scheduler.last_message = "检查点恢复后队列已完成".to_owned();
        }

        Ok(scheduler)
    }

    pub fn checkpoint_path(&self) -> Option<&Path> {
        self.checkpoint_path.as_deref()
    }

    pub fn config(&self) -> &QueueConfig {
        &self.config
    }

    pub(crate) fn needs_lineup(&self) -> bool {
        self.current_stage().is_some_and(|s| s.formation_name.is_some()
            || (s.action == GrindAction::Suicide && self.config.suicide_pet_id != 0))
    }

    /// Start executing a fresh [`QueueConfig`], persisting an initial checkpoint.
    pub fn start(&mut self, cfg: QueueConfig) {
        self.config = cfg;
        self.inventory_before = None;
        self.last_battle_id = None;
        self.current_stage_index = 0;
        self.current_repeat = 0;
        self.total_runs = 0;
        self.total_wins = 0;
        self.consecutive_failures = 0;
        self.in_flight = false;
        self.recovered_from_checkpoint = false;

        if self.advance_to_enabled_stage() {
            self.state = QueueRunState::Running;
            self.last_message = self
                .current_stage()
                .map(|s| format!("开始执行阶段: {}", s.name))
                .unwrap_or_else(|| "队列已启动".to_owned());
            let _ = self.persist_checkpoint();
        } else {
            self.state = QueueRunState::Completed;
            self.last_message = "无可执行的启用阶段，队列已完成".to_owned();
            let _ = self.clear_checkpoint();
        }
    }

    /// Pause an active queue and persist the checkpoint.
    pub fn pause(&mut self) {
        if self.state == QueueRunState::Running {
            self.state = QueueRunState::Paused;
            self.last_message = if self.in_flight {
                "队列已暂停，等待当前挑战结算".to_owned()
            } else {
                "刷关队列已暂停".to_owned()
            };
            let _ = self.persist_checkpoint();
        }
    }

    /// Resume a paused or anomaly-paused (`Failed`) queue.
    pub fn resume(&mut self) {
        if matches!(self.state, QueueRunState::Paused | QueueRunState::Failed) {
            if self.current_stage().is_some_and(|s| s.effective_stop_condition() != QueueStopCondition::Unlimited
                && self.current_repeat >= s.repeat) {
                self.last_message = "已达次数上限，请停止并核对配置".into();
                return;
            }
            if self.state == QueueRunState::Failed {
                self.consecutive_failures = 0;
            }
            if self.advance_to_enabled_stage() {
                self.state = QueueRunState::Running;
                self.last_message = "刷关队列已恢复".to_owned();
                let _ = self.persist_checkpoint();
            } else {
                self.state = QueueRunState::Completed;
                self.last_message = "所有阶段均已完成".to_owned();
                let _ = self.clear_checkpoint();
            }
        }
    }

    /// Cancel the queue and remove any active checkpoint so it will not be
    /// re-recovered after a clean user cancellation.
    pub fn cancel(&mut self) {
        self.state = QueueRunState::Cancelled;
        self.in_flight = false;
        self.last_message = "刷关队列已取消".to_owned();
        let _ = self.clear_checkpoint();
    }

    /// Reset queue counters & cursor back to stage #1 while preserving configured stages.
    pub fn reset_progress(&mut self) {
        self.current_stage_index = 0;
        self.current_repeat = 0;
        self.total_runs = 0;
        self.total_wins = 0;
        self.consecutive_failures = 0;
        self.in_flight = false;
        self.recovered_from_checkpoint = false;
        self.state = QueueRunState::Idle;
        self.last_message = "刷关进度已重置".to_owned();
        let _ = self.clear_checkpoint();
    }

    /// Emit the next [`QueueDirective`] if the queue is running and idle between
    /// battles, atomically persisting the checkpoint before returning.
    pub fn step(&mut self) -> Option<QueueDirective> {
        let dir = self.prepare_step(|_| None)?;
        self.commit_step(dir, |_| None)
    }

    pub(crate) fn prepare_step(
        &mut self,
        balance: impl FnOnce(&str) -> Option<(u64, u64)>,
    ) -> Option<QueueDirective> {
        if self.state != QueueRunState::Running || self.in_flight {
            return None;
        }

        if !self.advance_to_enabled_stage() {
            self.state = QueueRunState::Completed;
            self.last_message = format!(
                "队列完成：共执行 {} 次，胜利 {} 次",
                self.total_runs, self.total_wins
            );
            let _ = self.clear_checkpoint();
            return None;
        }

        let stage = self.config.stages.get(self.current_stage_index)?.clone();
        self.inventory_before = None;
        let expr = stage.condition_expr.trim();
        let valid = match stage.effective_stop_condition() {
            QueueStopCondition::OnDropItem => {
                self.inventory_before = balance(expr);
                if expr.is_empty() || self.inventory_before.is_none() {
                    self.suspend("目标库存未同步，请先在游戏中查看背包，并核对资源名称");
                    return None;
                }
                true
            }
            QueueStopCondition::AliveExpr => {
                let expr = expr.to_ascii_lowercase();
                matches!(expr.as_str(), "" | "all_alive" | "全活" | "all_dead" | "全死")
                    || expr.strip_prefix("rounds<=").is_some_and(|s| s.trim().parse::<usize>().is_ok())
            }
            QueueStopCondition::TraitExpr => eval_trait_expr(expr, None).is_some(),
            _ => true,
        };
        if !valid {
            self.suspend("停机条件无法识别，请停止并修正表达式");
            return None;
        }
        let backoff_mult = 1u64 << self.consecutive_failures.min(4);
        let effective_cooldown = stage.cooldown_ms.saturating_mul(backoff_mult);

        let directive = QueueDirective {
            stage_index: self.current_stage_index,
            stage_id: stage.id.clone(),
            stage_name: stage.name.clone(),
            action: stage.action,
            target_code: stage.target_code.clone(),
            repeat_index: self.current_repeat,
            target_repeat: stage.repeat,
            formation_name: stage.formation_name.clone(),
            cooldown_ms: effective_cooldown,
            request_headless: self.should_request_headless(),
            recorded_ext: stage.recorded_ext.clone(),
            recorded_cmd: stage.recorded_cmd.clone(),
            recorded_params: stage.recorded_params.clone(),
        };

        let (ext, cmd, _) = directive.resolve_xt_command();
        if QueueDirective::requires_manual_action(&ext, &cmd) {
            self.suspend("该操作不能作为关卡循环执行，请停止并重新录制挑战");
            return None;
        }
        Some(directive)
    }

    // The preflight path must never persist a fictitious in-flight battle while charging.
    pub(crate) fn commit_step(&mut self, directive: QueueDirective,
        ride_balance: impl FnOnce(u32) -> Option<u32>) -> Option<QueueDirective> {
        if self.config.auto_ride_charge {
            let id = self.config.ride_id;
            match ride_balance(id) {
                _ if id == 0 => self.suspend("未指定灵骑，请停止并选择灵骑后重新开始"),
                None => self.suspend(&format!("灵骑 #{id} 次数未核实，请刷新后继续")),
                Some(0) => self.suspend(&format!("灵骑 #{id} 次数已耗尽，请确认充能并刷新后继续")),
                Some(_) => {}
            }
            if self.state != QueueRunState::Running {
                return None;
            }
        }
        self.in_flight = true;
        self.last_message = format!(
            "执行 [{}] 第 {}/{} 次 ({})",
            directive.stage_name,
            self.current_repeat.saturating_add(1),
            directive.target_repeat,
            directive.action.label_zh()
        );
        if self.persist_checkpoint().is_err() {
            self.suspend("断点写入失败，未发送挑战");
            return None;
        }
        Some(directive)
    }

    /// Record the outcome of a completed stage battle/run step (simple boolean path).
    pub fn on_battle_result(&mut self, won: bool) {
        self.on_battle_outcome_inner(None, Some(won), &[]);
    }

    /// Record the outcome of a completed stage battle with full [`BattleSummary`]
    /// and observed drop items so smart MyPura stop conditions (`存活条件` /
    /// `特征条件` / `获得物品` / `不限次数` / `胜利即停`) evaluate accurately.
    pub fn on_battle_summary(&mut self, summary: &BattleSummary, observed_drops: &[String]) {
        self.on_battle_outcome_inner(Some(summary), summary.victory_a, observed_drops);
    }

    pub(crate) fn settle_with_inventory(
        &mut self,
        summary: &BattleSummary,
        balance: impl FnOnce(&str) -> Option<(u64, u64)>,
    ) {
        let paused = self.state == QueueRunState::Paused;
        if !self.in_flight || !(paused || self.state == QueueRunState::Running) {
            return;
        }
        if paused {
            self.state = QueueRunState::Running;
        }
        if summary.battle_id == 0 || summary.total_actions == 0
            || self.last_battle_id == Some(summary.battle_id) {
            self.suspend("战报不完整或重复，无法确认本场结算");
            return;
        }
        self.last_battle_id = Some(summary.battle_id);
        let mut increased = Vec::new();
        if let Some(stage) = self.current_stage() {
            if stage.effective_stop_condition() == QueueStopCondition::OnDropItem {
                let key = stage.condition_expr.trim();
                let change = self.inventory_before.zip(balance(key));
                match change {
                    Some(((start, old), (end, new))) if end > start => {
                        if new > old {
                            increased.push(key.to_owned());
                        }
                    }
                    _ => {
                        self.count_battle(summary.victory_a);
                        self.suspend("未收到目标物品的最新库存，已暂停，请核对背包后再决定是否继续");
                        return;
                    }
                }
            }
        }
        self.on_battle_summary(summary, &increased);
        if paused && self.state == QueueRunState::Running {
            self.pause();
        }
    }

    fn count_battle(&mut self, victory: Option<bool>) {
        self.in_flight = false;
        self.consecutive_failures = 0;
        self.total_runs = self.total_runs.saturating_add(1);
        self.current_repeat = self.current_repeat.saturating_add(1);
        if victory == Some(true) {
            self.total_wins = self.total_wins.saturating_add(1);
        }
    }

    fn on_battle_outcome_inner(
        &mut self,
        summary: Option<&BattleSummary>,
        victory: Option<bool>,
        observed_drops: &[String],
    ) {
        if self.state != QueueRunState::Running || !self.in_flight {
            return;
        }

        let won = victory == Some(true);
        self.count_battle(victory);

        let Some(stage) = self.config.stages.get(self.current_stage_index).cloned() else {
            self.state = QueueRunState::Completed;
            let _ = self.clear_checkpoint();
            return;
        };

        let expr = stage.condition_expr.trim().to_ascii_lowercase();
        let evidence_missing = match stage.effective_stop_condition() {
            QueueStopCondition::AliveExpr if expr.starts_with("rounds<=") => summary.is_none(),
            QueueStopCondition::AliveExpr => summary.and_then(|s| s.survival_a).is_none(),
            QueueStopCondition::OnWin => victory.is_none(),
            QueueStopCondition::TraitExpr => summary.is_none() || eval_trait_expr(&expr, summary).is_none(),
            _ => false,
        };
        if evidence_missing {
            self.suspend("战报缺少停机条件所需的信息，请核对战报");
            return;
        }
        let (stage_done, reason) = evaluate_stage_stop_condition(
            &stage,
            summary,
            won,
            observed_drops,
            self.current_repeat,
        );
        if stage_done {
            self.last_message = format!(
                "阶段 [{}] 完成（{}），进入下一阶段",
                stage.name,
                reason.unwrap_or_else(|| format!("已完成 {} 次", self.current_repeat))
            );
            self.current_stage_index += 1;
            self.current_repeat = 0;
            if !self.advance_to_enabled_stage() {
                self.state = QueueRunState::Completed;
                self.last_message = format!(
                    "队列完成：共执行 {} 次，胜利 {} 次",
                    self.total_runs, self.total_wins
                );
                let _ = self.clear_checkpoint();
                return;
            }
        } else {
            if stage.effective_stop_condition() != QueueStopCondition::Unlimited
                && self.current_repeat >= stage.repeat {
                self.suspend("已达次数上限，未命中停机条件，请停止并核对配置");
                return;
            }
            self.last_message = format!(
                "阶段 [{}] 进度 {}/{} ({})",
                stage.name,
                self.current_repeat,
                stage.repeat,
                match victory { Some(true) => "A 方胜利", Some(false) => "B 方胜利", None => "胜负未知" }
            );
        }

        let _ = self.persist_checkpoint();
    }

    /// Fail closed without retrying a request whose effects are unknown.
    pub fn suspend(&mut self, reason: &str) {
        if self.state != QueueRunState::Running && !(self.state == QueueRunState::Paused && self.in_flight) {
            return;
        }
        self.state = QueueRunState::Failed;
        self.in_flight = false;
        self.last_message = format!("已暂停 · {reason}");
        let _ = self.persist_checkpoint();
    }

    /// Record a step execution failure with per-stage `max_failures` backoff and
    /// anomaly pause once the threshold is reached.
    pub fn on_step_failed(&mut self, reason: impl Into<String>) {
        if self.state != QueueRunState::Running {
            return;
        }

        let reason = reason.into();
        self.in_flight = false;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);

        let max_failures = self
            .current_stage()
            .map(|s| s.max_failures.max(1))
            .unwrap_or(1);

        if self.consecutive_failures >= max_failures {
            self.state = QueueRunState::Failed;
            self.last_message = format!(
                "连续失败 {}/{} 次，异常暂停: {}",
                self.consecutive_failures, max_failures, reason
            );
        } else {
            self.last_message = format!(
                "执行失败 ({}/{})，将退避重试: {}",
                self.consecutive_failures, max_failures, reason
            );
        }

        let _ = self.persist_checkpoint();
    }

    /// Returns `true` when the engine should drop Flash GPU rendering to 0 FPS.
    pub fn should_request_headless(&self) -> bool {
        self.state == QueueRunState::Running && self.config.headless
    }

    /// Returns `true` when a Windows desktop notification should fire (completed or failed).
    pub fn should_notify(&self) -> bool {
        self.config.notify && matches!(self.state, QueueRunState::Completed | QueueRunState::Failed)
    }

    /// Returns `true` when SAPI speech synthesis should announce completion or failure.
    pub fn should_speak(&self) -> bool {
        self.config.speak && matches!(self.state, QueueRunState::Completed | QueueRunState::Failed)
    }

    /// Remaining repeats in the current stage.
    pub fn remaining_repeats_in_stage(&self) -> u32 {
        self.current_stage()
            .map(|s| s.repeat.saturating_sub(self.current_repeat))
            .unwrap_or(0)
    }

    /// Build a serializable [`QueueCheckpoint`] reflecting current progress.
    pub fn checkpoint(&self) -> QueueCheckpoint {
        QueueCheckpoint {
            version: QUEUE_CHECKPOINT_VERSION,
            config: self.config.clone(),
            state: self.state,
            current_stage_index: self.current_stage_index,
            current_repeat: self.current_repeat,
            total_runs: self.total_runs,
            total_wins: self.total_wins,
            consecutive_failures: self.consecutive_failures,
            saved_at_ms: unix_millis(),
            last_message: self.last_message.clone(),
            last_battle_id: self.last_battle_id,
        }
    }

    /// Explicitly persist the current checkpoint atomically (if a checkpoint path is set).
    pub fn persist_checkpoint(&self) -> Result<(), AutomationError> {
        let Some(path) = self.checkpoint_path.as_deref() else {
            return Ok(());
        };
        let ckpt = self.checkpoint();
        atomic_write_json(path, &ckpt)
    }

    /// Remove the checkpoint file from disk if present.
    pub fn clear_checkpoint(&self) -> Result<(), AutomationError> {
        let Some(path) = self.checkpoint_path.as_deref() else {
            return Ok(());
        };
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Produce a UI/IPC-ready [`QueueRuntimeSnapshot`].
    pub fn snapshot(&self) -> QueueRuntimeSnapshot {
        let stage = self.current_stage();
        QueueRuntimeSnapshot {
            state: self.state,
            current_stage_index: self.current_stage_index,
            current_stage_name: stage.map(|s| s.name.clone()),
            current_repeat: self.current_repeat,
            target_repeat: stage.map(|s| s.repeat).unwrap_or(0),
            total_runs: self.total_runs,
            total_wins: self.total_wins,
            consecutive_failures: self.consecutive_failures,
            headless_active: self.should_request_headless(),
            ride_id: self.config.auto_ride_charge.then_some(self.config.ride_id),
            last_message: self.last_message.clone(),
            recovered_from_checkpoint: self.recovered_from_checkpoint,
        }
    }

    fn current_stage(&self) -> Option<&QueueStage> {
        self.config.stages.get(self.current_stage_index)
    }

    fn advance_to_enabled_stage(&mut self) -> bool {
        while let Some(stage) = self.config.stages.get(self.current_stage_index) {
            let unlimited = stage.effective_stop_condition() == QueueStopCondition::Unlimited;
            if stage.enabled && (unlimited || (stage.repeat > 0 && self.current_repeat < stage.repeat)) {
                return true;
            }
            self.current_stage_index += 1;
            self.current_repeat = 0;
        }
        false
    }
}
