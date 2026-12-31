//! World-class, ultra-lightweight, zero-tofu `egui 0.38.1` UI for the pure-Rust
//! Aoqi Legend suite (`aoqi-client` & `aoqi-launcher`).
//!
//! Architecture:
//! - [`fonts`]: Crisp Windows CJK font installation (`Microsoft YaHei UI` /
//!   `SimHei` / `SimSun` / `Noto Sans CJK SC`) via `fontdb` + direct system fallback.
//! - [`theme`]: 3 curated themes (`ObsidianDark`, `DaylightSilk`, `MidnightNeon`)
//!   with unified semantic color tokens and `egui::Style` configuration.
//! - [`widgets`]: Reusable rounded cards, glowing status pills, KPI tiles,
//!   custom `Painter` area+line sparklines with dashed soft/hard limits,
//!   segmented preset chips, rounded progress bars, and circular progress rings.
//! - [`state`]: Unidirectional [`UiState`], borrowed [`UiViewData`], strongly
//!   typed [`UiAction`] commands, and [`UiFrameOutput`] (with pixel-accurate
//!   `stage_rect` and `stage_hovered`).
//! - [`topbar`]: 38-point toolbar with adaptive layout.
//! - [`stage`]: Flash viewport, loading and login states, and paused rendering dashboard.
//! - [`sidebar`] & [`tabs`]: Eight control center tabs plus developer tools.

pub mod fonts;
pub mod sidebar;
pub mod stage;
pub mod state;
pub mod tabs;
pub mod theme;
pub mod topbar;
pub mod widgets;

pub use fonts::{build_cjk_font_definitions, install_cjk_fonts, FontInstallReport};
pub use stage::{
    compute_stage_rect, compute_stage_rect_with_padding, format_stage_enhance_badge,
    snap_rect_to_physical_pixels, STAGE_ASPECT_RATIO,
};
pub use state::{DiagnosticsSubTab, ExternalPagePrompt, LoginPhase, StageLoad, UiAction, UiFrameOutput, UiState, UiViewData};
pub use theme::{apply_theme, ThemePalette};
pub use topbar::TOPBAR_HEIGHT;

use egui::{Context, Ui};

/// Stateful UI coordinator held by `aoqi-client` or `aoqi-launcher`.
#[derive(Debug, Default)]
pub struct AoqiUiApp {
    pub state: UiState,
}

impl AoqiUiApp {
    pub fn new() -> Self {
        Self {
            state: UiState::new(),
        }
    }

    /// Install Windows CJK fonts into `ctx` once during startup.
    pub fn install_fonts(&self, ctx: &Context, font_db: &fontdb::Database) -> FontInstallReport {
        install_cjk_fonts(ctx, font_db)
    }

    /// Render a single frame of the full Aoqi UI inside `ctx.run_ui(...)`.
    pub fn draw(&mut self, ctx: &Context, ui: &mut Ui, view: &mut UiViewData<'_>) -> UiFrameOutput {
        draw_aoqi_ui(ctx, ui, &mut self.state, view)
    }

    /// Render a single frame of the detached standalone Automation Control Window.
    pub fn draw_control_window(
        &mut self,
        ctx: &Context,
        ui: &mut Ui,
        view: &mut UiViewData<'_>,
    ) -> Vec<UiAction> {
        draw_aoqi_control_window(ctx, ui, &mut self.state, view)
    }
}

/// Top-level immediate-mode draw entry point called inside `ctx.run_ui(...)`.
///
/// Automatically synchronizes the active [`aoqi_protocol::ThemeKind`] onto
/// `ctx`, draws the slim topbar, optional embedded right sidebar (skipped when
/// `state.detached_control_window` is `true`), and edge-to-edge borderless game
/// stage (always added last per `egui` panel rules).
pub fn draw_aoqi_ui(
    ctx: &Context,
    ui: &mut Ui,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
) -> UiFrameOutput {
    let desired_theme = view.settings.display.theme;
    let palette = if state.applied_theme != Some(desired_theme) {
        state.applied_theme = Some(desired_theme);
        apply_theme(ctx, desired_theme)
    } else {
        ThemePalette::for_theme(desired_theme)
    };

    let mut output = UiFrameOutput::default();

    // Panel order matters in egui: Top -> Right (when attached) -> Central (always last!).
    if !state.fullscreen_cinema {
        topbar::draw_topbar(ui, &palette, state, view, &mut output.actions);
        if !state.detached_control_window {
            sidebar::draw_sidebar(ui, &palette, state, view, &mut output.actions);
        }
    }
    stage::draw_stage(ui, &palette, state, view, &mut output);

    // If user switched theme during this frame, apply immediately for next pass.
    if view.settings.display.theme != desired_theme {
        state.applied_theme = Some(view.settings.display.theme);
        let _ = apply_theme(ctx, view.settings.display.theme);
    }

    output
}

