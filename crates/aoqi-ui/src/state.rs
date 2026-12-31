//! Unidirectional UI state, borrowed read-only view snapshots, and strongly
//! typed [`UiAction`] commands emitted back to the host application.

use aoqi_config::{AppSettings, HardwareProfile};
use aoqi_protocol::{
    AutomationStatusSnapshot, BattleMode, BattleSummary, EngineBackendKind, ExchangeShopId,
    ExternalInterfaceLogEntry, FormationSpec, FrameRateTarget, GraphicsBackendPref, GrindAction,
    PacketRecordMode, PerformancePreset, RankedGoal, ResolutionTarget, ResourceCategory, StageQualityPref,
    TelemetrySnapshot, ThemeKind, WorldSnapshot, XtPacket,
};
use aoqi_telemetry::{LogEntry, LogLevel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalFile { Replay, MyPuraSettings, LegacyIni, Poster, Background, BattleScene, FormationLibrary }

/// Strongly typed user interaction intents emitted by `aoqi-ui` each frame.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    Browse(LocalFile),
    // --- Engine, Performance & Display (设置) ---
    ApplyPreset(PerformancePreset),
    AutoTuneForHardware,
    SetResolutionTarget(ResolutionTarget),
    SetFrameRateTarget(FrameRateTarget),
    SetAutoAdapt(bool),
    SetAutomationEcoThrottle(bool),
    SetSpeed(u8),
    SetTargetFps(u32),
    SetQuality(StageQualityPref),
    SetGraphicsBackend(GraphicsBackendPref),
    SetBattleMode(BattleMode),
    SetSlimEffects(bool),
    SetEnhance(bool),
    SetFrameInterp(i32),
    SetHeadlessRenderPause(bool),
    SetBackgroundSleep(bool),
    SetLowPowerGpu(bool),
    SetMuted(bool),
    SetVolume(f32),
    SetTopmost(bool),
    SetTheme(ThemeKind),
    SwitchEngineBackend(EngineBackendKind),
    TriggerGcAndTrim,
    ClearLoadingSpinner,
    CaptureScreenshot,
    ReloadMovie,
    RestartEngine,
    StopEngine,
    StartEngine,
    SaveSettings,

    // --- Login & Accounts (设置 -> 账号) ---
    OpenWebLogin(Option<String>),
    CancelWebLogin,
    RespondToExternalPage { id: u64, accept: bool },
    ClearSavedSession,
    SwitchAccount(String),
    AddAccount {
        display_name: String,
        notes: String,
    },
    RemoveAccount(String),
    LaunchIsolatedAccount(String),
    ImportMyPuraJson(String),
    ImportLegacyIni(String),

    // --- Resources, Cultivation & Exchange Center (资源) ---
    PreviewBattleCard,
    ScanVisualAssets,
    RefreshResources,
    ExportResourceLogsCsv,
    ClearResourceLogs,
    StartCultivationCheck(u32),
    RefreshShop(ExchangeShopId),
    ExchangeShopItem {
        shop: ExchangeShopId,
        item_id: u32,
        item_name: String,
        count: u32,
    },

    // --- Daily, Treasure Vault & Legend Stone Furnace (日常) ---
    StartDaily,
    PauseDaily,
    ResumeDaily,
    CancelDaily,
    SaveDailyPreset,
    ApplySavedDailyPreset,
    OpenTreasureVault(u8),
    ChallengeTreasureVault(u8),
    RunLegendFurnace {
        sources: [u8; 3],
        target: u8,
        repeat: u32,
    },

    // --- Grind, Queue & Replays (刷关) ---
    StartQueue,
    StartSingleQueue(usize),
    PauseQueue,
    ResumeQueue,
    CancelQueue,
    ResetQueueProgress,
    RecoverQueueCheckpoint,
    ToggleRecordPacket(PacketRecordMode),
    SendStageReset(usize),
    HealAtHospital,
    ResetSpecialStage(u8),
    ReturnLastChallenge,
    OpenMiracleShuraChallenge,
    TriggerSuicideGrind,
    SubmitQuickCommand {
        kind: String,
        label: String,
    },
    SendCustomXt {
        ext: String,
        cmd: String,
        params_json: String,
    },
    CancelQueuedCommands,
    LoadReplayFromPath(String),
    ImportReplayJson {
        name: String,
        json: String,
    },
    ExportReplaySummary(usize),
    ClearSavedReplays,

    // --- Activity (活动) ---
    OpenActivityEntry {
        id: String,
        name: String,
        ext: String,
        cmd: String,
    },
    EnqueueActivityStage {
        id: String,
        name: String,
        ext: String,
        cmd: String,
    },
    RunGoldenEgg,
    ClaimGuestGiftBag(String),
    RequestRankedMatch(u8, RankedGoal),
    StopRanked,
    RequestStarHunt,
    ToggleRedPacketListen(bool),

    // --- Lineup, Formation Codes, Bag Codes & Strategy (阵容) ---
    ReadLiveFormation,
    RecordBeforeEvolution,
    CompareAfterEvolution,
    ClearEvolutionRecord,
    WatchNextEvolution(bool),
    ParseFormationCode(String),
    CopyFormationCode(FormationSpec),
    ApplyFormation(String),
    ApplyPreview { spec: FormationSpec, chain: bool },
    AddFormation(FormationSpec),
    RemoveFormation(String),
    ExportFormations,
    SaveBagCode(String),
    ApplyBagCode(String),
    ClearBag,
    RemoveBagCode(String),

    // --- Story Tasks (剧情) ---
    RefreshStoryTasks,
    RunStoryTasks(Vec<i64>),
    ContinueStoryTask { task_id: i64, step: i64 },
    CancelStoryTasks,
    AdvanceStoryTaskStep(i64),

    // --- Other: Model Transmog, Ride, Beast, Past/Clothes, Alliance Power (其它) ---
    ImportModelRulesCode {
        code: String,
        for_bag: bool,
        overwrite: bool,
    },
    CopyModelRulesCode {
        for_bag: bool,
    },
    RefreshRides,
    ChargeRide {
        ride_id: u32,
        count: u32,
    },
    RefreshBeasts,
    ConvertBeast {
        mode: u8,
    },
    PurchaseClothes {
        item_id: u32,
        name: String,
        diamond_cost: u32,
    },
    RefreshAlliancePower,
    QueryLuckyDid(String),

    // --- Maintenance & Layout ---
    ClearAssetCache,
    OpenConfigFolder,
    OpenLogsFolder,
    OpenReplaysFolder,
    OpenCacheFolder,
    ToggleSidebar,
    ToggleCompactMode,
    ToggleDevMode,
    ToggleFullscreen1080p,
}

