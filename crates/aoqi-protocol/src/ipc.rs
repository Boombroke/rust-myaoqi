use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::battle::BattleSummary;
use crate::daily::DailyRunSnapshot;
use crate::mypura_catalog::{AllianceMemberPower, CultivationCheckEntry, ResourceChangeEntry};
use crate::presets::{BattleMode, GraphicsBackendPref, PerformancePreset, StageQualityPref};
use crate::queue::QueueRuntimeSnapshot;
use crate::xt::XtPacket;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    #[default]
    Stopped,
    Starting,
    Running,
    Restarting,
    Failed,
}

impl EngineState {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Stopped => "未启动",
            Self::Starting => "正在启动",
            Self::Running => "运行中",
            Self::Restarting => "自动恢复中",
            Self::Failed => "异常熔断",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MemorySample {
    pub private_bytes: u64,
    pub working_set_bytes: u64,
    pub peak_private_bytes: u64,
    pub peak_working_set_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalInterfaceLogEntry {
    pub timestamp_ms: u64,
    pub method: String,
    pub args_summary: String,
    pub result_summary: String,
    pub handled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginSessionCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayerSnapshot {
    pub logged_in: bool,
    pub duoduo_id: Option<String>,
    pub nickname: Option<String>,
    pub server_name: Option<String>,
    pub coins: Option<u64>,
    pub diamonds: Option<u64>,
    pub energy: Option<u32>,
    pub fighting: bool,
    pub simple_battle_res: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: String,
    pub task_id: Option<i64>,
    pub state: Option<i64>,
    pub cur_step_id: Option<i64>,
}

impl TaskItem {
    pub fn story_id(&self) -> Option<i64> {
        self.task_id.or_else(|| self.id.parse().ok()).filter(|id| *id > 0)
    }

    pub fn can_advance_story(&self) -> bool {
        self.story_id().is_some() && matches!(self.state, Some(0 | 1))
    }
}

/// Counts server-observed step changes, not requests written to the socket.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryRunSnapshot {
    pub active: bool,
    pub total: usize,
    pub confirmed: usize,
    pub message: String,
    /// A confirmed transition on a single task, eligible for a new user decision.
    pub follow_up: Option<(i64, i64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailItem {
    pub mail_id: String,
    pub title: String,
    pub sender: String,
    pub has_attachment: bool,
    pub claimed: bool,
    pub read: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldSnapshot {
    pub player: PlayerSnapshot,
    pub tasks: Vec<TaskItem>,
    pub mails: Vec<MailItem>,
    pub materials: BTreeMap<String, u64>,
    pub shop_offers: Vec<ShopOffer>,
    /// Parsed server listings. A listing alone is not authorization to buy.
    pub shop_listings: Vec<ShopListing>,
    pub queried_player: Option<(String, String)>,
    pub rides: BTreeMap<u32, u32>,
    pub rides_observed_ms: u64,
    // Session-only inventory, never reconstruct a spending quote from IPC or a checkpoint.
    #[serde(skip)]
    pub ride_stock: std::sync::Arc<crate::ride::RideStock>,
    #[serde(skip)]
    pub ride_exp: Option<(u64, u64)>,
    #[serde(skip)]
    pub ride_recipes: std::sync::Arc<BTreeMap<u32, crate::ride::Recipe>>,
    pub material_changes: Vec<ResourceChangeEntry>,
    pub alliance_members: Vec<AllianceMemberPower>,
    pub cultivation_results: Vec<CultivationCheckEntry>,
    pub arena_rank_label: Option<String>,
    pub arena_weekly_active: Option<u32>,
    pub active_daily_points: Option<u32>,
    pub last_battle: Option<BattleSummary>,
}

impl WorldSnapshot {
    pub fn recent_ride_balance(&self, id: u32, now: u64) -> Option<u32> {
        if id == 0 || self.rides_observed_ms == 0 || now.checked_sub(self.rides_observed_ms)? > 30_000 {
            return None;
        }
        self.rides.get(&id).copied().filter(|&n| n <= 500)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommandPriority {
    #[default]
    Normal,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationCommand {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub args: serde_json::Value,
    pub priority: CommandPriority,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandLogEntry {
    pub time: String,
    pub label: String,
    pub ok: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutomationStatusSnapshot {
    pub enabled: bool,
    pub connected: bool,
    pub bridge_ready: bool,
    pub socket_connected: bool,
    pub services_ready: bool,
    pub busy: bool,
    pub queued: usize,
    pub completed: u32,
    pub failed: u32,
    pub current: Option<String>,
    pub last_command: String,
    pub last_result: String,
    pub last_error: Option<String>,
    pub recent: Vec<CommandLogEntry>,
    pub daily: DailyRunSnapshot,
    #[serde(default)]
    pub story: StoryRunSnapshot,
    pub queue: QueueRuntimeSnapshot,
}

/// Main window queue.present submissions. Includes repeated frames, excludes
/// the detached console. This cannot measure physical monitor scan-out.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PresentStats {
    pub interval_count: u32,
    pub elapsed_ms: f32,
    pub present_fps: f32,
    pub output_fps: f32,
    pub swf_fps: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub over_50_ms: u32,
    pub over_100_ms: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetrySnapshot {
    pub timestamp_ms: u64,
    pub state: EngineState,
    pub pid: Option<u32>,
    pub memory: MemorySample,
    pub uptime_secs: u64,
    pub fps: f32,
    pub swf_fps: f32,
    pub target_fps: u32,
    pub speed_multiplier: u8,
    pub headless_render_paused: bool,
    pub frame_time_avg_ms: f32,
    pub frame_time_p95_ms: f32,
    pub frame_time_p99_ms: f32,
    pub present: PresentStats,
    pub ram_slope_mb_per_min: f32,
    #[serde(default)]
    pub ram_slope_samples: u32,
    pub gpu_textures: u64,
    pub gpu_texture_bytes: u64,
    pub gc_heap_bytes: u64,
    pub stage_width: u32,
    pub stage_height: u32,
    pub gpu_adapter_name: String,
    pub gpu_backend: String,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_bytes: u64,
    pub total_restarts: u32,
    pub restarts_in_window: u32,
    pub soft_limit_bytes: u64,
    pub hard_limit_bytes: u64,
    pub last_message: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountProfileSummary {
    pub id: String,
    pub display_name: String,
    pub notes: String,
    pub has_saved_session: bool,
    pub last_used_ms: u64,
    pub preferred_preset: PerformancePreset,
}

/// Commands sent from Launcher/UI/CLI -> Rust Flash Engine over `aoqi-ipc`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineControlCmd {
    Ping { seq: u64 },
    ApplyPreset { preset: PerformancePreset },
    SetSpeed { speed: u8 },
    SetTargetFps { fps: u32 },
    SetQuality { quality: StageQualityPref },
    SetBattleMode { mode: BattleMode },
    SetSlimEffects { enabled: bool },
    SetEnhance { enabled: bool },
    SetFrameInterp { mode: i32 },
    SetHeadlessRenderPause { paused: bool },
    SetMuted { muted: bool },
    SetVolume { volume: f32 },
    SetGraphicsBackend { backend: GraphicsBackendPref },
    InjectCookies { cookies: Vec<LoginSessionCookie>, reload: bool },
    InvokeAsCallback { name: String, args: Vec<serde_json::Value> },
    SendXt { ext: String, cmd: String, params: serde_json::Value },
    TriggerGcAndTrim,
    CaptureScreenshot { save_path: Option<String> },
    ReloadMovie { url: Option<String> },
    Shutdown,
}

/// Events streamed from Rust Flash Engine -> Launcher/UI/CLI over `aoqi-ipc`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    Pong { seq: u64 },
    Ready { gpu_adapter: String, gpu_backend: String, swf_url: String },
    Telemetry(TelemetrySnapshot),
    WebLoginRequested { url: String, kind: String },
    ExternalInterfaceCall(ExternalInterfaceLogEntry),
    PacketObserved(XtPacket),
    BattleCaptured { summary: BattleSummary, raw_json: String },
    ScreenshotSaved { path: String, width: u32, height: u32, bytes: usize },
    CommandAck { id: String, ok: bool, message: String },
    Log { level: String, message: String },
}

/// Authenticated IPC envelope on wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "envelope", rename_all = "snake_case")]
pub enum IpcEnvelope {
    Hello { token: String, client_role: String },
    HelloAck { ok: bool, reason: Option<String> },
    Control(EngineControlCmd),
    Event(EngineEvent),
}

pub fn format_mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

pub fn format_mb_rounded(bytes: u64) -> String {
    format!("{}", bytes / (1024 * 1024))
}

pub fn format_duration_secs(total: u64) -> String {
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopListing {
    pub shop: crate::ExchangeShopId,
    pub item_id: u32,
    pub name: String,
    pub currency: String,
    pub price: u32,
    pub remaining: u32,
    pub observed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopOffer {
    pub shop: crate::ExchangeShopId,
    pub item_id: u32,
    pub price: u32,
    pub remaining: u32,
    pub observed_ms: u64,
}

impl ShopOffer {
    pub fn matches(&self, item: &crate::ShopCatalogItem, count: u32, now: u64) -> bool {
        self.shop == item.shop && self.item_id == item.id && self.price == item.price
            && count > 0 && count <= self.remaining.min(item.limit)
            && now.checked_sub(self.observed_ms).is_some_and(|age| age <= 30_000)
    }
}
