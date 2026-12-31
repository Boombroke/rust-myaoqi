//! Thread-safe unified coordinator (`AutomationHub`) combining the priority
//! command queue, `DailyEngine`, `QueueScheduler`, `WorldStateStore`,
//! `ReplayStore`, and `FormationLibrary`.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use aoqi_config::{AppSettings, RuntimePaths};
use aoqi_protocol::{
    AutomationCommand, AutomationStatusSnapshot, BattleSummary, CommandLogEntry, CommandPriority,
    DailyItemId, DailyPresetConfig, DailyRunSnapshot, FormationSpec, QueueConfig,
    QueueRuntimeSnapshot, StrategyConfig, WorldSnapshot, XtPacket,
};
use aoqi_telemetry::{short_utc_time, LogLevel, Logger};

use crate::battle_analyzer::{
    FormationLibrary, ReplayEntry, ReplayStore, StrategyCriteria, StrategyMatchResult,
    StrategyMatcher,
};
use crate::daily::{DailyEngine, DailyStepAction};
use crate::error::AutomationError;
use crate::queue::{
    build_auto_recovery_xt, build_formation_apply_xt, build_restore_xt, QueueDirective,
    QueueScheduler,
};
use crate::world::{ArenaInfo, SignInInfo, WorldStateStore, WorldUpdateKind};
use serde_json::Value;

/// Maximum number of recent command log entries retained in [`AutomationStatusSnapshot`].
pub const RECENT_COMMAND_CAP: usize = 50;

/// Maximum number of pending commands retained per priority tier to prevent
/// unbounded memory growth during long unattended soak runs.
pub const MAX_PENDING_COMMANDS_PER_TIER: usize = 1024;

/// Thread-safe, cloneable handle to the unified automation coordinator.
#[derive(Clone)]
pub struct AutomationHub {
    inner: Arc<Mutex<HubInner>>,
    logger: Logger,
}

impl std::fmt::Debug for AutomationHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationHub")
            .field("logger", &self.logger)
            .finish()
    }
}

struct HubInner {
    enabled: bool,
    connected: bool,
    bridge_ready: bool,
    socket_connected: bool,
    services_ready: bool,
    busy: bool,
    high_queue: VecDeque<AutomationCommand>,
    normal_queue: VecDeque<AutomationCommand>,
    completed: u32,
    failed: u32,
    current: Option<String>,
    last_command: String,
    last_result: String,
    last_error: Option<String>,
    recent: VecDeque<CommandLogEntry>,
    last_packet_heartbeat_ms: Option<u64>,

    daily: DailyEngine,
    story: crate::story::StoryRun,
    tasks_synced: bool,
    login_daily_checked: bool,
    queue: QueueScheduler,
    world: WorldStateStore,
    replays: ReplayStore,
    formations: FormationLibrary,
    strategy: StrategyConfig,
    strategy_criteria: StrategyCriteria,
}

impl AutomationHub {
    /// Create a disk-backed [`AutomationHub`] anchored to `data_dir` and `replays_dir`.
    ///
    /// Automatically loads existing `formations.json` if present.
    pub fn new(
        data_dir: impl AsRef<Path>,
        replays_dir: impl AsRef<Path>,
        logger: Logger,
    ) -> Self {
        let data_dir = data_dir.as_ref();
        let mut formations = FormationLibrary::in_dir(data_dir);
        if let Err(err) = formations.load() {
            logger.log_src(
                LogLevel::Warn,
                "automation",
                format!("加载阵型库失败，将使用空阵型库: {err}"),
            );
        }

        let inner = HubInner {
            enabled: true,
            connected: false,
            bridge_ready: false,
            socket_connected: false,
            services_ready: false,
            busy: false,
            high_queue: VecDeque::new(),
            normal_queue: VecDeque::new(),
            completed: 0,
            failed: 0,
            current: None,
            last_command: String::new(),
            last_result: String::new(),
            last_error: None,
            recent: VecDeque::with_capacity(RECENT_COMMAND_CAP),
            last_packet_heartbeat_ms: None,
            daily: DailyEngine::new(),
            story: crate::story::StoryRun::default(),
            tasks_synced: false,
            login_daily_checked: false,
            queue: QueueScheduler::in_data_dir(data_dir),
            world: WorldStateStore::new(),
            replays: ReplayStore::new(replays_dir.as_ref()),
            formations,
            strategy: StrategyConfig::default(),
            strategy_criteria: StrategyCriteria::default(),
        };

        Self {
            inner: Arc::new(Mutex::new(inner)),
            logger,
        }
    }