/// Status of the current root movie. A texture alone does not establish readiness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageLoad {
    Closed,
    Loading,
    Ready,
    Failed,
    Stopped,
}

/// UI transitions are driven by login events, independent of localized status text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginPhase {
    Idle,
    Requested,
    InProgress,
    Cancelled,
    Failed,
}

/// Borrowed data bundle supplied by the host app (`aoqi-client` / `aoqi-launcher`)
/// on every UI frame.
pub struct UiViewData<'a> {
    pub settings: &'a mut AppSettings,
    pub hardware: &'a HardwareProfile,
    pub telemetry: &'a TelemetrySnapshot,
    pub ram_series: &'a [f32],
    pub fps_series: &'a [f32],
    pub automation: &'a AutomationStatusSnapshot,
    pub world: &'a WorldSnapshot,
    pub recent_logs: &'a [LogEntry],
    pub recent_ei_calls: &'a [ExternalInterfaceLogEntry],
    pub recent_packets: &'a [XtPacket],
    pub stage_texture: Option<egui::TextureId>,
    pub stage_load: StageLoad,
    pub login_phase: LoginPhase,
    pub pending_login_url: Option<&'a str>,
    pub external_page: Option<ExternalPagePrompt<'a>>,
    pub login_status_text: &'a str,
    pub saved_replays: &'a [BattleSummary],
    pub formations: &'a [FormationSpec],
    pub toast_message: Option<&'a str>,
}