/// Top-level immediate-mode draw entry point for the detached standalone
/// Automation Control Window (`奥奇传说 · 辅助控制台`).
pub fn draw_aoqi_control_window(
    ctx: &Context,
    ui: &mut Ui,
    state: &mut UiState,
    view: &mut UiViewData<'_>,
) -> Vec<UiAction> {
    let desired_theme = view.settings.display.theme;
    let palette = apply_theme(ctx, desired_theme);
    let mut actions = Vec::new();
    sidebar::draw_control_window_contents(ui, &palette, state, view, &mut actions);
    if view.settings.display.theme != desired_theme {
        let _ = apply_theme(ctx, view.settings.display.theme);
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use aoqi_automation::analyze_battle_json;
    use aoqi_config::{AppSettings, HardwareProfile};
    use aoqi_protocol::{
        AccountProfileSummary, AutomationStatusSnapshot, BattleSummary, DailyItemId,
        DailyItemProgress, DailyRunSnapshot, EngineState, ExternalInterfaceLogEntry, FormationSlot,
        FormationSpec, MemorySample, PacketDirection, PanelTab, PerformancePreset, QueueRunState,
        QueueRuntimeSnapshot, TaskRunStatus, TelemetrySnapshot, ThemeKind, WorldSnapshot, XtPacket,
    };
    use aoqi_telemetry::{LogEntry, LogLevel};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, TextureId, Vec2};

    const SAMPLE_REPLAY_JSON: &str = r#"{
        "_cmd": "1019_1_0",
        "ai": 4807,
        "br": {
            "abs": "200066,6785,200064,30098,500074",
            "bi": 43274406992,
            "win": 1,
            "fr": [
                {
                    "bfn": 0,
                    "isf": true,
                    "pan": "开心飞蛾",
                    "pbn": "守关Boss-1",
                    "rl": [
                        {
                            "cci": 2523,
                            "cpi": 1001,
                            "cpn": "开心飞蛾",
                            "cti": 0,
                            "si": 206562,
                            "trl": [
                                {
                                    "tci": 100001,
                                    "ishit": true,
                                    "iscr": true,
                                    "isbl": false,
                                    "tn": {
                                        "att_hps": "-1250000,-850000",
                                        "att_shps": "-150000"
                                    }
                                }
                            ]
                        },
                        {
                            "cci": 100001,
                            "cpi": 1,
                            "cpn": "守关Boss-1",
                            "cti": 1,
                            "si": 207534,
                            "trl": [
                                {
                                    "tci": 2523,
                                    "ishit": true,
                                    "iscr": false,
                                    "isbl": true,
                                    "tn": {
                                        "att_hps": "-320000",
                                        "att_shps": "-40000"
                                    }
                                }
                            ]
                        }
                    ]
                }
            ]
        }
    }"#;

    struct TestFixture {
        settings: AppSettings,
        hardware: HardwareProfile,
        telemetry: TelemetrySnapshot,
        ram_series: Vec<f32>,
        fps_series: Vec<f32>,
        automation: AutomationStatusSnapshot,
        world: WorldSnapshot,
        recent_logs: Vec<LogEntry>,
        recent_ei_calls: Vec<ExternalInterfaceLogEntry>,
        recent_packets: Vec<XtPacket>,
        saved_replays: Vec<BattleSummary>,
        formations: Vec<FormationSpec>,
        stage_texture: Option<TextureId>,
        stage_load: StageLoad,
        login_phase: LoginPhase,
        pending_login_url: Option<String>,
        external_page: Option<ExternalPagePrompt<'static>>,
        login_status_text: String,
        toast_message: Option<String>,
    }

    impl TestFixture {
        fn rich() -> Self {
            let mut settings = AppSettings::default();
            settings.display.sidebar_collapsed = false;
            settings.accounts.push(AccountProfileSummary {
                id: "alt_01".to_owned(),
                display_name: "日常小号".to_owned(),
                notes: "土豆机挂机专用".to_owned(),
                has_saved_session: true,
                last_used_ms: 1_750_000_000_000,
                preferred_preset: PerformancePreset::Potato,
            });
            settings.strategy.exclusions = vec!["banned_boss".to_owned()];

            let hardware = HardwareProfile::from_specs(8_192, 4);
            let telemetry = TelemetrySnapshot {
                timestamp_ms: 1_750_000_001_000,
                state: EngineState::Running,
                pid: Some(4321),
                memory: MemorySample {
                    private_bytes: 512 * 1024 * 1024,
                    working_set_bytes: 620 * 1024 * 1024,
                    peak_private_bytes: 640 * 1024 * 1024,
                    peak_working_set_bytes: 710 * 1024 * 1024,
                },
                uptime_secs: 3725,
                fps: 60.0,
                swf_fps: 24.0,
                target_fps: 60,
                speed_multiplier: 2,
                headless_render_paused: false,
                frame_time_avg_ms: 16.4,
                frame_time_p95_ms: 17.8,
                frame_time_p99_ms: 19.2,
                present: Default::default(),
                ram_slope_mb_per_min: 0.4,
                ram_slope_samples: 20,
                gpu_textures: 186,
                gpu_texture_bytes: 48 * 1024 * 1024,
                gc_heap_bytes: 64 * 1024 * 1024,
                stage_width: 1920,
                stage_height: 1080,
                gpu_adapter_name: "Intel(R) UHD Graphics 620".to_owned(),
                gpu_backend: "Dx12".to_owned(),
                cache_hits: 142,
                cache_misses: 18,
                cache_bytes: 96 * 1024 * 1024,
                total_restarts: 1,
                restarts_in_window: 0,
                soft_limit_bytes: 1024 * 1024 * 1024,
                hard_limit_bytes: 1792 * 1024 * 1024,
                last_message: "引擎运行稳定".to_owned(),
                last_error: None,
            };

            let summary = analyze_battle_json(SAMPLE_REPLAY_JSON).expect("parse sample replay");

            let automation = AutomationStatusSnapshot {
                story: Default::default(),
                enabled: true,
                connected: true,
                bridge_ready: true,
                socket_connected: true,
                services_ready: true,
                busy: false,
                queued: 2,
                completed: 14,
                failed: 1,
                current: None,
                last_command: "daily.sign".to_owned(),
                last_result: "ok".to_owned(),
                last_error: None,
                recent: vec![],
                daily: DailyRunSnapshot {
                    active: true,
                    paused: false,
                    run_id: Some("run-1".to_owned()),
                    items: vec![
                        DailyItemProgress {
                            item: DailyItemId::Sign,
                            status: TaskRunStatus::Succeeded,
                            done_steps: 2,
                            total_steps: 2,
                            message: "签到成功".to_owned(),
                            attempts: 1,
                        },
                        DailyItemProgress {
                            item: DailyItemId::Rewards,
                            status: TaskRunStatus::Running,
                            done_steps: 1,
                            total_steps: 3,
                            message: "领取活跃箱子".to_owned(),
                            attempts: 1,
                        },
                        DailyItemProgress {
                            item: DailyItemId::FossilSell,
                            status: TaskRunStatus::Failed,
                            done_steps: 0,
                            total_steps: 2,
                            message: "网络超时".to_owned(),
                            attempts: 3,
                        },
                    ],
                    completed: 1,
                    failed: 1,
                    total: 12,
                },
                queue: QueueRuntimeSnapshot {
                    state: QueueRunState::Running,
                    current_stage_index: 0,
                    current_stage_name: Some("每日竞技场扫荡".to_owned()),
                    current_repeat: 2,
                    target_repeat: 5,
                    total_runs: 7,
                    total_wins: 6,
                    consecutive_failures: 0,
                    headless_active: false,
                    ride_id: None,
                    last_message: "第 3 次挑战进行中".to_owned(),
                    recovered_from_checkpoint: true,
                },
            };

            let mut world = WorldSnapshot::default();
            world.player.logged_in = true;
            world.player.nickname = Some("开心飞蛾".to_owned());
            world.active_daily_points = Some(120);
            world.last_battle = Some(summary.clone());

            let recent_logs = vec![
                LogEntry {
                    timestamp: "12:00:01".to_owned(),
                    level: LogLevel::Debug,
                    source: "swf".to_owned(),
                    message: "loaded start.swf".to_owned(),
                },
                LogEntry {
                    timestamp: "12:00:02".to_owned(),
                    level: LogLevel::Info,
                    source: "ipc".to_owned(),
                    message: "bridge ready".to_owned(),
                },
                LogEntry {
                    timestamp: "12:00:03".to_owned(),
                    level: LogLevel::Warn,
                    source: "mem".to_owned(),
                    message: "trimmed working set".to_owned(),
                },
                LogEntry {
                    timestamp: "12:00:04".to_owned(),
                    level: LogLevel::Error,
                    source: "net".to_owned(),
                    message: "transient socket timeout".to_owned(),
                },
            ];

            let recent_ei_calls = vec![
                ExternalInterfaceLogEntry {
                    timestamp_ms: 1000,
                    method: "showWebLogin".to_owned(),
                    args_summary: r#"["https://aoqi.100bt.com/login"]"#.to_owned(),
                    result_summary: "true".to_owned(),
                    handled: true,
                },
                ExternalInterfaceLogEntry {
                    timestamp_ms: 1200,
                    method: "unknownLegacyHook".to_owned(),
                    args_summary: "[]".to_owned(),
                    result_summary: "null".to_owned(),
                    handled: false,
                },
            ];

            let recent_packets = vec![
                XtPacket {
                    direction: PacketDirection::Outbound,
                    ext: "TaskExtension".to_owned(),
                    cmd: "6_0".to_owned(),
                    room_id: Some(1),
                    params: serde_json::json!({}),
                    raw_preview: r#"{"t":"xt","b":{"x":"TaskExtension","c":"6_0"}}"#.to_owned(),
                    timestamp_ms: 1000,
                },
                XtPacket {
                    direction: PacketDirection::Inbound,
                    ext: "BattleExtension".to_owned(),
                    cmd: "1019_1_0".to_owned(),
                    room_id: Some(1),
                    params: serde_json::json!({"_cmd":"1019_1_0"}),
                    raw_preview: r#"{"_cmd":"1019_1_0","ai":4807}"#.to_owned(),
                    timestamp_ms: 1500,
                },
            ];

            let formations = vec![FormationSpec {
                name: "破阵一队".to_owned(),
                tag: "boss".to_owned(),
                slots: vec![FormationSlot {
                    slot_index: 0,
                    pet_id: 2523,
                    pet_name: "希望".to_owned(),
                    power: 45_000,
                }],
                notes: "高速爆发".to_owned(),
            }];

            Self {
                settings,
                hardware,
                telemetry,
                ram_series: vec![280.0, 310.0, 360.0, 420.0, 490.0, 512.0],
                fps_series: vec![24.0, 25.0, 24.8, 25.0, 25.1, 25.0],
                automation,
                world,
                recent_logs,
                recent_ei_calls,
                recent_packets,
                saved_replays: vec![summary],
                formations,
                stage_texture: None,
                stage_load: StageLoad::Ready,
                login_phase: LoginPhase::Idle,
                pending_login_url: None,
                external_page: None,
                login_status_text: String::new(),
                toast_message: Some("配置已自动同步".to_owned()),
            }
        }

        fn run_frame(
            &mut self,
            ctx: &Context,
            app: &mut AoqiUiApp,
            raw_input: RawInput,
        ) -> UiFrameOutput {
            let mut out = UiFrameOutput::default();
            let pending = self.pending_login_url.as_deref();
            let toast = self.toast_message.as_deref();
            let login_status = self.login_status_text.as_str();

            let mut full_output = ctx.run_ui(raw_input, |ui| {
                let mut view = UiViewData {
                    settings: &mut self.settings,
                    hardware: &self.hardware,
                    telemetry: &self.telemetry,
                    ram_series: &self.ram_series,
                    fps_series: &self.fps_series,
                    automation: &self.automation,
                    world: &self.world,
                    recent_logs: &self.recent_logs,
                    recent_ei_calls: &self.recent_ei_calls,
                    recent_packets: &self.recent_packets,
                    stage_texture: self.stage_texture,
                    stage_load: self.stage_load,
                    login_phase: self.login_phase,
                    pending_login_url: pending,
                    external_page: self.external_page,
                    login_status_text: login_status,
                    saved_replays: &self.saved_replays,
                    formations: &self.formations,
                    toast_message: toast,
                };
                out = app.draw(ctx, ui, &mut view);
            });
            // Exercise full tessellation of every painted widget and acknowledge deltas.
            let _ = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
            full_output.textures_delta.clear();
            out
        }
    }

    fn default_input(w: f32, h: f32) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))),
            ..Default::default()
        }
    }

    fn click_at(pos: Pos2, w: f32, h: f32) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))),
            events: vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn install_cjk_fonts_handles_empty_and_system_fontdb_cleanly() {
        let ctx = Context::default();
        let empty_db = fontdb::Database::new();
        let report = install_cjk_fonts(&ctx, &empty_db);
        // On Windows hosts, direct fallback finds Microsoft YaHei cleanly; on non-Windows
        // minimal containers it still succeeds gracefully without panicking.
        if cfg!(windows) {
            assert!(
                report.primary_cjk_loaded,
                "expected Windows CJK fallback font to load cleanly"
            );
            assert!(!report.loaded_fonts.is_empty());
        }
    }

    #[test]
    fn all_three_themes_apply_and_render_without_panics() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();

        for theme in ThemeKind::ALL {
            fx.settings.display.theme = theme;
            let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 820.0));
            assert_eq!(app.state.applied_theme, Some(theme));
            assert!(out.stage_rect.is_some());
            assert_eq!(ThemePalette::for_theme(theme).theme, theme);
        }
    }

    #[test]
    fn dashboard_tab_renders_with_empty_single_and_multi_sparklines() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.panel_tab = PanelTab::Dashboard;

        // Multi-point series
        let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
        assert!(out.stage_rect.unwrap().width() > 300.0);

        // Edge cases: empty & single-point & NaN values must never panic
        fx.ram_series = vec![];
        fx.fps_series = vec![f32::NAN];
        let _ = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));

        fx.ram_series = vec![400.0];
        fx.fps_series = vec![30.0];
        let _ = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
    }

    #[test]
    fn daily_tab_renders_items_and_progress_cleanly() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.panel_tab = PanelTab::Daily;

        let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
        assert!(out.stage_rect.is_some());
        assert_eq!(fx.settings.daily_preset.items.len(), 12);
    }

    #[test]
    fn queue_tab_renders_stages_options_and_add_form_cleanly() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.panel_tab = PanelTab::Queue;
        app.state.show_add_stage_form = true;

        let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
        assert!(out.stage_rect.is_some());
    }

    #[test]
    fn battle_tab_renders_real_replay_inspector_and_formations() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.panel_tab = PanelTab::Battle;
        app.state.show_replay_json_import = true;
        app.state.show_add_formation_form = true;

        let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
        assert!(out.stage_rect.is_some());
        assert_eq!(fx.saved_replays[0].battle_id, 43_274_406_992);
        assert_eq!(fx.saved_replays[0].total_damage_dealt_a, 2_250_000);
    }

    #[test]
    fn accounts_tab_renders_profiles_importers_and_legacy_preferences() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.panel_tab = PanelTab::Accounts;
        fx.settings.display.pet_enabled = true;
        app.state.show_add_account_form = true;

        let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
        assert!(out.stage_rect.is_some());
    }

    #[test]
    fn diagnostics_tab_renders_all_four_subtabs_cleanly() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.panel_tab = PanelTab::Diagnostics;

        for sub in DiagnosticsSubTab::ALL {
            app.state.diag_sub_tab = sub;
            let out = fx.run_frame(&ctx, &mut app, default_input(1360.0, 840.0));
            assert!(out.stage_rect.is_some());
        }
    }

    #[test]
    fn headless_zero_fps_zen_dashboard_renders_and_emits_restore_action() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.apply_preset(PerformancePreset::HeadlessGrind);
        fx.telemetry.headless_render_paused = true;
        fx.settings.display.sidebar_collapsed = true;

        // First warm-up pass so layout rects settle
        let _ = fx.run_frame(&ctx, &mut app, default_input(1280.0, 760.0));

        // Probe the restore button area near the lower portion of the centered Zen card
        let center_x = 640.0;
        let mut restored = false;
        for y in (500..620).step_by(8) {
            let out = fx.run_frame(
                &ctx,
                &mut app,
                click_at(Pos2::new(center_x, y as f32), 1280.0, 760.0),
            );
            if out
                .actions
                .contains(&UiAction::SetHeadlessRenderPause(false))
            {
                restored = true;
                break;
            }
        }
        assert!(
            restored,
            "clicking '恢复画面渲染' in Zen dashboard must emit SetHeadlessRenderPause(false)"
        );
        assert!(!fx.settings.performance.headless_grind_0fps);
    }

    #[test]
    fn embedded_panel_fits_the_stage_and_can_expand_without_losing_login() {
        for (w, h) in [(640., 374.), (960., 560.), (1536., 896.)] {
            let stage = egui::Rect::from_min_size(egui::pos2(8., 42.), Vec2::new(w, h));
            for full in [false, true] {
                let (header, content) = stage::login_panel(stage, full);
                assert!(stage.expand(0.01).contains_rect(header.union(content)));
                assert_eq!(header.bottom(), content.top());
                assert!((content.aspect_ratio() - if full { 960. / 560. } else { 1.3 }).abs() < 0.001);
            }
        }
    }

    #[test]
    fn login_screen_blocks_white_texture_and_routes_embedded_actions() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.sidebar_collapsed = true;
        fx.world.player.logged_in = false;
        fx.stage_texture = Some(TextureId::User(5));
        fx.login_phase = LoginPhase::Requested;
        fx.pending_login_url = Some("https://aoqi.100bt.com/login/web".to_owned());
        let open = UiAction::OpenWebLogin(fx.pending_login_url.clone());
        for (phase, dx, expected) in [
            (LoginPhase::Requested, -60.0, open.clone()),
            (LoginPhase::Requested, 83.0, UiAction::CancelWebLogin),
            (LoginPhase::InProgress, 0.0, UiAction::CancelWebLogin),
            (LoginPhase::Failed, -60.0, open.clone()),
            (LoginPhase::Cancelled, -60.0, open),
            (LoginPhase::Cancelled, 83.0, UiAction::ReloadMovie),
        ] {
            fx.login_phase = phase;
            let out = fx.run_frame(&ctx, &mut app, default_input(1152.0, 710.0));
            let stage = out.stage_rect.unwrap();
            assert!(out.stage_overlay_rects.iter().any(|rect| rect.contains(stage.center())));
            let point = if phase == LoginPhase::InProgress {
                let (header, content) = stage::login_panel(stage, false);
                assert!(stage.contains_rect(content));
                assert_eq!(header.bottom(), content.top());
                header.right_center() - Vec2::new(62., 0.)
            } else {
                stage.center() + Vec2::new(dx, 88.0)
            };
            let out = fx.run_frame(&ctx, &mut app, click_at(point, 1152.0, 710.0));
            assert_eq!(out.actions, vec![expected], "{phase:?}");
            assert!(!out.stage_hovered);
        }

        fx.login_phase = LoginPhase::InProgress;
        for full in [false, true] {
            let out = fx.run_frame(&ctx, &mut app, default_input(1152., 710.));
            let (header, _) = stage::login_panel(out.stage_rect.unwrap(), full);
            let point = header.right_center() - Vec2::new(174., 0.);
            let out = fx.run_frame(&ctx, &mut app, click_at(point, 1152., 710.));
            assert!(out.actions.is_empty());
            assert_eq!(app.state.login_full_page, !full);
        }
        app.state.login_backdrop = Some(TextureId::User(8));
        fx.login_phase = LoginPhase::Requested;
        let out = fx.run_frame(&ctx, &mut app, default_input(1152.0, 710.0));
        let stage = out.stage_rect.unwrap();
        assert!(out.stage_overlay_rects.iter().any(|r| r.contains(stage.center())));
        let point = stage.center_bottom() - Vec2::new(60., stage.height() * 0.21);
        let out = fx.run_frame(&ctx, &mut app, click_at(point, 1152., 710.));
        assert!(matches!(out.actions.as_slice(), [UiAction::OpenWebLogin(Some(_))]));
        assert!(!out.stage_hovered);

        // Re-authentication must not replace a running game with the full welcome view.
        fx.world.player.logged_in = true;
        fx.login_phase = LoginPhase::Requested;
        let out = fx.run_frame(&ctx, &mut app, default_input(1152.0, 710.0));
        assert!(!out.stage_overlay_rects.iter().any(|r| r.contains(out.stage_rect.unwrap().center())));
        fx.login_phase = LoginPhase::Idle;
        let out = fx.run_frame(&ctx, &mut app, default_input(1152.0, 710.0));
        assert!(out.stage_overlay_rects.is_empty());
    }

    #[test]
    fn external_link_banner_waits_for_user_and_only_blocks_its_own_area() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.sidebar_collapsed = true;
        fx.stage_texture = Some(TextureId::User(8));
        fx.external_page = Some(ExternalPagePrompt {
            origin: "https://pay.100bt.com", label: "充值页面", id: 9,
        });
        for (dx, accept) in [(46.0, false), (150.0, true)] {
            let out = fx.run_frame(&ctx, &mut app, default_input(960.0, 598.0));
            assert!(out.actions.is_empty());
            assert_eq!(out.stage_overlay_rects.len(), 1);
            let banner = out.stage_overlay_rects[0];
            assert!(!banner.contains(out.stage_rect.unwrap().center()));
            let input = click_at(banner.right_center() - Vec2::new(dx, 0.0), 960.0, 598.0);
            let out = fx.run_frame(&ctx, &mut app, input);
            assert_eq!(out.actions, vec![UiAction::RespondToExternalPage { id: 9, accept }]);
            assert!(!out.stage_hovered);
        }
    }

    #[test]
    fn load_and_failure_screens_offer_real_retry_even_with_allocated_texture() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.sidebar_collapsed = true;
        fx.stage_texture = Some(TextureId::User(8));
        for (state, action) in [
            (StageLoad::Loading, UiAction::ReloadMovie),
            (StageLoad::Failed, UiAction::ReloadMovie),
            (StageLoad::Stopped, UiAction::StartEngine),
        ] {
            fx.stage_load = state;
            let out = fx.run_frame(&ctx, &mut app, default_input(960.0, 598.0));
            let stage = out.stage_rect.unwrap();
            let point = stage.center() + Vec2::new(0.0, 88.0);
            assert!(out.stage_overlay_rects.iter().any(|r| r.contains(point)));
            let out = fx.run_frame(&ctx, &mut app, click_at(point, 960.0, 598.0));
            assert_eq!(out.actions, vec![action], "{state:?}");
        }
    }

    #[test]
    fn stage_rect_preserves_960x560_aspect_ratio_and_renders_live_texture() {
        let avail = Rect::from_min_size(Pos2::new(0.0, 46.0), Vec2::new(1000.0, 700.0));
        let fitted = compute_stage_rect(avail, false);
        let ratio = fitted.width() / fitted.height();
        assert!(
            (ratio - STAGE_ASPECT_RATIO).abs() < 0.01,
            "expected aspect ~{STAGE_ASPECT_RATIO}, got {ratio}"
        );

        let filled = compute_stage_rect(avail, true);
        assert!(filled.width() > 980.0 && filled.height() > 680.0);

        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.stage_texture = Some(TextureId::Managed(42));
        fx.settings.display.sidebar_collapsed = true;

        // First frame to allocate stage_rect
        let out1 = fx.run_frame(&ctx, &mut app, default_input(1200.0, 760.0));
        let stage_rect = out1.stage_rect.expect("stage_rect must be reported");

        // Second frame with pointer over stage center -> stage_hovered must be true!
        let hover_input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 760.0))),
            events: vec![Event::PointerMoved(stage_rect.center())],
            ..Default::default()
        };
        let out2 = fx.run_frame(&ctx, &mut app, hover_input);
        assert!(out2.stage_hovered, "pointer over live Flash texture must report stage_hovered=true");
    }

    #[test]
    fn default_and_minimum_width_keep_all_core_toolbar_actions_reachable() {
        for (w, h) in [(1152.0, 710.0), (960.0, 598.0)] {
            let ctx = Context::default();
            install_cjk_fonts(&ctx, &fontdb::Database::new());
            let mut app = AoqiUiApp::new();
            app.state.detached_control_window = true;
            let mut fx = TestFixture::rich();
            fx.stage_texture = Some(TextureId::User(8));
            fx.world.player.nickname = Some("一二三四五六七八九十".repeat(12));
            fx.run_frame(&ctx, &mut app, default_input(w, h));
            let mut actions = Vec::new();
            for x in ((w as usize - 550)..(w as usize)).step_by(17) {
                let out = fx.run_frame(&ctx, &mut app, click_at(Pos2::new(x as f32, 19.0), w, h));
                actions.extend(out.actions);
                assert!(ctx.globally_used_rect().width() <= w + 1.0);
            }
            assert!(actions.contains(&UiAction::ReloadMovie));
            assert!(actions.contains(&UiAction::ClearLoadingSpinner));
            assert!(actions.contains(&UiAction::CaptureScreenshot));
            assert!(actions.contains(&UiAction::ToggleFullscreen1080p));
            assert!(actions.contains(&UiAction::ToggleSidebar));
            assert!(actions.iter().any(|a| matches!(a, UiAction::SetTopmost(_))));
            assert!(actions.iter().any(|a| matches!(a, UiAction::SetHeadlessRenderPause(_))));
            assert!(actions.iter().any(|a| matches!(a, UiAction::SetMuted(_))));
            assert!(actions.iter().any(|a| matches!(a, UiAction::SetTheme(_))));
        }
    }

    #[test]
    fn topbar_clicks_emit_preset_screenshot_theme_and_sidebar_actions() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.performance.preset = PerformancePreset::Balanced;

        // Warm-up frame
        let _ = fx.run_frame(&ctx, &mut app, default_input(1440.0, 820.0));

        let mut saw_preset = false;
        let mut saw_screenshot = false;
        let mut saw_theme = false;
        let mut saw_sidebar = false;
        let mut saw_fullscreen = false;

        // Sweep clicks across topbar vertical center (y = 23.0)
        for x in (260..1430).step_by(24) {
            let out = fx.run_frame(
                &ctx,
                &mut app,
                click_at(Pos2::new(x as f32, 23.0), 1440.0, 820.0),
            );
            for act in out.actions {
                match act {
                    UiAction::ApplyPreset(_) => saw_preset = true,
                    UiAction::CaptureScreenshot => saw_screenshot = true,
                    UiAction::SetTheme(_) => saw_theme = true,
                    UiAction::ToggleSidebar => saw_sidebar = true,
                    UiAction::ToggleFullscreen1080p => saw_fullscreen = true,
                    _ => {}
                }
            }
        }

        assert!(saw_preset, "expected ApplyPreset action from topbar");
        assert!(saw_screenshot, "expected CaptureScreenshot action from topbar");
        assert!(saw_theme, "expected SetTheme action from topbar");
        assert!(saw_sidebar, "expected ToggleSidebar action from topbar");
        assert!(saw_fullscreen, "expected ToggleFullscreen1080p action from topbar");
    }

    #[test]
    fn fullscreen_cinema_hides_chrome_uses_zero_padding_and_exit_chip_restores() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        assert_eq!(compute_stage_rect_with_padding(screen, true, 0.0), screen);
        let fitted = compute_stage_rect_with_padding(screen, false, 0.0);
        assert!((fitted.height() - 1080.0).abs() < 0.01);
        assert!((fitted.width() / fitted.height() - STAGE_ASPECT_RATIO).abs() < 0.01);

        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.stage_texture = Some(TextureId::Managed(7));
        app.state.fullscreen_cinema = true;
        app.state.stage_fill_mode = true;

        // Fullscreen cinema must hide topbar & sidebar so stage fills 100% of 1920x1080
        let out = fx.run_frame(&ctx, &mut app, default_input(1920.0, 1080.0));
        let stage_rect = out.stage_rect.expect("stage_rect must be present");
        assert!((stage_rect.min.x - 0.0).abs() < 0.5);
        assert!((stage_rect.min.y - 0.0).abs() < 0.5);
        assert!((stage_rect.width() - 1920.0).abs() < 0.5);
        assert!((stage_rect.height() - 1080.0).abs() < 0.5);

        // Hover over top-right exit chip ("退出 1080P (F11)") then click to exit fullscreen
        let exit_pos = Pos2::new(1920.0 - 76.0, 22.0);
        let hover_out = fx.run_frame(
            &ctx,
            &mut app,
            RawInput {
                screen_rect: Some(screen),
                events: vec![Event::PointerMoved(exit_pos)],
                ..Default::default()
            },
        );
        assert!(!hover_out.stage_hovered, "hovering exit chip must not pass hover to Flash stage");

        let click_out = fx.run_frame(&ctx, &mut app, click_at(exit_pos, 1920.0, 1080.0));
        assert!(
            click_out.actions.contains(&UiAction::ToggleFullscreen1080p),
            "clicking exit chip must emit ToggleFullscreen1080p"
        );
        assert!(!app.state.fullscreen_cinema);
    }

    #[test]
    fn stage_enhance_badge_formats_hd_cas_and_frame_interp_combinations() {
        assert_eq!(
            format_stage_enhance_badge(1920, 1080, true, 1, 60).as_deref(),
            Some("1920×1080 · CAS · 60帧")
        );
        assert_eq!(
            format_stage_enhance_badge(1920, 1080, false, 0, 60).as_deref(),
            Some("1920×1080")
        );
        assert_eq!(
            format_stage_enhance_badge(960, 560, true, 2, 60).as_deref(),
            Some("960×560 · CAS · 60帧·高动态")
        );
        assert_eq!(format_stage_enhance_badge(960, 560, false, 0, 60), None);
    }

    #[test]
    fn dashboard_submetrics_and_enhance_frame_interp_controls_emit_actions() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        app.state.dev_mode = true;
        fx.settings.display.panel_tab = PanelTab::Dashboard;
        fx.settings.display.enhance = true;
        fx.settings.display.frame_interp = 1;

        // Exercise both stable (<= 2.0) and elevated (> 2.0) RAM slope rendering
        fx.telemetry.ram_slope_mb_per_min = 0.5;
        let _ = fx.run_frame(&ctx, &mut app, default_input(1440.0, 1400.0));
        fx.telemetry.ram_slope_mb_per_min = 4.2;
        let _ = fx.run_frame(&ctx, &mut app, default_input(1440.0, 1400.0));

        // Sweep clicks over the Low-Spec Turbo & Graphics card inside the right sidebar
        // to toggle CAS enhance and switch frame_interp modes
        let mut saw_enhance = false;
        let mut saw_frame_interp = false;
        for y in (520..1260).step_by(12) {
            for x in [1150.0_f32, 1240.0, 1340.0] {
                let out = fx.run_frame(
                    &ctx,
                    &mut app,
                    click_at(Pos2::new(x, y as f32), 1440.0, 1400.0),
                );
                for act in out.actions {
                    match act {
                        UiAction::SetEnhance(_) => saw_enhance = true,
                        UiAction::SetFrameInterp(_) => saw_frame_interp = true,
                        _ => {}
                    }
                }
                if saw_enhance && saw_frame_interp {
                    break;
                }
            }
            if saw_enhance && saw_frame_interp {
                break;
            }
        }
        assert!(saw_enhance, "expected SetEnhance action from dashboard CAS toggle");
        assert!(
            saw_frame_interp,
            "expected SetFrameInterp action from dashboard 60fps interp selector"
        );
    }

    #[test]
    fn narrow_window_and_collapsed_sidebar_render_without_overflow_panics() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();

        for tab in PanelTab::ALL {
            fx.settings.display.panel_tab = tab;
            fx.settings.display.sidebar_collapsed = false;
            let _ = fx.run_frame(&ctx, &mut app, default_input(800.0, 520.0));
        }

        for w in [980.0_f32, 1180.0, 1280.0, 1440.0] {
            fx.settings.display.sidebar_collapsed = false;
            let out = fx.run_frame(&ctx, &mut app, default_input(w, 720.0));
            assert!(out.stage_rect.is_some());
        }

        fx.settings.display.sidebar_collapsed = true;
        let out = fx.run_frame(&ctx, &mut app, default_input(640.0, 420.0));
        assert!(out.stage_rect.is_some());
    }

    #[test]
    fn stage_rect_snaps_to_exact_physical_pixels_across_hidpi_scales() {
        let raw = Rect::from_min_max(Pos2::new(6.37, 52.83), Pos2::new(974.61, 617.44));
        for ppp in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let snapped = snap_rect_to_physical_pixels(raw, ppp);
            assert!((snapped.min.x * ppp - (snapped.min.x * ppp).round()).abs() < 1e-4);
            assert!((snapped.min.y * ppp - (snapped.min.y * ppp).round()).abs() < 1e-4);
            assert!((snapped.max.x * ppp - (snapped.max.x * ppp).round()).abs() < 1e-4);
            assert!((snapped.max.y * ppp - (snapped.max.y * ppp).round()).abs() < 1e-4);
        }
    }

    #[test]
    fn all_tabs_stay_within_sidebar_bounds_without_clipping_stage() {
        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.sidebar_collapsed = false;
        let win_w = 1280.0_f32;
        let win_h = 720.0_f32;

        // 1. Consumer release mode (2 core entries): legacy Dashboard/Diagnostics auto-normalize to Daily
        app.state.dev_mode = false;
        fx.settings.display.panel_tab = PanelTab::Dashboard;
        let _ = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
        assert_eq!(fx.settings.display.panel_tab, PanelTab::Daily);
        fx.settings.display.panel_tab = PanelTab::Diagnostics;
        let _ = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
        assert_eq!(fx.settings.display.panel_tab, PanelTab::Daily);

        for tab in [
            PanelTab::Daily,
            PanelTab::Queue,
            PanelTab::Battle,
            PanelTab::Accounts,
        ] {
            fx.settings.display.panel_tab = tab;
            if tab == PanelTab::Queue {
                app.state.show_add_stage_form = true;
            }
            for _ in 0..3 {
                let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                let stage = out.stage_rect.expect("stage rect present");
                assert!(
                    app.state.sidebar_width <= 381.0,
                    "consumer tab {tab:?} blew out sidebar width to {}",
                    app.state.sidebar_width
                );
                assert!(
                    stage.max.x <= win_w - 295.0,
                    "consumer tab {tab:?} overlapped stage (stage.max.x={}, sidebar_w={})",
                    stage.max.x,
                    app.state.sidebar_width
                );
            }
        }

        // 2. Developer mode (all 6 tabs + 4 diagnostic subtabs)
        app.state.dev_mode = true;
        for tab in PanelTab::ALL {
            fx.settings.display.panel_tab = tab;
            if tab == PanelTab::Queue {
                app.state.show_add_stage_form = true;
            }
            if tab == PanelTab::Diagnostics {
                for sub in DiagnosticsSubTab::ALL {
                    app.state.diag_sub_tab = sub;
                    for _ in 0..3 {
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        let stage = out.stage_rect.expect("stage rect present");
                        assert!(
                            app.state.sidebar_width <= 381.0,
                            "tab {tab:?}/{sub:?} blew out sidebar width to {}",
                            app.state.sidebar_width
                        );
                        assert!(
                            stage.max.x <= win_w - 295.0,
                            "tab {tab:?}/{sub:?} overlapped stage (stage.max.x={}, sidebar_w={})",
                            stage.max.x,
                            app.state.sidebar_width
                        );
                    }
                }
            } else {
                for _ in 0..3 {
                    let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                    let stage = out.stage_rect.expect("stage rect present");
                    assert!(
                        app.state.sidebar_width <= 381.0,
                        "tab {tab:?} blew out sidebar width to {}",
                        app.state.sidebar_width
                    );
                    assert!(
                        stage.max.x <= win_w - 295.0,
                        "tab {tab:?} overlapped stage (stage.max.x={}, sidebar_w={})",
                        stage.max.x,
                        app.state.sidebar_width
                    );
                }
            }
        }
    }

    #[test]
    fn accounts_display_card_renders_720p_to_4k_and_30_to_120fps_cleanly() {
        use aoqi_protocol::{
            DisplaySpec, FrameRateTarget, GpuClass, GpuInfoSummary, GpuTier, GpuVendor,
            ResolutionTarget,
        };

        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.hardware = HardwareProfile::with_gpu_and_display(
            16_384,
            12,
            GpuInfoSummary {
                vendor: GpuVendor::Intel,
                class: GpuClass::Integrated,
                tier: GpuTier::MainstreamIgpu,
                vendor_id: 0x8086,
                name: "Intel(R) Iris(R) Xe Graphics".to_owned(),
                backend: "Vulkan".to_owned(),
            },
            DisplaySpec {
                width: 2560,
                height: 1440,
                refresh_hz: 144,
            },
        );
        fx.settings.display.panel_tab = PanelTab::Accounts;
        fx.settings.display.sidebar_collapsed = false;
        fx.settings.performance.resolution = ResolutionTarget::P1440;
        fx.settings.performance.fps_target = FrameRateTarget::Fps90;

        for _ in 0..3 {
            let out = fx.run_frame(&ctx, &mut app, default_input(1280.0, 760.0));
            assert!(out.stage_rect.is_some());
            assert!(app.state.sidebar_width <= 381.0);
        }
    }

    #[test]
    fn all_eight_mypura_tabs_and_every_subtab_render_cleanly_within_bounds() {
        use crate::state::{
            ActivitySubTab, DailySubTab, GrindSubTab, LineupSubTab, ResourceSubTab, StoryFilter,
        };

        let ctx = Context::default();
        let mut app = AoqiUiApp::new();
        let mut fx = TestFixture::rich();
        fx.settings.display.sidebar_collapsed = false;
        app.state.dev_mode = false;

        let (win_w, win_h) = (1280.0, 760.0);
        for tab in PanelTab::CONSUMER_EIGHT {
            fx.settings.display.panel_tab = tab;
            match tab {
                PanelTab::Resources => {
                    for sub in ResourceSubTab::ALL {
                        app.state.resource_sub_tab = sub;
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        assert!(out.stage_rect.is_some());
                        assert!(app.state.sidebar_width <= 381.0);
                    }
                }
                PanelTab::Daily => {
                    for sub in DailySubTab::ALL {
                        app.state.daily_sub_tab = sub;
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        assert!(out.stage_rect.is_some());
                        assert!(app.state.sidebar_width <= 381.0);
                    }
                }
                PanelTab::Queue => {
                    for sub in GrindSubTab::ALL {
                        app.state.grind_sub_tab = sub;
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        assert!(out.stage_rect.is_some());
                        assert!(app.state.sidebar_width <= 381.0);
                    }
                }
                PanelTab::Activity => {
                    for sub in ActivitySubTab::ALL {
                        app.state.activity_sub_tab = sub;
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        assert!(out.stage_rect.is_some());
                        assert!(app.state.sidebar_width <= 381.0);
                    }
                }
                PanelTab::Battle => {
                    for sub in LineupSubTab::ALL {
                        app.state.lineup_sub_tab = sub;
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        assert!(out.stage_rect.is_some());
                        assert!(app.state.sidebar_width <= 381.0);
                    }
                }
                PanelTab::Story => {
                    for f in StoryFilter::ALL {
                        app.state.story_filter = f;
                        let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                        assert!(out.stage_rect.is_some());
                        assert!(app.state.sidebar_width <= 381.0);
                    }
                }
                _ => {
                    let out = fx.run_frame(&ctx, &mut app, default_input(win_w, win_h));
                    assert!(out.stage_rect.is_some());
                    assert!(app.state.sidebar_width <= 381.0);
                }
            }
        }
    }

    fn tool_frame(
        tool_ctx: &Context,
        fx: &mut TestFixture,
        app: &mut AoqiUiApp,
        input: RawInput,
    ) -> (egui::FullOutput, Vec<UiAction>) {
        let mut actions = Vec::new();
        let pending = fx.pending_login_url.as_deref();
        let toast = fx.toast_message.as_deref();
        let login_status = fx.login_status_text.as_str();
        let mut full_output = tool_ctx.run_ui(input, |ui| {
            let mut view = UiViewData {
                settings: &mut fx.settings,
                hardware: &fx.hardware,
                telemetry: &fx.telemetry,
                ram_series: &fx.ram_series,
                fps_series: &fx.fps_series,
                automation: &fx.automation,
                world: &fx.world,
                recent_logs: &fx.recent_logs,
                recent_ei_calls: &fx.recent_ei_calls,
                recent_packets: &fx.recent_packets,
                stage_texture: None,
                stage_load: fx.stage_load,
                login_phase: fx.login_phase,
                pending_login_url: pending,
                external_page: fx.external_page,
                login_status_text: login_status,
                saved_replays: &fx.saved_replays,
                formations: &fx.formations,
                toast_message: toast,
            };
            actions = app.draw_control_window(tool_ctx, ui, &mut view);
        });
        full_output.textures_delta.clear();
        (full_output, actions)
    }

    #[test]
    fn lineup_and_ride_controls_emit_only_requested_actions() {
        for (tab, label, expected) in [
            (PanelTab::Queue, "已耗尽 · 补 1 份", UiAction::ChargeRide { ride_id: 77, count: 1 }),
            (PanelTab::Other, "补 2 份", UiAction::ChargeRide { ride_id: 77, count: 2 }),
            (PanelTab::Battle, "记录进化前阵容", UiAction::RecordBeforeEvolution),
            (PanelTab::Battle, "读取并核对变化", UiAction::CompareAfterEvolution),
        ] {
            let ctx = Context::default();
            let mut app = AoqiUiApp::new();
            let mut fx = TestFixture::rich();
            fx.settings.display.panel_tab = tab;
            fx.automation.queue.state = QueueRunState::Failed;
            fx.automation.queue.ride_id = Some(77);
            fx.world.rides.insert(77, if tab == PanelTab::Queue { 0 } else { 480 });
            std::sync::Arc::make_mut(&mut fx.world.ride_stock).materials.insert(77, 2);
            std::sync::Arc::make_mut(&mut fx.world.ride_recipes).insert(2, aoqi_protocol::ride::Recipe {
                mount: 2, title: "灵骑".into(), exp: 200_000, material: 1, cards: 1, battles: 10, ceiling: 500,
            });
            fx.world.rides_observed_ms = aoqi_telemetry::unix_millis();
            app.state.ride_selected_id = 77;
            app.state.detached_control_window = true;
            app.state.lineup_sub_tab = crate::state::LineupSubTab::Manage;
            if expected == UiAction::CompareAfterEvolution {
                app.state.evolution_record = Some("1 位 #42".into());
            }
            let (w, h) = (424., 1300.);
            let _ = tool_frame(&ctx, &mut fx, &mut app, default_input(w, h));
            let (out, actions) = tool_frame(&ctx, &mut fx, &mut app, default_input(w, h));
            assert!(actions.is_empty());
            let pos = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    let point = t.visual_bounding_rect().center();
                    s.clip_rect.contains(point).then_some(point)
                }
                _ => None,
            }).unwrap_or_else(|| panic!("{tab:?} missing {label}"));
            let (_, actions) = tool_frame(&ctx, &mut fx, &mut app, click_at(pos, w, h));
            assert_eq!(actions, vec![expected]);
        }
    }

    #[test]
    fn detached_controls_dispatch_the_intended_action_on_all_eight_tabs() {
        for (tab, label) in [
            (PanelTab::Accounts, "按配置自动优化"),
            (PanelTab::Resources, "刷新"),
            (PanelTab::Daily, "设为预选"),
            (PanelTab::Queue, "恢复断点"),
            (PanelTab::Activity, "加入刷关队列"),
            (PanelTab::Battle, "应用此阵型"),
            (PanelTab::Story, "刷新"),
            (PanelTab::Other, "刷新灵骑"),
        ] {
            let ctx = Context::default();
            let mut app = AoqiUiApp::new();
            let mut fx = TestFixture::rich();
            fx.settings.display.panel_tab = tab;
            fx.automation = AutomationStatusSnapshot { socket_connected: true, ..Default::default() };
            app.state.detached_control_window = true;
            let preview = fx.formations[0].clone();
            app.state.parsed_formation_preview = Some(preview.clone());
            let (w, h) = (424., 710.);
            let _ = tool_frame(&ctx, &mut fx, &mut app, default_input(w, h));
            let (out, _) = tool_frame(&ctx, &mut fx, &mut app, default_input(w, h));
            let point = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let pos = text.visual_bounding_rect().center();
                    shape.clip_rect.contains(pos).then_some(pos)
                }
                _ => None,
            }).unwrap_or_else(|| panic!("{tab:?} missing visible button {label}"));
            let (_, actions) = tool_frame(&ctx, &mut fx, &mut app, click_at(point, w, h));
            assert_eq!(actions.len(), 1, "{tab:?} {label} {actions:?}");
            let expected = match tab {
                PanelTab::Accounts => UiAction::AutoTuneForHardware,
                PanelTab::Resources => UiAction::RefreshResources,
                PanelTab::Daily => UiAction::SaveDailyPreset,
                PanelTab::Queue => UiAction::RecoverQueueCheckpoint,
                PanelTab::Activity => {
                    assert!(matches!(&actions[0], UiAction::EnqueueActivityStage { id, ext, cmd, .. }
                        if !id.is_empty() && !ext.is_empty() && !cmd.is_empty()));
                    continue;
                }
                PanelTab::Battle => UiAction::ApplyPreview { spec: preview, chain: false },
                PanelTab::Story => UiAction::RefreshStoryTasks,
                PanelTab::Other => UiAction::RefreshRides,
                _ => unreachable!(),
            };
            assert_eq!(actions[0], expected);
        }
    }

    #[test]
    fn detached_game_window_is_borderless_edge_to_edge_and_all_eight_tabs_never_deform() {
        use crate::state::{
            ActivitySubTab, DailySubTab, GrindSubTab, LineupSubTab, ResourceSubTab, StoryFilter,
        };

        // 1. Detached main game window: 1152x710 (exact 960:560 + 38px topbar) must render
        // edge-to-edge with ZERO side/bottom padding and ZERO embedded sidebar!
        let game_ctx = Context::default();
        let mut app = AoqiUiApp::new();
        app.state.detached_control_window = true;
        let mut fx = TestFixture::rich();
        fx.stage_texture = Some(TextureId::Managed(9));
        fx.settings.display.sidebar_collapsed = false;

        let out = fx.run_frame(&game_ctx, &mut app, default_input(1152.0, 710.0));
        let stage = out.stage_rect.expect("stage_rect must be present");
        assert!(
            stage.min.x <= 0.5 && (stage.max.x - 1152.0).abs() <= 1.0,
            "detached game stage must fill left-to-right edge-to-edge: {stage:?}"
        );
        assert!(
            (stage.min.y - TOPBAR_HEIGHT).abs() <= 1.0 && (stage.max.y - 710.0).abs() <= 1.0,
            "detached game stage must fill directly beneath topbar to bottom edge: {stage:?}"
        );

        // 2. Detached standalone Automation Control Window: at BOTH default (424x710) and
        // minimum (396x620) sizes across ALL 8 tabs and EVERY sub-tab must NEVER overflow
        // horizontally (0.0 px width deformation!).
        for (tool_w, tool_h) in [(424.0_f32, 710.0_f32), (396.0_f32, 620.0_f32)] {
            let tool_ctx = Context::default();
            let run_tool = |fx: &mut TestFixture, app: &mut AoqiUiApp| -> f32 {
                let (mut full_output, _) = tool_frame(&tool_ctx, fx, app, default_input(tool_w, tool_h));
                let _ = tool_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
                full_output.textures_delta.clear();
                tool_ctx.globally_used_rect().width()
            };

            let mut baseline_w: Option<f32> = None;
            for tab in PanelTab::CONSUMER_EIGHT {
                fx.settings.display.panel_tab = tab;
                let mut check = |label: &str, fx: &mut TestFixture, app: &mut AoqiUiApp| {
                    // Warm up 2 frames so egui layout settles
                    let _ = run_tool(fx, app);
                    let used_w = run_tool(fx, app);
                    assert!(
                        used_w <= tool_w + 1.0,
                        "detached control window ({tool_w}x{tool_h}) tab {label} overflowed width ({used_w:.1} > {tool_w:.1})"
                    );
                    if let Some(base) = baseline_w {
                        assert!(
                            (used_w - base).abs() <= 1.0,
                            "detached control window ({tool_w}x{tool_h}) tab {label} shifted width ({used_w:.1} vs baseline {base:.1})"
                        );
                    } else {
                        baseline_w = Some(used_w);
                    }
                };
                match tab {
                    PanelTab::Resources => {
                        for sub in ResourceSubTab::ALL {
                            app.state.resource_sub_tab = sub;
                            check(&format!("Resources/{sub:?}"), &mut fx, &mut app);
                        }
                    }
                    PanelTab::Daily => {
                        for sub in DailySubTab::ALL {
                            app.state.daily_sub_tab = sub;
                            check(&format!("Daily/{sub:?}"), &mut fx, &mut app);
                        }
                    }
                    PanelTab::Queue => {
                        for sub in GrindSubTab::ALL {
                            app.state.grind_sub_tab = sub;
                            check(&format!("Queue/{sub:?}"), &mut fx, &mut app);
                        }
                    }
                    PanelTab::Activity => {
                        for sub in ActivitySubTab::ALL {
                            app.state.activity_sub_tab = sub;
                            check(&format!("Activity/{sub:?}"), &mut fx, &mut app);
                        }
                    }
                    PanelTab::Battle => {
                        for sub in LineupSubTab::ALL {
                            app.state.lineup_sub_tab = sub;
                            check(&format!("Battle/{sub:?}"), &mut fx, &mut app);
                        }
                    }
                    PanelTab::Story => {
                        for f in StoryFilter::ALL {
                            app.state.story_filter = f;
                            check(&format!("Story/{f:?}"), &mut fx, &mut app);
                        }
                    }
                    _ => check(&format!("{tab:?}"), &mut fx, &mut app),
                }
            }
        }
    }
}