    /// Construct a hub directly from [`RuntimePaths`] discovered by `aoqi-config`.
    pub fn from_runtime_paths(paths: &RuntimePaths, logger: Logger) -> Self {
        Self::new(&paths.data_dir, &paths.replays_dir, logger)
    }

    /// Apply relevant automation settings (`strategy`, etc.) from [`AppSettings`].
    pub fn apply_settings(&self, settings: &AppSettings) {
        if let Ok(mut g) = self.inner.lock() {
            g.strategy = settings.strategy.clone();
        }
    }

    /// Update the high-level automation enabled flag.
    pub fn set_enabled(&self, enabled: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.enabled = enabled;
        }
    }

    /// Update live bridge / socket / service readiness flags reflected in status snapshots.
    pub fn set_connection_state(
        &self,
        connected: bool,
        bridge_ready: bool,
        socket_connected: bool,
        services_ready: bool,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.connected = connected;
            g.bridge_ready = bridge_ready;
            if !socket_connected && g.socket_connected {
                g.world.invalidate_shop(None, aoqi_telemetry::unix_millis());
                g.world.discard_rides(aoqi_telemetry::unix_millis());
                g.world.discard_lineup(aoqi_telemetry::unix_millis());
                g.story.snapshot.follow_up = None;
            }
            g.socket_connected = socket_connected;
            g.services_ready = services_ready;
            if !socket_connected && (g.tasks_synced || g.daily.active() || g.story.snapshot.active) {
                g.tasks_synced = false;
                if g.daily.active() {
                    g.daily.cancel();
                }
                if g.story.snapshot.active {
                    g.story.stop("连接断开，进度未确认。请重新同步。".into());
                }
            }
        }
    }

    /// Record the timestamp (in milliseconds) of the latest observed socket
    /// packet heartbeat for overnight unattended connection-staleness monitoring.
    pub fn record_packet_heartbeat(&self, now_ms: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.last_packet_heartbeat_ms = Some(now_ms);
        }
    }

    /// Return the latest recorded packet heartbeat timestamp, if any.
    pub fn last_packet_heartbeat_ms(&self) -> Option<u64> {
        self.inner.lock().ok()?.last_packet_heartbeat_ms
    }

    /// Clear any recorded packet heartbeat (for example when intentionally disconnecting).
    pub fn reset_packet_heartbeat(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.last_packet_heartbeat_ms = None;
        }
    }

    /// Return `true` when a packet heartbeat baseline exists, `timeout_ms > 0`,
    /// and `now_ms - last_packet_heartbeat_ms >= timeout_ms`.
    pub fn is_connection_stale(&self, now_ms: u64, timeout_ms: u64) -> bool {
        if timeout_ms == 0 {
            return false;
        }
        let Ok(g) = self.inner.lock() else {
            return false;
        };
        let Some(last_ms) = g.last_packet_heartbeat_ms else {
            return false;
        };
        now_ms.saturating_sub(last_ms) >= timeout_ms
    }

    /// Build the free batch recovery request.
    pub fn build_auto_recovery_xt() -> (String, String, Value) {
        build_auto_recovery_xt()
    }

    /// Build an official `UserExtension` post-battle restore Xt tuple.
    pub fn build_restore_xt() -> (String, String, Value) {
        build_restore_xt()
    }

    /// Build an official `UserExtension` formation-switch Xt tuple for `spec`.
    pub fn build_formation_apply_xt(spec: &FormationSpec) -> (String, String, Value) {
        build_formation_apply_xt(spec)
    }

    /// Look up a saved formation by `name` in the hub's formation library and
    /// build its official `UserExtension` formation-switch Xt tuple.
    pub fn resolve_formation_apply_xt(
        &self,
        formation_name: &str,
    ) -> Option<(String, String, Value)> {
        let g = self.inner.lock().ok()?;
        let spec = g.formations.get(formation_name)?;
        aoqi_protocol::validate_lineup(&spec.slots).ok()?;
        Some(build_formation_apply_xt(spec))
    }

    // -------------------------------------------------------------------------
    // Priority Command Queue
    // -------------------------------------------------------------------------

    /// Submit a command to the priority queue (`High` preempts `Normal`, FIFO
    /// within each tier). Returns the new total queued count.
    pub fn submit(&self, cmd: AutomationCommand) -> usize {
        let label = cmd.label.clone();
        let priority = cmd.priority;
        let total = if let Ok(mut g) = self.inner.lock() {
            let queue = match priority {
                CommandPriority::High => &mut g.high_queue,
                CommandPriority::Normal => &mut g.normal_queue,
            };
            while queue.len() >= MAX_PENDING_COMMANDS_PER_TIER {
                queue.pop_front();
            }
            queue.push_back(cmd);
            g.high_queue.len() + g.normal_queue.len()
        } else {
            0
        };
        self.logger.log_src(
            LogLevel::Info,
            "automation",
            format!("命令入队 ({priority:?}): {label} (队列长度={total})"),
        );
        total
    }

    /// Pop the next command to execute (`High` tier first, then `Normal`),
    /// marking the hub as busy with that command.
    pub fn pop_next(&self) -> Option<AutomationCommand> {
        let mut g = self.inner.lock().ok()?;
        let cmd = g
            .high_queue
            .pop_front()
            .or_else(|| g.normal_queue.pop_front())?;
        g.busy = true;
        g.current = Some(cmd.label.clone());
        g.last_command = cmd.label.clone();
        Some(cmd)
    }

    /// Cancel and clear all pending queued commands across both priority tiers.
    /// Returns the number of commands removed.
    pub fn cancel_queued(&self) -> usize {
        let removed = if let Ok(mut g) = self.inner.lock() {
            let n = g.high_queue.len() + g.normal_queue.len();
            g.high_queue.clear();
            g.normal_queue.clear();
            n
        } else {
            0
        };
        if removed > 0 {
            self.logger.log_src(
                LogLevel::Warn,
                "automation",
                format!("已取消排队中的 {removed} 条命令"),
            );
        }
        removed
    }

    /// Record the completion of an executed command, updating counters, recent
    /// command history, and structured logs.
    pub fn record_result(
        &self,
        label: impl Into<String>,
        ok: bool,
        summary: impl Into<String>,
    ) {
        let label = label.into();
        let summary = summary.into();
        let entry = CommandLogEntry {
            time: short_utc_time(),
            label: label.clone(),
            ok,
            summary: summary.clone(),
        };

        if let Ok(mut g) = self.inner.lock() {
            g.busy = false;
            g.current = None;
            g.last_command = label.clone();
            g.last_result = summary.clone();
            if ok {
                g.completed = g.completed.saturating_add(1);
                g.last_error = None;
            } else {
                g.failed = g.failed.saturating_add(1);
                g.last_error = Some(summary.clone());
            }
            while g.recent.len() >= RECENT_COMMAND_CAP {
                g.recent.pop_front();
            }
            g.recent.push_back(entry);
        }

        self.logger.log_src(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "automation",
            format!("命令完成 [{}] ok={}: {}", label, ok, summary),
        );
    }

    // -------------------------------------------------------------------------
    // Daily Preset Engine
    // -------------------------------------------------------------------------

    pub fn start_daily(&self, preset: DailyPresetConfig) {
        let count = preset.items.len();
        if let Ok(mut g) = self.inner.lock() {
            g.daily.start(preset);
        }
        self.logger.log_src(
            LogLevel::Info,
            "daily",
            format!("启动一键日常状态机，共 {count} 项"),
        );
    }

    pub fn pause_daily(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.daily.pause();
        }
    }

    pub fn resume_daily(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.daily.resume();
        }
    }

    pub fn cancel_daily(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.daily.cancel();
        }
        self.logger
            .log_src(LogLevel::Warn, "daily", "一键日常已取消");
    }

    pub fn next_daily_action(&self) -> Option<(DailyItemId, DailyStepAction)> {
        self.inner.lock().ok()?.daily.next_action()
    }

    pub fn on_daily_action_result(&self, ok: bool, msg: impl Into<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.daily.on_action_result(ok, msg.into());
        }
    }

    pub fn daily_snapshot(&self) -> DailyRunSnapshot {
        self.inner
            .lock()
            .map(|g| g.daily.snapshot())
            .unwrap_or_default()
    }

    // -------------------------------------------------------------------------
    // Grind Queue Scheduler & Checkpoint Recovery
    // -------------------------------------------------------------------------

    pub fn start_queue(&self, cfg: QueueConfig) {
        let stages = cfg.stages.len();
        if let Ok(mut g) = self.inner.lock() {
            g.queue.start(cfg);
        }
        self.logger.log_src(
            LogLevel::Info,
            "queue",
            format!("启动刷关队列，共 {stages} 个阶段"),
        );
    }

    pub fn pause_queue(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.queue.pause();
        }
    }

    pub fn resume_queue(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.queue.resume();
        }
    }

    pub fn cancel_queue(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.queue.cancel();
        }
        self.logger
            .log_src(LogLevel::Warn, "queue", "刷关队列已取消");
    }

    pub fn step_queue(&self) -> Option<QueueDirective> {
        self.step_queue_or_refill(None)?.ok()
    }

    /// Err(id) asks the desktop runtime to authorize one material charge. The
    /// scheduler remains idle until a fresh read proves the charge took effect.
    pub fn step_queue_or_refill(&self, authorized: Option<u32>) -> Option<Result<QueueDirective, u32>> {
        let mut g = self.inner.lock().ok()?;
        let HubInner { queue, world, formations, .. } = &mut *g;
        let dir = queue.prepare_step(|key| world.inventory_sample(key))?;
        if queue.needs_lineup() {
            let Some(live) = world.recent_lineup(aoqi_telemetry::unix_millis()) else {
                queue.suspend("当前阵容未核实，请检查连接后继续");
                return None;
            };
            if let Some(name) = &dir.formation_name {
                let matches = formations.get(name).is_some_and(|saved| {
                    aoqi_protocol::validate_lineup(&saved.slots).is_ok()
                        && saved.slots.len() == live.slots.len()
                        && saved.slots.iter().all(|slot| live.slots.iter().any(|actual|
                            slot.slot_index == actual.slot_index && slot.pet_id == actual.pet_id))
                });
                if !matches {
                    queue.suspend("当前阵容与所选配置不符，请先完成布阵再继续");
                    return None;
                }
            }
            let pet = queue.config().suicide_pet_id;
            if dir.action == aoqi_protocol::GrindAction::Suicide && pet != 0
                && (live.slots.len() != 1 || live.slots[0].pet_id != pet) {
                queue.suspend("当前上阵精灵与指定的单宠不符，请核对阵容");
                return None;
            }
        }
        let cfg = queue.config();
        let id = cfg.ride_id;
        let now = aoqi_telemetry::unix_millis();
        if cfg.auto_ride_charge && cfg.ride_refill_limit > 0 && id != 0 && authorized == Some(id)
            && world.ride_balance(id, now) == Some(0) {
            let (ext, cmd, _) = dir.resolve_xt_command();
            if (dir.target_code.trim().is_empty() && dir.recorded_cmd.is_none())
                || (ext == "ArenaExtension" && cmd == "16_24_A") {
                queue.suspend("缺少有效挑战目标，未充能");
                return None;
            }
            return Some(Err(id));
        }
        queue.commit_step(dir, |ride| world.ride_balance(ride, now)).map(Ok)
    }

    pub fn queue_needs_lineup(&self) -> bool {
        self.inner.lock().is_ok_and(|g| g.queue.needs_lineup())
    }

    pub fn discard_lineup(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.world.discard_lineup(aoqi_telemetry::unix_millis());
        }
    }

    pub fn queue_ride_target(&self) -> Option<u32> {
        let g = self.inner.lock().ok()?;
        let cfg = g.queue.config();
        (cfg.auto_ride_charge && cfg.ride_id != 0).then_some(cfg.ride_id)
    }

    pub fn discard_rides(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.world.discard_rides(aoqi_telemetry::unix_millis());
        }
    }

    pub fn set_ride_recipes(&self, recipes: Arc<std::collections::BTreeMap<u32, aoqi_protocol::ride::Recipe>>) {
        if let Ok(mut g) = self.inner.lock() {
            g.world.set_ride_recipes(recipes);
        }
    }

    pub fn consume_ride_order(&self, order: &aoqi_protocol::ride::Order) -> bool {
        self.inner.lock().is_ok_and(|mut g| {
            g.world.consume_ride_order(order, aoqi_telemetry::unix_millis())
        })
    }

    pub fn on_queue_battle_result(&self, won: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.queue.on_battle_result(won);
        }
    }

    pub fn settle_queue_battle(&self, summary: &BattleSummary) {
        if let Ok(mut g) = self.inner.lock() {
            let HubInner { queue, world, .. } = &mut *g;
            queue.settle_with_inventory(summary, |key| world.inventory_sample(key));
        }
    }

    pub fn suspend_queue(&self, reason: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.queue.suspend(reason);
        }
    }

    pub fn reset_queue_progress(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.queue.reset_progress();
        }
    }

    pub fn live_formation(&self) -> Option<FormationSpec> {
        self.inner.lock().ok()?.world.live_formation().cloned()
    }

    pub fn on_queue_step_failed(&self, reason: impl Into<String>) {
        let reason = reason.into();
        if let Ok(mut g) = self.inner.lock() {
            g.queue.on_step_failed(reason.clone());
        }
        self.logger.log_src(
            LogLevel::Warn,
            "queue",
            format!("刷关步骤失败: {reason}"),
        );
    }

    pub fn should_request_headless(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.queue.should_request_headless())
            .unwrap_or(false)
    }

    pub fn should_notify_queue(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.queue.should_notify())
            .unwrap_or(false)
    }

    pub fn should_speak_queue(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.queue.should_speak())
            .unwrap_or(false)
    }

    /// Attempt to recover the queue scheduler from its persisted checkpoint file
    /// (or an explicit path). Returns `Ok(true)` if a checkpoint was recovered,
    /// `Ok(false)` if no checkpoint file exists.
    pub fn recover_queue_checkpoint(
        &self,
        explicit_path: Option<&Path>,
    ) -> Result<bool, AutomationError> {
        let target = {
            let g = self
                .inner
                .lock()
                .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
            explicit_path
                .map(Path::to_path_buf)
                .or_else(|| g.queue.checkpoint_path().map(Path::to_path_buf))
        };

        let Some(path) = target else {
            return Ok(false);
        };
        if !path.exists() {
            return Ok(false);
        }

        let recovered = QueueScheduler::recover_from_checkpoint(&path)?;
        if let Ok(mut g) = self.inner.lock() {
            g.queue = recovered;
        }
        self.logger.log_src(
            LogLevel::Info,
            "queue",
            format!("已从检查点恢复刷关队列: {}", path.display()),
        );
        Ok(true)
    }

    pub fn queue_snapshot(&self) -> QueueRuntimeSnapshot {
        self.inner
            .lock()
            .map(|g| g.queue.snapshot())
            .unwrap_or_default()
    }

    // -------------------------------------------------------------------------
    // World State, Packet Observation & Replay/Strategy/Formations
    // -------------------------------------------------------------------------

    /// Feed an observed [`XtPacket`] into `WorldStateStore` and `DailyEngine`,
    /// and auto-save matched `1019_1_0` battle replays when enabled.
    pub fn observe_packet(&self, pkt: &XtPacket) -> WorldUpdateKind {
        if pkt.direction != aoqi_protocol::PacketDirection::Inbound {
            return WorldUpdateKind::Ignored;
        }
        let mut auto_save_event: Option<(u64, PathBuf)> = None;

        let kind = {
            let Ok(mut g) = self.inner.lock() else {
                return WorldUpdateKind::Ignored;
            };
            g.story.observe(pkt);
            let _ = g.daily.on_packet(pkt);
            if pkt.ext == "TaskExtension" && crate::world::unwrap_payload_object(&pkt.params)
                .is_some_and(crate::daily::is_rejected)
            {
                return WorldUpdateKind::Ignored;
            }
            let kind = g.world.observe_packet(pkt);
            if pkt.ext == "TaskExtension" && pkt.cmd == "6_0" && kind == WorldUpdateKind::Tasks
                && crate::world::unwrap_payload_object(&pkt.params).is_some_and(|obj| {
                    ["tasks", "tl", "list", "data"].iter().any(|k| obj.get(*k).is_some_and(Value::is_array))
                })
            {
                g.tasks_synced = !g.world.tasks().is_empty();
                if !g.tasks_synced {
                    if g.story.snapshot.active {
                        g.story.stop("任务列表已失效，请重新同步。".into());
                    }
                    if g.daily.active() {
                        g.daily.cancel();
                    }
                }
            }
            if pkt.timestamp_ms > 0 {
                g.last_packet_heartbeat_ms = Some(
                    g.last_packet_heartbeat_ms
                        .map_or(pkt.timestamp_ms, |prev| prev.max(pkt.timestamp_ms)),
                );
            }
            if kind == WorldUpdateKind::Battle {
                if let Some(summary) = g.world.snapshot().last_battle {
                    let matcher = StrategyMatcher::new(g.strategy.clone())
                        .with_criteria(g.strategy_criteria.clone());
                    if matcher.should_save(&summary) {
                        if let Ok(raw_json) = serde_json::to_string(&pkt.params) {
                            if let Ok(saved) = g.replays.save_replay(summary.battle_id, &raw_json) {
                                auto_save_event = Some((summary.battle_id, saved));
                            }
                        }
                    }
                }
            }
            kind
        };

        if let Some((battle_id, path)) = auto_save_event {
            self.logger.log_src(
                LogLevel::Info,
                "battle",
                format!("命中策略规则，已自动保存战报 {battle_id} -> {}", path.display()),
            );
        }

        kind
    }

    pub fn set_strategy(&self, strategy: StrategyConfig, criteria: StrategyCriteria) {
        if let Ok(mut g) = self.inner.lock() {
            g.strategy = strategy;
            g.strategy_criteria = criteria;
        }
    }

    pub fn evaluate_strategy(&self, summary: &BattleSummary) -> StrategyMatchResult {
        if let Ok(g) = self.inner.lock() {
            StrategyMatcher::new(g.strategy.clone())
                .with_criteria(g.strategy_criteria.clone())
                .evaluate(summary)
        } else {
            StrategyMatchResult {
                matched: false,
                should_save_replay: false,
                reasons: vec!["hub mutex poisoned".to_owned()],
            }
        }
    }

    pub fn save_replay(&self, battle_id: u64, raw_json: &str) -> Result<PathBuf, AutomationError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        g.replays.save_replay(battle_id, raw_json)
    }

    pub fn list_replays(&self) -> Result<Vec<ReplayEntry>, AutomationError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        g.replays.list_replays()
    }

    pub fn clear_material_changes(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.world.clear_material_changes();
        }
    }

    pub fn export_material_changes_csv(&self) -> String {
        self.inner
            .lock()
            .map(|g| g.world.export_material_changes_csv())
            .unwrap_or_else(|_| "\u{feff}时间,资源名称,变动数量,当前持有\n".to_owned())
    }

    pub fn set_cultivation_results(
        &self,
        entries: Vec<aoqi_protocol::CultivationCheckEntry>,
    ) {
        if let Ok(mut g) = self.inner.lock() {
            g.world.set_cultivation_results(entries);
        }
    }

    pub fn clear_saved_replays(&self) -> Result<usize, AutomationError> {
        let entries = self.list_replays()?;
        let mut removed = 0usize;
        for entry in entries {
            if std::fs::remove_file(&entry.path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn load_replay_summary(&self, path: &Path) -> Result<BattleSummary, AutomationError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        g.replays.load_and_summarize(path)
    }

    pub fn import_replay_file(
        &self,
        src_path: &Path,
    ) -> Result<(PathBuf, BattleSummary), AutomationError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        g.replays.import_file(src_path)
    }

    pub fn list_formations(&self) -> Vec<FormationSpec> {
        self.inner
            .lock()
            .map(|g| g.formations.list().to_vec())
            .unwrap_or_default()
    }

    pub fn add_formation(&self, spec: FormationSpec) -> Result<bool, AutomationError> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        let mut next = g.formations.clone();
        let inserted = next.add(spec);
        next.save()?;
        g.formations = next;
        Ok(inserted)
    }

    pub fn remove_formation(&self, name: &str) -> Result<Option<FormationSpec>, AutomationError> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        let mut next = g.formations.clone();
        let removed = next.remove(name);
        if removed.is_some() {
            next.save()?;
            g.formations = next;
        }
        Ok(removed)
    }

    pub fn import_formations_json(&self, raw_json: &str) -> Result<usize, AutomationError> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        let mut next = g.formations.clone();
        let count = next.import_json(raw_json)?;
        next.save()?;
        g.formations = next;
        Ok(count)
    }

    pub fn export_formations_json(&self) -> Result<String, AutomationError> {
        let g = self
            .inner
            .lock()
            .map_err(|_| AutomationError::StateConflict("hub mutex poisoned".to_owned()))?;
        g.formations.export_json()
    }

    // -------------------------------------------------------------------------
    // Unified Read-Only Snapshots
    // -------------------------------------------------------------------------

    /// Produce a complete [`AutomationStatusSnapshot`] for the UI / CLI / IPC layer.
    pub fn status_snapshot(&self) -> AutomationStatusSnapshot {
        let Ok(g) = self.inner.lock() else {
            return AutomationStatusSnapshot::default();
        };
        AutomationStatusSnapshot {
            enabled: g.enabled,
            connected: g.connected,
            bridge_ready: g.bridge_ready,
            socket_connected: g.socket_connected,
            services_ready: g.services_ready,
            busy: g.busy,
            queued: g.high_queue.len() + g.normal_queue.len(),
            completed: g.completed,
            failed: g.failed,
            current: g.current.clone(),
            last_command: g.last_command.clone(),
            last_result: g.last_result.clone(),
            last_error: g.last_error.clone(),
            recent: g.recent.iter().cloned().collect(),
            daily: g.daily.snapshot(),
            story: g.story.snapshot.clone(),
            queue: g.queue.snapshot(),
        }
    }

    /// Consume the quote only while the current server is connected.
    pub fn take_shop_offer(&self, item: &aoqi_protocol::ShopCatalogItem, count:u32, now:u64) -> bool {
        self.inner.lock().is_ok_and(|mut g| g.socket_connected && g.world.take_shop_offer(item,count,now))
    }

    /// Produce the current read-only [`WorldSnapshot`].
    pub fn world_snapshot(&self) -> WorldSnapshot {
        self.inner
            .lock()
            .map(|g| g.world.snapshot())
            .unwrap_or_default()
    }

    /// Produce the latest parsed [`ArenaInfo`], if observed.
    pub fn arena_info(&self) -> Option<ArenaInfo> {
        self.inner.lock().ok()?.world.arena_info().cloned()
    }

    /// Produce the latest parsed [`SignInInfo`], if observed.
    pub fn sign_in_info(&self) -> Option<SignInInfo> {
        self.inner.lock().ok()?.world.sign_in_info().cloned()
    }
}