/// Frame output returned to the host renderer so it can process emitted actions
/// and map mouse coordinates / viewport size to the Flash Stage accurately.
#[derive(Debug, Clone, Default)]
pub struct UiFrameOutput {
    pub actions: Vec<UiAction>,
    pub stage_rect: Option<egui::Rect>,
    pub stage_hovered: bool,
    pub stage_overlay_rects: Vec<egui::Rect>,
}

/// Sub-tabs inside the Diagnostics control panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticsSubTab {
    #[default]
    ExternalInterface,
    XtPackets,
    AssetCache,
    Logs,
}

impl DiagnosticsSubTab {
    pub const ALL: [Self; 4] = [
        Self::ExternalInterface,
        Self::XtPackets,
        Self::AssetCache,
        Self::Logs,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::ExternalInterface => "接口流",
            Self::XtPackets => "Xt 协议",
            Self::AssetCache => "资源缓存",
            Self::Logs => "运行日志",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResourceSubTab {
    #[default]
    Panel,
    Logs,
    Exchange,
}

/// Game-only tabs have no associated launcher command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShopTab {
    Catalog(ExchangeShopId),
    Cultivation,
}

impl ShopTab {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Catalog(shop) => shop.label_zh(),
            Self::Cultivation => "养成商店",
        }
    }
}

impl ResourceSubTab {
    pub const ALL: [Self; 3] = [Self::Panel, Self::Logs, Self::Exchange];
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Panel => "资源面板",
            Self::Logs => "变动日志",
            Self::Exchange => "养成与兑换",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DailySubTab {
    #[default]
    Active,
    Vault,
    Furnace,
}

impl DailySubTab {
    pub const ALL: [Self; 3] = [Self::Active, Self::Vault, Self::Furnace];
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Active => "活跃",
            Self::Vault => "宝库",
            Self::Furnace => "熔炉",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrindSubTab {
    #[default]
    Queue,
    Single,
    Replay,
}

impl GrindSubTab {
    pub const ALL: [Self; 3] = [Self::Single, Self::Queue, Self::Replay];
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Single => "单关刷关",
            Self::Queue => "刷关队列",
            Self::Replay => "战斗回放",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivitySubTab {
    #[default]
    Spirit,
    Weekly,
    Special,
}

impl ActivitySubTab {
    pub const ALL: [Self; 3] = [Self::Spirit, Self::Weekly, Self::Special];
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Spirit => "精灵",
            Self::Weekly => "周活",
            Self::Special => "特殊活动",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineupSubTab {
    #[default]
    Parse,
    Manage,
    Strategy,
}

impl LineupSubTab {
    pub const ALL: [Self; 3] = [Self::Parse, Self::Manage, Self::Strategy];
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Parse => "阵型解析",
            Self::Manage => "阵型管理",
            Self::Strategy => "攻略封印",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoryFilter {
    #[default]
    All,
    Unfinished,
    InProgress,
    Completed,
    Abandoned,
}

impl StoryFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Unfinished,
        Self::InProgress,
        Self::Completed,
        Self::Abandoned,
    ];
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Unfinished => "未完成",
            Self::InProgress => "进行中",
            Self::Completed => "已完成",
            Self::Abandoned => "已放弃",
        }
    }
}

/// Display only the validated origin. The client retains the URL with its query.
#[derive(Clone, Copy)]
pub struct ExternalPagePrompt<'a> {
    pub id: u64,
    pub label: &'static str,
    pub origin: &'a str,
}

/// Transient UI-only interaction state across all 8 MyPura tabs.
#[derive(Debug, Clone)]
pub struct UiState {
    pub applied_theme: Option<ThemeKind>,
    pub dev_mode: bool,
    pub compact_mode: bool,
    pub login_full_page: bool,
    pub login_backdrop: Option<egui::TextureId>,
    pub battle_card: Option<(std::time::Instant, [Option<(egui::TextureId,egui::Vec2)>; 2], String)>,
    pub local_assets: Option<[Vec<Vec<u32>>; 3]>,
    pub stage_fill_mode: bool,
    pub fullscreen_cinema: bool,
    /// When `true`, automation & settings render in a separate detached OS window,
    /// leaving the main game window purely immersive (slim top bar + borderless stage).
    pub detached_control_window: bool,
    pub sidebar_width: f32,

