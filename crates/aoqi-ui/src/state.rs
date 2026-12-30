//! Unidirectional UI state, borrowed read-only view snapshots, and strongly
//! typed [`UiAction`] commands emitted back to the host application.

use aoqi_config::{AppSettings, HardwareProfile};
use aoqi_protocol::{
    AutomationStatusSnapshot, BattleMode, BattleSummary, EngineBackendKind,
    ExternalInterfaceLogEntry, FormationSpec, GraphicsBackendPref, GrindAction,
    PacketRecordMode, PerformancePreset, StageQualityPref, TelemetrySnapshot, ThemeKind,
    WorldSnapshot, XtPacket,
};
use aoqi_telemetry::{LogEntry, LogLevel};

/// Strongly typed user interaction intents emitted by `aoqi-ui` each frame.
///
/// Keeping `aoqi-ui` purely declarative (state + view snapshot -> UI + actions)
/// makes the UI 100% decoupled from OS/network/process side effects and easy to
/// unit test headlessly.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    // --- Engine & Performance ---
    ApplyPreset(PerformancePreset),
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

    // --- Login & Accounts ---
    OpenWebLogin(Option<String>),
    CancelWebLogin,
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

    // --- Daily & Queue & Commands ---
    StartDaily,
    PauseDaily,
    ResumeDaily,
    CancelDaily,
    StartQueue,
    PauseQueue,
    ResumeQueue,
    CancelQueue,
    ResetQueueProgress,
    RecoverQueueCheckpoint,
    ToggleRecordPacket(PacketRecordMode),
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

    // --- Battle & Replays & Formations ---
    LoadReplayFromPath(String),
    ImportReplayJson {
        name: String,
        json: String,
    },
    ReadLiveFormation,
    ApplyFormation(String),
    AddFormation(FormationSpec),
    RemoveFormation(String),
    ExportFormations,
    ImportModelRulesCode {
        code: String,
        for_bag: bool,
    },
    CopyModelRulesCode {
        for_bag: bool,
    },

    // --- Maintenance & Layout ---
    ClearAssetCache,
    OpenConfigFolder,
    OpenLogsFolder,
    OpenReplaysFolder,
    ToggleSidebar,
    ToggleCompactMode,
    ToggleFullscreen1080p,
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
    pub pending_login_url: Option<&'a str>,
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
    /// Logical rects of interactive UI overlays painted inside the stage area
    /// (e.g. fullscreen exit chip, web login banner) so host click routing
    /// never leaks through them into the Flash movie.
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

/// Transient UI-only interaction state (form buffers, filters, active sub-tabs).
#[derive(Debug, Clone)]
pub struct UiState {
    pub applied_theme: Option<ThemeKind>,
    pub dev_mode: bool,
    pub compact_mode: bool,
    pub stage_fill_mode: bool,
    pub fullscreen_cinema: bool,
    pub sidebar_width: f32,

    // Queue tab add-stage form & live packet recording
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

    // Battle, model rules & replay inspector state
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
    pub new_model_src_id: u32,
    pub new_model_dst_id: u32,
    pub model_code_input: String,
    pub model_rules_for_bag: bool,

    // Accounts & migration form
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
            stage_fill_mode: false,
            fullscreen_cinema: false,
            sidebar_width: 336.0,

            record_mode: PacketRecordMode::Idle,
            new_stage_name: "新刷关阶段".to_owned(),
            new_stage_action: GrindAction::Run,
            new_stage_target: "boss_stage".to_owned(),
            new_stage_repeat: 5,
            new_stage_max_failures: 3,
            new_stage_cooldown_ms: 800,
            new_stage_stop_on_win: false,
            new_stage_formation: String::new(),
            show_add_stage_form: false,

            selected_replay_index: 0,
            replay_path_input: String::new(),
            replay_json_name: "custom_replay.json".to_owned(),
            replay_json_input: String::new(),
            show_replay_json_import: false,
            turn_log_round_filter: None,
            new_exclusion_input: String::new(),
            show_add_formation_form: false,
            new_formation_name: "破阵一队".to_owned(),
            new_formation_tag: "boss".to_owned(),
            new_formation_notes: String::new(),
            new_formation_pet_id: 2523,
            new_formation_pet_name: "核心输出精灵".to_owned(),
            new_formation_power: 45_000,
            new_model_src_id: 0,
            new_model_dst_id: 0,
            model_code_input: String::new(),
            model_rules_for_bag: false,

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