impl AutomationHub {
    pub fn start_story(&self, ids: Vec<i64>) -> Result<usize, &'static str> {
        self.start_story_checked(ids, None)
    }

    pub fn continue_story(&self, task_id: i64, step: i64) -> Result<usize, &'static str> {
        self.start_story_checked(vec![task_id], Some((task_id, step)))
    }

    fn start_story_checked(&self, ids: Vec<i64>, follow_up: Option<(i64, i64)>) -> Result<usize, &'static str> {
        let mut guard = self.inner.lock().map_err(|_| "无法读取任务进度")?;
        let g = &mut *guard;
        if !g.socket_connected || !g.tasks_synced {
            return Err("请先进入服务器并刷新剧情列表。");
        }
        if !g.enabled {
            return Err("自动执行已停用。");
        }
        if g.daily.active() {
            return Err("日常进行中，请先停止或等待结束。");
        }
        if g.queue_is_busy() {
            return Err("刷关尚未结束，请先停止队列。");
        }
        if let Some((id, step)) = follow_up {
            g.story.continue_task(id, step, g.world.tasks())?;
            Ok(1)
        } else {
            g.story.start(ids, g.world.tasks())
        }
    }

    pub fn stop_story(&self, reason: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.story.stop(reason);
        }
    }

    pub fn next_story_step(&self, now: std::time::Instant) -> Option<i64> {
        let mut guard = self.inner.lock().ok()?;
        let g = &mut *guard;
        if !g.socket_connected || !g.tasks_synced || !g.story.snapshot.active {
            return None;
        }
        g.story.poll(now, aoqi_telemetry::unix_millis(), g.world.tasks())
    }

    pub fn request_story_readback(&self, now: std::time::Instant) -> bool {
        let Ok(mut g) = self.inner.lock() else { return false };
        g.socket_connected && g.tasks_synced && g.story.snapshot.active
            && g.story.request_readback(now, aoqi_telemetry::unix_millis())
    }

    pub fn invalidate_shop(&self, shop: aoqi_protocol::ExchangeShopId) {
        if let Ok(mut g) = self.inner.lock() {
            g.world.invalidate_shop(Some(shop), aoqi_telemetry::unix_millis());
        }
    }

    /// Only allow the opt-in free sign-in after the first inbound task list.
    /// Reconnecting or refreshing the list cannot re-run an unattended job.
    pub fn auto_daily_on_login(&self, preset: &DailyPresetConfig) -> bool {
        let Ok(mut g) = self.inner.lock() else { return false };
        if !g.socket_connected || !g.tasks_synced || g.login_daily_checked {
            return false;
        }
        g.login_daily_checked = true;
        if !preset.auto_run_on_login || !preset.items.contains(&DailyItemId::Sign)
            || !g.enabled || g.daily.active() || g.story.snapshot.active
            || g.queue_is_busy()
        {
            return false;
        }
        let mut safe = preset.clone();
        safe.items = vec![DailyItemId::Sign];
        g.daily.start(safe);
        true
    }

    pub fn start_live_daily(&self, preset: DailyPresetConfig) -> Result<(), &'static str> {
        let mut g = self.inner.lock().map_err(|_| "无法读取日常进度")?;
        if !g.socket_connected || !g.tasks_synced {
            return Err("请先进入服务器并在剧情页刷新任务。");
        }
        if !g.enabled || g.daily.active() || g.story.snapshot.active {
            return Err("当前无法启动，请先停止正在执行的日常或剧情。");
        }
        if g.queue_is_busy() {
            return Err("刷关尚未结束，请先停止队列。");
        }
        preset.validate_run()?;
        g.login_daily_checked = true;
        g.daily.start(preset);
        Ok(())
    }

    pub fn arm_daily_reply(&self) -> Option<u64> {
        self.inner.lock().ok()?.daily.arm_reply(aoqi_telemetry::unix_millis())
    }

    pub fn fail_live_daily(&self, reason: impl Into<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.daily.stop_unconfirmed(reason.into());
        }
    }
}

impl HubInner {
    fn queue_is_busy(&self) -> bool {
        use aoqi_protocol::QueueRunState::{Paused, Running};
        // A paused queue may still have a pending settlement.
        matches!(self.queue.snapshot().state, Running | Paused)
    }
}