    // Sub-tab states
    pub resource_sub_tab: ResourceSubTab,
    pub daily_sub_tab: DailySubTab,
    pub grind_sub_tab: GrindSubTab,
    pub activity_sub_tab: ActivitySubTab,
    pub lineup_sub_tab: LineupSubTab,

    // Tab 2: Resources (资源)
    pub resource_category: ResourceCategory,
    pub resource_search: String,
    pub resource_page: usize,
    pub resource_log_page: usize,
    pub cultivation_target: u32,
    pub selected_shop: ShopTab,
    pub shop_buy_count: u32,

    // Tab 3: Daily (日常)
    pub daily_confirmation: Option<aoqi_protocol::DailyPresetConfig>,

    // Tab 4: Grind / Queue (刷关)
    pub record_mode: PacketRecordMode,
    pub new_stage_name: String,
    pub new_stage_action: GrindAction,
    pub new_stage_target: String,
    pub new_stage_repeat: u32,
    pub new_stage_max_failures: u32,
    pub new_stage_cooldown_ms: u64,
    pub new_stage_stop_on_win: bool,
    pub new_stage_formation: String,
    pub show_add_stage_form: bool,
    pub queue_risk_prompt_open: bool,
    pub single_stage_index: usize,
    pub confirm_single_stage: Option<usize>,
    pub confirm_stage_reset: Option<u8>,

    // Tab 5: Activity (活动)
    pub activity_spirit_search: String,
    pub activity_weekly_search: String,
    pub gift_share_url_input: String,
    pub rank_active: bool,
    pub rank_status: String,
    pub hunt_status: String,
    pub rank_limit: u8,
    pub rank_goal: RankedGoal,
    pub red_packet_listening: bool,
    pub red_packet_count: u32,

    // Tab 6: Lineup / Battle / Replays (阵容)
    pub formation_code_input: String,
    pub parsed_formation_preview: Option<FormationSpec>,
    pub formation_search: String,
    pub bag_preset_name_input: String,
    pub evolution_record: Option<String>,
    pub elite_active: bool,
    pub elite_status: String,
    pub strategy_stage_search: String,
    pub strategy_only_usable: bool,
    pub selected_replay_index: usize,
    pub replay_path_input: String,
    pub replay_json_name: String,
    pub replay_json_input: String,
    pub show_replay_json_import: bool,
    pub turn_log_round_filter: Option<usize>,
    pub new_exclusion_input: String,
    pub show_add_formation_form: bool,
    pub new_formation_name: String,
    pub new_formation_tag: String,
    pub new_formation_notes: String,
    pub new_formation_pet_id: u32,
    pub new_formation_pet_name: String,
    pub new_formation_power: u32,

    // Tab 7: Story (剧情)
    pub story_search: String,
    pub story_filter: StoryFilter,
    pub story_selected_ids: Vec<i64>,
    pub story_page: usize,

    // Tab 8: Other (其它)
    pub new_model_src_id: u32,
    pub new_model_dst_id: u32,
    pub model_code_input: String,
    pub model_rules_for_bag: bool,
    pub model_import_overwrite: bool,
    pub ride_selected_id: u32,
    pub ride_status: Option<String>,
    pub beast_convert_mode: u8,
    pub pending_clothes_confirm: Option<(u32, String, u32)>,
    pub alliance_member_search: String,
    pub lucky_did_input: String,

    // Tab 1: Settings / Accounts & migration form
    pub show_add_account_form: bool,
    pub new_account_name: String,
    pub new_account_notes: String,
    pub mypura_import_path: String,
    pub legacy_ini_import_path: String,

    // Diagnostics filters & custom Xt sender
    pub diag_sub_tab: DiagnosticsSubTab,
    pub ei_filter: String,
    pub packet_ext_filter: String,
    pub packet_cmd_filter: String,
    pub xt_send_ext: String,
    pub xt_send_cmd: String,
    pub xt_send_params_json: String,
    pub log_min_level: LogLevel,
    pub log_search: String,
}

impl Default for UiState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiState {
    pub fn new() -> Self {
        Self {
            applied_theme: None,
            dev_mode: false,
            compact_mode: false,
            login_full_page: false,
            login_backdrop: None,
            battle_card: None,
            local_assets: None,
            stage_fill_mode: false,
            fullscreen_cinema: false,
            detached_control_window: false,
            sidebar_width: 344.0,

            resource_sub_tab: ResourceSubTab::Panel,
            daily_sub_tab: DailySubTab::Active,
            grind_sub_tab: GrindSubTab::Queue,
            activity_sub_tab: ActivitySubTab::Spirit,
            lineup_sub_tab: LineupSubTab::Parse,

            resource_category: ResourceCategory::All,
            resource_search: String::new(),
            resource_page: 0,
            resource_log_page: 0,
            cultivation_target: 55_000,
            selected_shop: ShopTab::Catalog(ExchangeShopId::Alliance),
            shop_buy_count: 1,

            daily_confirmation: None,

            record_mode: PacketRecordMode::Idle,
            new_stage_name: "新刷关阶段".to_owned(),
            new_stage_action: GrindAction::Run,
            new_stage_target: String::new(),
            new_stage_repeat: 5,
            new_stage_max_failures: 3,
            new_stage_cooldown_ms: 800,
            new_stage_stop_on_win: false,
            new_stage_formation: String::new(),
            show_add_stage_form: false,
            queue_risk_prompt_open: false,
            single_stage_index: 0,
            confirm_single_stage: None,
            confirm_stage_reset: None,

            activity_spirit_search: String::new(),
            activity_weekly_search: String::new(),
            gift_share_url_input: String::new(),
            rank_active: false,
            rank_status: String::new(),
            hunt_status: String::new(),
            rank_limit: 1,
            rank_goal: RankedGoal::default(),
            red_packet_listening: false,
            red_packet_count: 0,

            formation_code_input: String::new(),
            parsed_formation_preview: None,
            formation_search: String::new(),
            bag_preset_name_input: "常用背包".to_owned(),
            evolution_record: None,
            elite_active: false,
            elite_status: String::new(),
            strategy_stage_search: String::new(),
            strategy_only_usable: false,
            selected_replay_index: 0,
            replay_path_input: String::new(),
            replay_json_name: "custom_replay.json".to_owned(),
            replay_json_input: String::new(),
            show_replay_json_import: false,
            turn_log_round_filter: None,
            new_exclusion_input: String::new(),
            show_add_formation_form: false,
            new_formation_name: "破阵一队".to_owned(),
            new_formation_tag: "超攻阵".to_owned(),
            new_formation_notes: String::new(),
            new_formation_pet_id: 2523,
            new_formation_pet_name: "核心输出精灵".to_owned(),
            new_formation_power: 45_000,

            story_search: String::new(),
            story_filter: StoryFilter::All,
            story_selected_ids: Vec::new(),
            story_page: 0,

            new_model_src_id: 0,
            new_model_dst_id: 0,
            model_code_input: String::new(),
            model_rules_for_bag: false,
            model_import_overwrite: false,
            ride_selected_id: 0,
            ride_status: None,
            beast_convert_mode: 0,
            pending_clothes_confirm: None,
            alliance_member_search: String::new(),
            lucky_did_input: String::new(),

            show_add_account_form: false,
            new_account_name: String::new(),
            new_account_notes: String::new(),
            mypura_import_path: String::new(),
            legacy_ini_import_path: "config.ini".to_owned(),

            diag_sub_tab: DiagnosticsSubTab::ExternalInterface,
            ei_filter: String::new(),
            packet_ext_filter: String::new(),
            packet_cmd_filter: String::new(),
            xt_send_ext: "TaskExtension".to_owned(),
            xt_send_cmd: "6_0".to_owned(),
            xt_send_params_json: "{}".to_owned(),
            log_min_level: LogLevel::Debug,
            log_search: String::new(),
        }
    }
}
