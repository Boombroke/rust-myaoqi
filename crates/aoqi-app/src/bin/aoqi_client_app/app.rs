//! Unified single-GPU `winit 0.30` + `wgpu 30` + `egui 0.38.1` + `AoqiFlashEngine`
//! event loop and runtime state for `aoqi-client`.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use super::profile::{bind_session, ProfileLease};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use aoqi_auth::{account_session_path, CookieJarStore, EmbeddedLoginSession};
use aoqi_automation::{AutomationHub, QueueDirective, ReplayStore};
use aoqi_cache::AssetCache;
use aoqi_compat::{AoqiHostBridge, PacketTap, PatchManifest};
use aoqi_config::{
    detect_primary_display, sanitize_account_id, AppSettings, HardwareProfile, RuntimePaths,
};
use aoqi_engine::{
    load_chinese_font_database, select_wgpu_descriptors_with_info, AoqiFlashEngine,
    EngineLaunchConfig,
};
use aoqi_ipc::{generate_session_token, EngineEvent, IpcServer};
use aoqi_protocol::{
    AccountProfileSummary, BattleSummary, DisplaySpec, EngineState, FormationSpec, FrameRateTarget,
    GpuTier, MemorySample, PerformancePreset, QueueRunState, ResolutionTarget, TelemetrySnapshot,
    XtPacket,
};
use aoqi_telemetry::{unix_millis, LogLevel, Logger, TelemetryHistory};
use aoqi_ui::fonts::install_cjk_fonts;
use aoqi_ui::theme::{apply_theme, ThemePalette};
use aoqi_ui::{AoqiUiApp, LoginPhase, StageLoad, UiFrameOutput, UiViewData};
use ruffle_core::events::{ImeEvent, PlayerEvent};
use ruffle_render_wgpu::descriptors::Descriptors;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, Modifiers, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowAttributes, WindowId, WindowLevel};

use super::capture::capture_composite_png;
use super::external_page::ExternalPage;
#[path = "window_scale.rs"]
mod window_scale;
#[path = "frame_pacing.rs"]
mod frame_pacing;
use window_scale::WindowSizing;
use super::input::{
    ruffle_cursor_to_egui, window_pos_to_stage, window_pos_to_stage_clamped,
    winit_input_to_ruffle_key_descriptor, winit_mouse_button_to_ruffle,
    winit_to_ruffle_text_control, winit_wheel_to_ruffle,
};
use super::{
    parse_preset, parse_smoke_click, parse_smoke_size, parse_smoke_snap, parse_smoke_xt,
    parse_tab, parse_theme, ClientLaunchArgs, SmokeConfig, SmokeSidebarToggle,
};

// Immersive game-first main window: 1152x672 (exact 960:560 game aspect) + 38px slim topbar.
// With the automation console detached into its own OS window, the game renders edge-to-edge
// on left, right, and bottom with ZERO borders, ZERO padding, and ZERO letterbox bars.
const DEFAULT_WINDOW_WIDTH: f64 = 1152.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 710.0;
const MIN_WINDOW_WIDTH: f64 = 960.0;
const MIN_WINDOW_HEIGHT: f64 = 598.0;
const TOOL_WINDOW_WIDTH: f64 = 424.0;
const TOOL_WINDOW_HEIGHT: f64 = 710.0;
const TOOL_WINDOW_MIN_WIDTH: f64 = 396.0;
const TOOL_WINDOW_MIN_HEIGHT: f64 = 520.0;
const TOOL_WINDOW_IDLE_REFRESH: Duration = Duration::from_millis(250);
const TOAST_TTL: Duration = Duration::from_secs(4);
const TELEMETRY_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30);
const HEADLESS_UI_REFRESH: Duration = Duration::from_millis(250);
const DIAG_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const STAGE_MOUSE_COALESCE_INTERVAL: Duration = Duration::from_millis(4);
const MAX_SAVED_REPLAYS_IN_UI: usize = 48;

/// Bootstraps all services and runs the unified `winit` event loop.
pub fn run_client(args: ClientLaunchArgs) -> anyhow::Result<()> {
    aoqi_win32::set_process_dpi_aware();

    let paths = RuntimePaths::discover(args.root.clone())
        .context("failed to discover Aoqi runtime directory")?;
    paths
        .ensure_base_dirs()
        .context("failed to initialize runtime directories")?;

    let (mut settings, created) =
        AppSettings::load_or_create(&paths).context("failed to load or create settings.toml")?;
    let hardware = HardwareProfile::detect();

    // Apply optional CLI account/preset/resolution/fps/URL/smoke overrides in memory.
    if let Some(ref account_raw) = args.account {
        let acc_id = sanitize_account_id(account_raw);
        if !settings.accounts.iter().any(|a| a.id == acc_id) {
            settings.accounts.push(AccountProfileSummary {
                id: acc_id.clone(),
                display_name: account_raw.trim().to_owned(),
                notes: "命令行指定账号".to_owned(),
                has_saved_session: false,
                last_used_ms: unix_millis(),
                preferred_preset: settings.performance.preset,
            });
        }
        settings.active_account_id = acc_id;
    }

    let (profile, paths) = ProfileLease::open(&paths, &mut settings, args.account.is_some())?;
    let cli_preset_override = args.preset.as_deref().and_then(parse_preset);
    if let Some(preset) = cli_preset_override {
        settings.apply_preset(preset);
    }

    let cli_resolution_override = args
        .resolution
        .as_deref()
        .and_then(ResolutionTarget::from_cli_str);
    if let Some(res) = cli_resolution_override {
        settings.performance.resolution = res;
    }

    let cli_fps_override = args.fps.as_deref().and_then(FrameRateTarget::from_cli_str);
    if let Some(fps_t) = cli_fps_override {
        settings.performance.fps_target = fps_t;
        if let Some(fps_val) = fps_t.as_fps() {
            settings.performance.target_fps = fps_val;
            if fps_val >= 90 && settings.display.frame_interp == 0 {
                settings.display.frame_interp = 1;
            }
        }
    }

    if let Some(ref swf_url) = args.swf_url {
        if !swf_url.trim().is_empty() {
            settings.engine.swf_url = swf_url.trim().to_owned();
        }
    }

    if let Some(ref tab_raw) = args.smoke_tab {
        if let Some(tab) = parse_tab(tab_raw) {
            settings.display.panel_tab = tab;
            settings.display.sidebar_collapsed = false;
        }
    }

    if let Some(ref theme_raw) = args.smoke_theme {
        if let Some(theme) = parse_theme(theme_raw) {
            settings.display.theme = theme;
        }
    }

    if args.smoke_headless {
        settings.apply_preset(PerformancePreset::HeadlessGrind);
    }

    if let Some(ref power_raw) = args.gpu_power {
        match power_raw.trim().to_ascii_lowercase().as_str() {
            "low" | "igpu" | "eco" => settings.performance.low_power_gpu = true,
            "high" | "dgpu" | "perf" => settings.performance.low_power_gpu = false,
            _ => {}
        }
    }

    if let Some(ref backend_raw) = args.backend {
        match backend_raw.trim().to_ascii_lowercase().as_str() {
            "auto" => settings.performance.graphics_backend = aoqi_protocol::GraphicsBackendPref::Auto,
            "vulkan" | "vk" => settings.performance.graphics_backend = aoqi_protocol::GraphicsBackendPref::Vulkan,
            "dx12" | "d3d12" => settings.performance.graphics_backend = aoqi_protocol::GraphicsBackendPref::Dx12,
            "opengl" | "gl" => settings.performance.graphics_backend = aoqi_protocol::GraphicsBackendPref::OpenGl,
            "software" | "warp" => settings.performance.graphics_backend = aoqi_protocol::GraphicsBackendPref::Software,
            _ => {}
        }
    }

    settings.normalize();

    let logger = Logger::new(&paths.logs_dir, settings.log_max_mb)
        .unwrap_or_else(|_| Logger::in_memory());
    logger.log_src(
        LogLevel::Info,
        "startup",
        format!(
            "aoqi-client 启动 | root={} | account={} | preset={:?} | first_run={created}",
            paths.root.display(),
            settings.active_account_id,
            settings.performance.preset
        ),
    );
    logger.log_src(LogLevel::Info, "hardware", hardware.summary_zh());
    for warning in &settings.warnings {
        logger.log_src(LogLevel::Warn, "config", warning);
    }

    let telemetry_history = TelemetryHistory::new();
    if settings.memory_csv && crate::perf_xray_enabled() {
        if let Err(err) = telemetry_history.enable_csv(&paths.logs_dir, settings.log_max_mb) {
            logger.log_src(
                LogLevel::Warn,
                "telemetry",
                format!("无法启用 memory.csv 记录: {err}"),
            );
        }
    }

    // Load per-account DPAPI cookie jar and refresh all account session indicators.
    let session_path = account_session_path(&paths, &settings.active_account_id);
    let cookie_jar = match CookieJarStore::load_encrypted(&session_path) {
        Ok(jar) => jar,
        Err(err) => {
            logger.log_src(
                LogLevel::Warn,
                "auth",
                format!("加载 DPAPI 加密会话失败，将使用空会话: {err}"),
            );
            CookieJarStore::new()
        }
    };
    for acc in &mut settings.accounts {
        let p = account_session_path(&paths, &acc.id);
        acc.has_saved_session = if acc.id == settings.active_account_id {
            cookie_jar.has_baitian_session()
        } else {
            CookieJarStore::load_encrypted(&p)
                .map(|j| j.has_baitian_session())
                .unwrap_or(false)
        };
    }

    // Open bounded per-account asset cache.
    let cache_budget = settings.cache_max_mb.saturating_mul(1024 * 1024);
    let cache = AssetCache::open(paths.account_cache_dir(&settings.active_account_id), cache_budget)
        .context("failed to open bounded AssetCache")?;

    // Load optional SHA-256 verified compatibility patch manifest.
    let manifest_path = paths.root.join("data/patches").join("manifest.json");
    let patch_manifest = PatchManifest::load_or_empty(&manifest_path).unwrap_or_else(|err| {
        logger.log_src(
            LogLevel::Warn,
            "patch",
            format!("加载补丁清单失败，将跳过补丁: {err}"),
        );
        PatchManifest::empty()
    });

    // Create AoqiHostBridge pre-synced with encrypted saved cookies.
    let bridge = AoqiHostBridge::with_urls(
        &settings.engine.referer,
        &settings.engine.base_url,
        cache.clone(),
        logger.clone(),
    );
    if !cookie_jar.is_empty() {
        bridge.sync_cookies(cookie_jar.all_cookies());
    }

    let (hub, packet_tap, packet_rx) = bind_session(&paths, &settings, logger.clone());

    // Optional loopback IPC server when launched with --ipc-port / --ipc-token.
    let ipc_server = if args.ipc_port.is_some() || args.ipc_token.is_some() {
        let port = args.ipc_port.unwrap_or(0);
        let token = args
            .ipc_token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(generate_session_token);
        match IpcServer::bind(port, token) {
            Ok(server) => {
                logger.log_src(
                    LogLevel::Info,
                    "ipc",
                    format!("已绑定本地认证 IPC 服务: 127.0.0.1:{}", server.port()),
                );
                Some(server)
            }
            Err(err) => {
                logger.log_src(LogLevel::Error, "ipc", format!("绑定 IPC 服务失败: {err}"));
                None
            }
        }
    } else {
        None
    };

    let smoke_clicks: Vec<_> = args
        .smoke_clicks
        .iter()
        .filter_map(|raw| parse_smoke_click(raw))
        .collect();
    let smoke_xts: Vec<_> = args
        .smoke_xts
        .iter()
        .filter_map(|raw| parse_smoke_xt(raw))
        .collect();
    let smoke_snaps: Vec<_> = args
        .smoke_snaps
        .iter()
        .filter_map(|raw| parse_smoke_snap(raw))
        .collect();
    let smoke_sidebars: Vec<_> = args
        .smoke_sidebars
        .iter()
        .copied()
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(|at_secs| SmokeSidebarToggle {
            at_secs,
            fired: false,
        })
        .collect();
    let smoke_cfg = args.smoke_screenshot.map(|path| SmokeConfig {
        screenshot_path: path,
        duration_secs: args.smoke_seconds,
        clicks: smoke_clicks,
        xts: smoke_xts,
        snaps: smoke_snaps,
        sidebars: smoke_sidebars,
    });

    let initial_size_override = args.smoke_size.as_deref().and_then(parse_smoke_size);
    let initial_fullscreen = args.smoke_fullscreen;
    let first_run = created;
    let has_cli_preset_override = cli_preset_override.is_some() || args.smoke_headless;
    let has_cli_res_override = cli_resolution_override.is_some();
    let has_cli_fps_override = cli_fps_override.is_some();
    let has_cli_gpu_power_override = args.gpu_power.is_some();

    let bootstrap = ClientBootstrap {
        profile,
        paths,
        settings,
        hardware,
        logger,
        telemetry_history,
        cookie_jar,
        cache,
        patch_manifest,
        bridge,
        packet_tap,
        packet_rx,
        hub,
        ipc_server,
        smoke_cfg,
        smoke_replay: args.smoke_replay,
        initial_size_override,
        initial_fullscreen,
        first_run,
        has_cli_preset_override,
        has_cli_res_override,
        has_cli_fps_override,
        has_cli_gpu_power_override,
    };

    let event_loop = EventLoop::new().context("failed to create winit EventLoop")?;
    let mut app = ClientApp {
        bootstrap: Some(bootstrap),
        runtime: None,
        fatal_error: None,
    };

    event_loop
        .run_app(&mut app)
        .context("winit event loop terminated with error")?;

    if let Some(err) = app.fatal_error {
        return Err(err);
    }
    Ok(())
}

struct ClientBootstrap {
    profile: ProfileLease,
    paths: RuntimePaths,
    settings: AppSettings,
    hardware: HardwareProfile,
    logger: Logger,
    telemetry_history: TelemetryHistory,
    cookie_jar: CookieJarStore,
    cache: AssetCache,
    patch_manifest: PatchManifest,
    bridge: AoqiHostBridge,
    packet_tap: PacketTap,
    packet_rx: Receiver<XtPacket>,
    hub: AutomationHub,
    ipc_server: Option<IpcServer>,
    smoke_cfg: Option<SmokeConfig>,
    smoke_replay: Option<PathBuf>,
    initial_size_override: Option<(u32, u32)>,
    initial_fullscreen: bool,
    first_run: bool,
    has_cli_preset_override: bool,
    has_cli_res_override: bool,
    has_cli_fps_override: bool,
    has_cli_gpu_power_override: bool,
}

struct ClientApp {
    bootstrap: Option<ClientBootstrap>,
    runtime: Option<ClientRuntime>,
    fatal_error: Option<anyhow::Error>,
}

impl ApplicationHandler for ClientApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.runtime.is_some() {
            return;
        }
        let Some(boot) = self.bootstrap.take() else {
            return;
        };

        match ClientRuntime::init(event_loop, boot) {
            Ok(rt) => {
                rt.window.request_redraw();
                self.runtime = Some(rt);
            }
            Err(err) => {
                self.fatal_error = Some(err);
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(rt) = self.runtime.as_mut() else {
            return;
        };
        if window_id == rt.window.id() {
            rt.handle_window_event(event_loop, event);
        } else if rt
            .tool_window
            .as_ref()
            .is_some_and(|tw| tw.window.id() == window_id)
        {
            rt.handle_tool_window_event(event);
        } else if rt.companion.as_ref().is_some_and(|pet| pet.window.id() == window_id) {
            rt.companion_input(event);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(rt) = self.runtime.as_mut() else {
            return;
        };
        rt.on_about_to_wait(event_loop);
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(mut rt) = self.runtime.take() {
            if let Some(err) = rt.smoke_error.take() {
                self.fatal_error = Some(err);
            }
            rt.shutdown_cleanup();
        }
    }
}

/// Independent detached native OS window hosting the 8-tab MyPura Automation
/// Control Center (`奥奇传说 · 辅助控制台`), sharing the exact same wgpu GPU
/// device/queue with zero extra process or IPC overhead.
pub struct ToolWindowRuntime {
    // IMPORTANT (Windows DX12/Vulkan drop order — top-to-bottom):
    // 1. egui GPU renderer (textures & buffers)
    // 2. wgpu Surface (swapchain bound to HWND — MUST drop BEFORE descriptors & window!)
    // 3. egui_winit State
    // 4. winit Window (HWND destroyed LAST!)
    pub egui_renderer: egui_wgpu::Renderer,
    pub surface: wgpu::Surface<'static>,
    pub egui_winit: egui_winit::State,
    pub window: Arc<Window>,
    pub hwnd: Option<isize>,
    pub surface_format: wgpu::TextureFormat,
    pub size: PhysicalSize<u32>,
    pub visible: bool,
    pub dirty: bool,
    pub urgent_redraw: bool,
    pub last_draw: Instant,
    pub user_moved: bool,
}

pub struct ClientRuntime {
    // IMPORTANT (Windows DX12 drop order — Rust drops fields top-to-bottom):
    // 0. Detached Automation Control Window (secondary Surface — MUST drop BEFORE descriptors!)
    // 1. Flash engine (holds WgpuRenderBackend + StageTextureTarget)
    // 2. egui GPU renderer (holds native textures & buffers)
    // 3. wgpu Surface (IDXGISwapChain bound to HWND — MUST drop BEFORE descriptors & window!)
    // 4. Shared wgpu Descriptors (Device/Queue/Adapter/Instance)
    // 5. egui_winit State
    // 6. winit Window (HWND destroyed LAST!)
    pub tool_window: Option<ToolWindowRuntime>,
    pub(super) login_backdrop: Option<egui::TextureHandle>,
    pub(super) card_images: [Option<egui::TextureHandle>; 2],
    pub(super) companion: Option<super::companion::Companion>,
    pub engine: Option<AoqiFlashEngine>,
    pub egui_renderer: egui_wgpu::Renderer,
    pub surface: wgpu::Surface<'static>,
    pub descriptors: Arc<Descriptors>,
    pub egui_winit: egui_winit::State,
    pub window: Arc<Window>,
    pub hwnd: Option<isize>,
    pub surface_format: wgpu::TextureFormat,
    pub size: PhysicalSize<u32>,
    pub gpu_adapter_name: String,
    pub gpu_backend_name: String,
    pub font_db: Arc<fontdb::Database>,
    pub tool_window_focus_requested: bool,

    // egui UI state
    pub ui_app: AoqiUiApp,
    pub stage_texture_id: Option<egui::TextureId>,
    pub stage_texture_generation: u64,
    pub last_stage_rect: Option<egui::Rect>,
    pub last_stage_overlay_rects: Vec<egui::Rect>,
    pub last_stage_phys_size: (u32, u32),
    pub last_stage_scale: f64,
    pub stage_hovered: bool,
    pub stage_pointer_down: bool,
    pub pending_stage_mouse: Option<(f64, f64)>,
    pub last_stage_mouse_sent: Instant,

    // Cached read-only UI snapshots (eliminates per-frame Vec/String/JSON cloning)
    cached_ram_series: Vec<f32>,
    cached_fps_series: Vec<f32>,
    cached_automation_snap: aoqi_protocol::AutomationStatusSnapshot,
    cached_world_snap: aoqi_protocol::WorldSnapshot,
    cached_recent_logs: Vec<aoqi_telemetry::LogEntry>,
    cached_recent_ei: Vec<aoqi_protocol::ExternalInterfaceLogEntry>,
    cached_recent_packets: Vec<XtPacket>,
    last_diag_refresh: Instant,
    pub ui_snapshots_dirty: bool,

    // Core services
    pub engine_state: EngineState,
    pub profile: ProfileLease,
    pub feedback: super::feedback::Feedback,
    pub paths: RuntimePaths,
    pub settings: AppSettings,
    pub hardware: HardwareProfile,
    pub logger: Logger,
    pub telemetry_history: TelemetryHistory,
    pub latest_telemetry: TelemetrySnapshot,
    pub cookie_jar: CookieJarStore,
    pub cache: AssetCache,
    pub patch_manifest: PatchManifest,
    pub bridge: AoqiHostBridge,
    pub packet_tap: PacketTap,
    pub packet_rx: Receiver<XtPacket>,
    pub hub: AutomationHub,
    pub ipc_server: Option<IpcServer>,

    // Auth, replays, formations, and UI overlays
    pub login_session: Option<EmbeddedLoginSession>,
    pub login_phase: LoginPhase,
    pub pending_login_url: Option<String>,
    pub(super) external_page: Option<ExternalPage>,
    pub login_status_text: String,
    pub saved_replays: Vec<BattleSummary>,
    pub formations: Vec<FormationSpec>,
    pub toast: Option<(String, Instant)>,
    pub last_status_message: String,
    pub last_error_message: Option<String>,
    pub total_restarts: u32,

    // Automation timers & coordination
    pub daily_wait_until: Option<Instant>,
    pub daily_event_deadline: Option<Instant>,
    pub queue_in_flight: Option<(QueueDirective, Instant)>,
    pub queue_next_step_at: Option<Instant>,
    pub queue_auto_headless_applied: bool,
    pub queue_prev_headless: bool,
    pub queue_notified_terminal: bool,

    // Cached settings mirror for direct egui slider/field edits
    last_window_scales: (u32, u32),
    pub pending_window_capture: Option<PathBuf>,
    last_cache_max_mb: u64,
    last_background_fps: u32,
    last_gc_interval_secs: u64,
    last_strategy: aoqi_protocol::StrategyConfig,

    // Event loop pacing & input state
    pub started_at: Instant,
    pub last_tick: Instant,
    pub next_tick_at: Instant,
    pub last_ui_draw: Instant,
    pub last_telemetry_sample: Instant,
    pub last_trim_at: Instant,
    pub last_maintenance_at: Instant,
    pub post_boot_gc_done: bool,
    pub post_boot_deep_gc_done: bool,
    pub battle_mode_synced_live: bool,
    pub settled_private_bytes: u64,
    pub high_res_timer: Option<aoqi_win32::HighResTimerGuard>,
    pub eco_qos_throttled: bool,
    pub frame_times_ms: VecDeque<f32>,
    frame_pacing: frame_pacing::FramePacing,
    log_frame_pacing: bool,
    pub ram_slope_window: VecDeque<(f64, f64)>,
    pub mouse_pos: PhysicalPosition<f64>,
    pub modifiers: Modifiers,
    pub occluded: bool,
    pub window_focused: bool,
    pub surface_target_fps: u32,
    pub automation_eco_active: bool,
    pub ui_dirty: bool,
    pub ui_urgent_redraw: bool,
    pub rendered_ui_frames: u64,
    pub egui_ui_us_accum: u64,
    pub egui_present_us_accum: u64,
    pub egui_frames_accum: u64,
    pub shutdown_requested: bool,
    pub cleaned_up: bool,

    // Smoke visual QA capture mode
    pub smoke_cfg: Option<SmokeConfig>,
    pub smoke_captured: bool,
    pub smoke_error: Option<anyhow::Error>,
}

impl ClientRuntime {
    fn init(event_loop: &ActiveEventLoop, mut boot: ClientBootstrap) -> anyhow::Result<Self> {
        let scale = WindowSizing::Game.layout(boot.settings.game.window_scale, event_loop.primary_monitor());
        let use_window_scale = boot.initial_size_override.is_none() && !boot.initial_fullscreen;
        let (init_w, init_h) = if let Some((w, h)) = boot.initial_size_override {
            (f64::from(w), f64::from(h))
        } else if boot.initial_fullscreen {
            (1920.0, 1080.0)
        } else {
            (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
        };
        let mut win_attrs = WindowAttributes::default()
            .with_title("奥奇传说")
            .with_inner_size(PhysicalSize::new(init_w as u32, init_h as u32))
            .with_min_inner_size(LogicalSize::new(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT))
            .with_visible(false);
        if let Some(icon) = load_embedded_window_icon() {
            win_attrs = win_attrs.with_window_icon(Some(icon));
        }
        if use_window_scale {
            win_attrs = win_attrs.with_inner_size(scale.size).with_min_inner_size(scale.minimum);
        }

        let window = Arc::new(
            event_loop
                .create_window(win_attrs)
                .context("failed to create main winit window")?,
        );
        let hwnd = extract_hwnd(&window);

        let palette = ThemePalette::for_theme(boot.settings.display.theme);
        if let Some(h) = hwnd {
            let _ = aoqi_win32::set_dark_titlebar(h, palette.is_dark);
            let _ = aoqi_win32::set_window_corners(h, !boot.initial_fullscreen);
            // Suppress Windows 11 1px colored DWM outer border on the main game window
            // so the sides & bottom stay purely immersive with zero UI outline.
            let _ = aoqi_win32::set_window_border_none(h);
            let _ = aoqi_win32::set_window_topmost(h, boot.settings.game.topmost);
        }
        // Prevent Windows 11 EcoQoS from throttling active 60 FPS gameplay on hybrid CPUs.
        let _ = aoqi_win32::set_process_eco_qos(false);
        let high_res_timer = Some(aoqi_win32::HighResTimerGuard::acquire(1));
        window.set_window_level(if boot.settings.game.topmost {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });

        let (descriptors, surface_opt, gpu_info) = select_wgpu_descriptors_with_info(
            boot.settings.performance.graphics_backend,
            boot.settings.performance.low_power_gpu,
            Some(Arc::clone(&window)),
        )
        .context("failed to initialize shared wgpu device and surface")?;
        let gpu_adapter_name = gpu_info.name.clone();
        let gpu_backend_name = gpu_info.backend.clone();
        let surface =
            surface_opt.ok_or_else(|| anyhow!("wgpu initialization did not create a surface"))?;

        // Detect live monitor resolution & refresh rate (winit monitor first, Win32 fallback),
        // then enrich HardwareProfile with the real Intel/AMD/NVIDIA GPU tier & monitor!
        let display_spec = detect_window_display_spec(&window);
        boot.hardware
            .apply_live_gpu_and_display(gpu_info.clone(), display_spec);
        boot.logger.log_src(
            LogLevel::Info,
            "hardware",
            format!("实时硬件自适应评估完成: {}", boot.hardware.summary_zh()),
        );

        // Apply live GPU+Display auto-tuning on first run or auto-tuned installs while
        // strictly preserving any explicit CLI overrides (--preset / --resolution / --fps / --gpu-power).
        if (boot.first_run || boot.settings.performance.hardware_auto_tuned)
            && !boot.has_cli_preset_override
        {
            let saved_res = boot.settings.performance.resolution;
            let saved_fps_t = boot.settings.performance.fps_target;
            let saved_fps_v = boot.settings.performance.target_fps;
            let saved_low_power = boot.settings.performance.low_power_gpu;
            boot.settings.apply_hardware_profile(&boot.hardware);
            if boot.has_cli_res_override || saved_res != ResolutionTarget::Auto {
                boot.settings.performance.resolution = saved_res;
            }
            if boot.has_cli_fps_override || saved_fps_t != FrameRateTarget::Auto {
                boot.settings.performance.fps_target = saved_fps_t;
                if let Some(v) = saved_fps_t.as_fps() {
                    boot.settings.performance.target_fps = v;
                } else {
                    boot.settings.performance.target_fps = saved_fps_v;
                }
            }
            if boot.has_cli_gpu_power_override {
                boot.settings.performance.low_power_gpu = saved_low_power;
            }
            if boot.first_run && boot.smoke_cfg.is_none() {
                let _ = boot.profile.save(&boot.paths, &boot.settings);
            }
        } else if boot.settings.performance.fps_target == FrameRateTarget::Auto
            && boot.settings.performance.preset != PerformancePreset::HeadlessGrind
        {
            boot.settings.performance.target_fps = boot.hardware.resolve_fps(
                FrameRateTarget::Auto,
                boot.settings.performance.preset,
            );
        }

        let initial_target_fps = boot.hardware.resolve_fps(
            boot.settings.performance.fps_target,
            boot.settings.performance.preset,
        );
        if !boot.settings.performance.headless_grind_0fps && initial_target_fps > 0 {
            boot.settings.performance.target_fps = initial_target_fps;
        }

        let caps = surface.get_capabilities(&descriptors.adapter);
        // Prefer standard 8-bit SDR formats before any HDR Rgba16Float format so Windows 11
        // HDR / WCG monitors never render washed-out colors on 2D Flash + egui content.
        let surface_format = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ]
        .into_iter()
        .find(|fmt| caps.formats.contains(fmt))
        .or_else(|| caps.formats.first().copied())
        .ok_or_else(|| anyhow!("wgpu surface reported no supported texture formats"))?;

        let raw_size = window.inner_size();
        let size = if let Some((w, h)) = boot.initial_size_override {
            PhysicalSize::new(w.max(1), h.max(1))
        } else {
            PhysicalSize::new(raw_size.width.max(1), raw_size.height.max(1))
        };
        configure_surface(
            &surface,
            &descriptors.adapter,
            &descriptors.device,
            surface_format,
            size,
            boot.settings.performance.target_fps,
            display_spec.refresh_hz,
        );

        boot.logger.log_src(
            LogLevel::Info,
            "gpu",
            format!(
                "单 GPU 共享渲染就绪: {} ({}, {:?}/{:?}/{:?}) | surface={:?} {}x{} | monitor={}x{}@{}Hz | res={:?}->{:?} fps={:?}({}fps)",
                gpu_adapter_name,
                gpu_backend_name,
                gpu_info.vendor,
                gpu_info.class,
                gpu_info.tier,
                surface_format,
                size.width,
                size.height,
                display_spec.width,
                display_spec.height,
                display_spec.refresh_hz,
                boot.settings.performance.resolution,
                boot.hardware.resolve_resolution(boot.settings.performance.resolution),
                boot.settings.performance.fps_target,
                boot.settings.performance.target_fps,
            ),
        );

        let egui_ctx = egui::Context::default();
        if use_window_scale {
            egui_ctx.set_zoom_factor(scale.zoom);
        }
        egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);

        let font_db = load_chinese_font_database();
        let font_report = install_cjk_fonts(&egui_ctx, &font_db);
        boot.logger.log_src(
            LogLevel::Info,
            "fonts",
            format!(
                "中文字体加载完成 (primary_cjk={}, loaded={:?})",
                font_report.primary_cjk_loaded, font_report.loaded_fonts
            ),
        );
        let _ = apply_theme(&egui_ctx, boot.settings.display.theme);

        let mut egui_winit = egui_winit::State::new(
            egui_ctx,
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        egui_winit.set_max_texture_side(descriptors.limits.max_texture_dimension_2d as usize);

        let egui_renderer = egui_wgpu::Renderer::new(
            &descriptors.device,
            surface_format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                depth_stencil_format: None,
                dithering: false,
                predictable_texture_filtering: false,
            },
        );

        let mut ui_app = AoqiUiApp::new();
        ui_app.state.applied_theme = Some(boot.settings.display.theme);
        // Host automation controls in a dedicated detached OS window so the main game window
        // stays purely immersive (slim topbar + borderless edge-to-edge game stage).
        ui_app.state.detached_control_window = true;
        if boot.initial_fullscreen {
            ui_app.state.fullscreen_cinema = true;
            if boot.smoke_cfg.is_none() {
                window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }

        let now = Instant::now();
        let last_window_scales = (boot.settings.game.window_scale, boot.settings.game.function_window_scale);
        let last_cache_max_mb = boot.settings.cache_max_mb;
        let last_background_fps = boot.settings.performance.background_fps;
        let last_gc_interval_secs = boot.settings.performance.gc_interval_secs;
        let last_strategy = boot.settings.strategy.clone();
        let surface_target_fps = boot.settings.performance.target_fps;
        let cached_automation_snap = boot.hub.status_snapshot();
        let cached_world_snap = boot.hub.world_snapshot();

        let mut rt = Self {
            tool_window: None,
            companion: None,
            login_backdrop: None,
            card_images: [None, None],
            window,
            hwnd,
            descriptors,
            surface,
            surface_format,
            size,
            gpu_adapter_name,
            gpu_backend_name,
            font_db,
            tool_window_focus_requested: false,

            egui_winit,
            egui_renderer,
            ui_app,
            stage_texture_id: None,
            stage_texture_generation: 0,
            last_stage_rect: None,
            last_stage_overlay_rects: Vec::new(),
            last_stage_phys_size: (boot.settings.engine.width, boot.settings.engine.height),
            last_stage_scale: 1.0,
            stage_hovered: false,
            stage_pointer_down: false,
            pending_stage_mouse: None,
            last_stage_mouse_sent: now,

            cached_ram_series: Vec::new(),
            cached_fps_series: Vec::new(),
            cached_automation_snap,
            cached_world_snap,
            cached_recent_logs: Vec::new(),
            cached_recent_ei: Vec::new(),
            cached_recent_packets: Vec::new(),
            last_diag_refresh: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
            ui_snapshots_dirty: true,

            engine: None,
            engine_state: EngineState::Starting,
            profile: boot.profile,
            feedback: Default::default(),
            paths: boot.paths,
            settings: boot.settings,
            hardware: boot.hardware,
            logger: boot.logger,
            telemetry_history: boot.telemetry_history,
            latest_telemetry: TelemetrySnapshot::default(),
            cookie_jar: boot.cookie_jar,
            cache: boot.cache,
            patch_manifest: boot.patch_manifest,
            bridge: boot.bridge,
            packet_tap: boot.packet_tap,
            packet_rx: boot.packet_rx,
            hub: boot.hub,
            ipc_server: boot.ipc_server,

            login_session: None,
            login_phase: LoginPhase::Idle,
            pending_login_url: None,
            external_page: None,
            login_status_text: String::new(),
            saved_replays: Vec::new(),
            formations: Vec::new(),
            toast: None,
            last_status_message: "正在初始化纯 Rust Flash 引擎...".to_owned(),
            last_error_message: None,
            total_restarts: 0,

            daily_wait_until: None,
            daily_event_deadline: None,
            queue_in_flight: None,
            queue_next_step_at: None,
            queue_auto_headless_applied: false,
            queue_prev_headless: false,
            queue_notified_terminal: false,

            last_window_scales,
            pending_window_capture: None,
            last_cache_max_mb,
            last_background_fps,
            last_gc_interval_secs,
            last_strategy,

            started_at: now,
            last_tick: now,
            next_tick_at: now,
            last_ui_draw: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            last_telemetry_sample: now.checked_sub(Duration::from_secs(2)).unwrap_or(now),
            last_trim_at: now.checked_sub(Duration::from_secs(60)).unwrap_or(now),
            last_maintenance_at: now,
            post_boot_gc_done: false,
            post_boot_deep_gc_done: false,
            battle_mode_synced_live: false,
            settled_private_bytes: 0,
            high_res_timer,
            eco_qos_throttled: false,
            frame_times_ms: VecDeque::with_capacity(128),
            frame_pacing: Default::default(),
            log_frame_pacing: crate::perf_xray_enabled()
                || std::env::var_os("AOQI_FRAME_PACING").is_some_and(|s| s == "1"),
            ram_slope_window: VecDeque::with_capacity(128),
            mouse_pos: PhysicalPosition::new(0.0, 0.0),
            modifiers: Modifiers::default(),
            occluded: false,
            window_focused: true,
            surface_target_fps,
            automation_eco_active: false,
            ui_dirty: true,
            ui_urgent_redraw: true,
            rendered_ui_frames: 0,
            egui_ui_us_accum: 0,
            egui_present_us_accum: 0,
            egui_frames_accum: 0,
            shutdown_requested: false,
            cleaned_up: false,

            smoke_cfg: boot.smoke_cfg,
            smoke_captured: false,
            smoke_error: None,
        };

        rt.formations = rt.hub.list_formations();
        rt.refresh_saved_replays();

        if let Some(smoke_replay_path) = boot.smoke_replay {
            match ReplayStore::summarize_file(&smoke_replay_path) {
                Ok(summary) => {
                    let bid = summary.battle_id;
                    rt.saved_replays.retain(|r| r.battle_id != bid);
                    rt.saved_replays.insert(0, summary);
                    rt.ui_app.state.selected_replay_index = 0;
                    rt.logger.log_src(
                        LogLevel::Info,
                        "smoke",
                        format!("已预载 QA 战报 #{bid}: {}", smoke_replay_path.display()),
                    );
                }
                Err(err) => {
                    rt.logger.log_src(
                        LogLevel::Warn,
                        "smoke",
                        format!(
                            "加载 --smoke-replay {} 失败: {err}",
                            smoke_replay_path.display()
                        ),
                    );
                }
            }
        }

        // Start embedded pure-Rust Flash engine sharing our exact Arc<Descriptors>.
        rt.start_or_restart_engine(false);
        rt.sample_telemetry_now();

        // Pre-paint the initial themed frame before revealing the window so double-click
        // launch opens straight into the dark UI with zero blank white flash.
        if rt.size.width > 0 && rt.size.height > 0 {
            rt.render_frame(None);
        }
        rt.window.set_visible(true);

        // If the automation window was left open (or requested via --smoke-tab), reveal it
        // cleanly docked beside the main game window without stealing initial game focus.
        if !rt.settings.display.sidebar_collapsed && !rt.ui_app.state.fullscreen_cinema {
            rt.sync_tool_window_visibility(event_loop);
        }

        Ok(rt)
    }

    pub fn start_or_restart_engine(&mut self, is_restart: bool) {
        self.expire_ride(Instant::now(), false);
        if self.feedback.elite.active() { self.toggle_elite_watch(false); }
        self.frame_pacing.reset();
        self.frame_times_ms.clear();
        self.sync_visual_rules();
        self.reset_web_login();
        if is_restart {
            self.total_restarts = self.total_restarts.saturating_add(1);
            self.engine_state = EngineState::Restarting;
        } else {
            self.engine_state = EngineState::Starting;
        }

        let save_dir = self.paths.account_save_dir(&self.settings.active_account_id);
        let cache_dir = self.paths.account_cache_dir(&self.settings.active_account_id);
        let mut launch_cfg = EngineLaunchConfig::from_settings(
            &self.settings,
            save_dir,
            cache_dir,
            self.cookie_jar.all_cookies().to_vec(),
        );
        let (stage_w, stage_h) = self.last_stage_phys_size;
        launch_cfg.width = stage_w.max(64);
        launch_cfg.height = stage_h.max(64);
        launch_cfg.scale_factor = self.window.scale_factor();
        launch_cfg.gpu_tier = self
            .hardware
            .gpu
            .as_ref()
            .map_or(GpuTier::MainstreamIgpu, |g| g.tier);
        launch_cfg.resolved_resolution = self
            .hardware
            .resolve_resolution(self.settings.performance.resolution);
        launch_cfg.performance.target_fps = self.effective_target_fps();

        match AoqiFlashEngine::new_with_wgpu(
            launch_cfg,
            Arc::clone(&self.descriptors),
            self.bridge.clone(),
            self.packet_tap.clone(),
            self.cache.clone(),
            self.logger.clone(),
        ) {
            Ok(mut engine) => {
                engine.set_patch_manifest(self.patch_manifest.clone());
                self.engine = Some(engine);
                self.stage_texture_generation = 0;
                self.sync_stage_texture();
                self.engine_state = EngineState::Running;
                self.last_status_message = "纯 Rust Flash 引擎运行中".to_owned();
                self.last_error_message = None;
                self.broadcast_ipc(EngineEvent::Ready {
                    gpu_adapter: self.gpu_adapter_name.clone(),
                    gpu_backend: self.gpu_backend_name.clone(),
                    swf_url: self.settings.engine.swf_url.clone(),
                });
                if is_restart {
                    self.show_toast("纯 Rust Flash 引擎已平滑重启".to_owned());
                }
            }
            Err(err) => {
                self.engine = None;
                if let Some(id) = self.stage_texture_id.take() {
                    self.egui_renderer.free_texture(&id);
                }
                self.stage_texture_generation = 0;
                self.engine_state = EngineState::Failed;
                let msg = format!("启动 Flash 引擎失败: {err}");
                self.last_error_message = Some(msg.clone());
                self.logger.log_src(LogLevel::Error, "engine", &msg);
                self.show_toast(msg);
            }
        }
        self.ui_dirty = true;
    }

    pub fn sync_stage_texture(&mut self) {
        let Some(engine) = self.engine.as_mut() else {
            return;
        };
        let Some((view, generation)) = engine.stage_texture_view() else {
            return;
        };
        match self.stage_texture_id {
            Some(_id) if self.stage_texture_generation == generation => {}
            Some(id) => {
                self.egui_renderer.update_egui_texture_from_wgpu_texture(
                    &self.descriptors.device,
                    &view,
                    wgpu::FilterMode::Linear,
                    id,
                );
                self.stage_texture_generation = generation;
            }
            None => {
                let id = self.egui_renderer.register_native_texture(
                    &self.descriptors.device,
                    &view,
                    wgpu::FilterMode::Linear,
                );
                self.stage_texture_id = Some(id);
                self.stage_texture_generation = generation;
            }
        }
    }

    pub fn reset_profile_view(&mut self) {
        self.login_backdrop = None;
        self.ui_app.state.login_backdrop = None;
        self.card_images = [None, None];
        self.ui_app.state.evolution_record = None;
        self.ui_app.state.rank_active = false;
        self.ui_app.state.rank_status.clear();
        self.ui_app.state.hunt_status.clear();
        self.ui_app.state.elite_active = false;
        self.ui_app.state.elite_status.clear();
        self.external_page = None;
        self.feedback = Default::default();
        self.saved_replays.clear();
        self.refresh_saved_replays();
        self.formations = self.hub.list_formations();
        self.cached_world_snap = self.hub.world_snapshot();
        self.cached_automation_snap = self.hub.status_snapshot();
        self.cached_recent_ei.clear();
        self.cached_recent_packets.clear();
        self.cached_recent_logs.clear();
        self.pending_window_capture = None;
        self.pending_stage_mouse = None;
        self.daily_wait_until = None;
        self.daily_event_deadline = None;
        self.queue_in_flight = None;
        self.queue_next_step_at = None;
        self.queue_auto_headless_applied = false;
        self.queue_notified_terminal = false;
        self.battle_mode_synced_live = false;
        let fullscreen = self.ui_app.state.fullscreen_cinema;
        self.ui_app = AoqiUiApp::new();
        self.ui_app.state.detached_control_window = true;
        self.ui_app.state.fullscreen_cinema = fullscreen;
        self.ui_snapshots_dirty = true;
        self.mark_tool_window_dirty();
    }

    pub fn refresh_saved_replays(&mut self) {
        let Ok(entries) = self.hub.list_replays() else {
            return;
        };
        let mut summaries = Vec::new();
        for entry in entries.into_iter().take(MAX_SAVED_REPLAYS_IN_UI) {
            if let Ok(summary) = self.hub.load_replay_summary(&entry.path) {
                summaries.push(summary);
            }
        }
        if !summaries.is_empty() || self.saved_replays.is_empty() {
            self.saved_replays = summaries;
        }
    }

    pub fn update_active_account_session_badge(&mut self) {
        let has_session = self.cookie_jar.has_baitian_session();
        if let Some(acc) = self
            .settings
            .accounts
            .iter_mut()
            .find(|a| a.id == self.settings.active_account_id)
        {
            acc.has_saved_session = has_session;
        }
    }

    pub fn sync_visual_rules(&self) {
        let game = &self.settings.game;
        self.cache.set_local_visual_pairs(game.local_visual_pairs);
        self.cache.set_scene_layers(game.backpack_hd, game.battle_scene_path.clone());
        self.cache.set_visual_rules(
            game.model_rules.iter().filter(|_| game.model_battle).map(|r| (r.source_id,r.target_id)),
            game.bag_transmog_rules.iter().filter(|_| game.model_bag).map(|r| (r.source_id,r.target_id)),
        );
    }

    pub fn sync_cache_budget(&mut self) {
        let max_bytes = self.settings.cache_max_mb.saturating_mul(1024 * 1024);
        self.cache.set_max_bytes(max_bytes);
        self.last_cache_max_mb = self.settings.cache_max_mb;
    }

    pub fn apply_dwm_theme(&self, is_dark: bool) {
        if let Some(h) = self.hwnd {
            let _ = aoqi_win32::set_dark_titlebar(h, is_dark);
            let _ = aoqi_win32::set_window_border_none(h);
        }
        if let Some(tw) = self.tool_window.as_ref() {
            if let Some(th) = tw.hwnd {
                let _ = aoqi_win32::set_dark_titlebar(th, is_dark);
                let (br, bg, bb) = theme_border_rgb(self.settings.display.theme);
                let _ = aoqi_win32::set_window_border_color(th, br, bg, bb);
            }
        }
    }

    pub fn apply_window_topmost(&self, topmost: bool) {
        if let Some(h) = self.hwnd {
            let _ = aoqi_win32::set_window_topmost(h, topmost);
        }
        let level = if topmost {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        };
        self.window.set_window_level(level);
        if let Some(tw) = self.tool_window.as_ref() {
            if let Some(th) = tw.hwnd {
                let _ = aoqi_win32::set_window_topmost(th, topmost);
            }
            tw.window.set_window_level(level);
        }
    }

    pub fn copy_text_to_clipboard(&mut self, text: String) {
        if let Some(tw) = self.tool_window.as_mut().filter(|tw| tw.visible) {
            tw.egui_winit.egui_ctx().copy_text(text.clone());
            tw.dirty = true;
            tw.urgent_redraw = true;
        }
        self.egui_winit.egui_ctx().copy_text(text);
        self.ui_dirty = true;
    }

    pub fn mark_tool_window_dirty(&mut self) {
        if let Some(tw) = self.tool_window.as_mut() {
            tw.dirty = true;
            tw.urgent_redraw = true;
        }
    }

    /// Creates (lazily) or shows/hides the detached standalone Automation Control Window
    /// (`奥奇传说 · 辅助控制台`) to match `!settings.display.sidebar_collapsed && !fullscreen_cinema`.
    pub fn sync_tool_window_visibility(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutdown_requested || self.cleaned_up {
            return;
        }
        let want_visible =
            !self.settings.display.sidebar_collapsed && !self.ui_app.state.fullscreen_cinema;
        if !want_visible {
            self.tool_window_focus_requested = false;
            if let Some(tw) = self.tool_window.as_mut() {
                if tw.visible {
                    tw.visible = false;
                    tw.window.set_visible(false);
                }
            }
            return;
        }

        if self.tool_window.is_none() {
            match self.create_tool_window(event_loop) {
                Ok(tw) => {
                    self.tool_window = Some(tw);
                    // Pre-paint initial themed frame before revealing so there is zero white flash.
                    self.render_tool_window(None);
                }
                Err(err) => {
                    self.logger.log_src(
                        LogLevel::Error,
                        "ui",
                        format!("创建独立辅助控制窗口失败: {err:#}"),
                    );
                    self.settings.display.sidebar_collapsed = true;
                    return;
                }
            }
        }

        let need_reposition = self
            .tool_window
            .as_ref()
            .is_some_and(|tw| !tw.visible && !tw.user_moved);
        if need_reposition {
            self.position_tool_window_beside_game();
        }

        let want_focus = std::mem::take(&mut self.tool_window_focus_requested);
        if let Some(tw) = self.tool_window.as_mut() {
            if !tw.visible {
                tw.visible = true;
                tw.dirty = true;
                tw.urgent_redraw = true;
                tw.window.set_visible(true);
                tw.window.request_redraw();
            }
            if want_focus && self.smoke_cfg.is_none() {
                tw.window.focus_window();
            }
        }
    }

    fn create_tool_window(&self, event_loop: &ActiveEventLoop) -> anyhow::Result<ToolWindowRuntime> {
        let scale = WindowSizing::Tools.layout(self.settings.game.function_window_scale, self.window.current_monitor());
        let mut attrs = WindowAttributes::default()
            .with_title("奥奇传说 · 辅助控制台")
            .with_inner_size(scale.size)
            .with_min_inner_size(scale.minimum)
            .with_visible(false);
        if let Some(icon) = load_embedded_window_icon() {
            attrs = attrs.with_window_icon(Some(icon));
        }

        let tool_win = Arc::new(
            event_loop
                .create_window(attrs)
                .context("failed to create detached automation window")?,
        );
        let hwnd = extract_hwnd(&tool_win);
        let palette = ThemePalette::for_theme(self.settings.display.theme);
        if let Some(h) = hwnd {
            let _ = aoqi_win32::set_dark_titlebar(h, palette.is_dark);
            let _ = aoqi_win32::set_window_corners(h, true);
            let (br, bg, bb) = theme_border_rgb(self.settings.display.theme);
            let _ = aoqi_win32::set_window_border_color(h, br, bg, bb);
            let _ = aoqi_win32::set_window_topmost(h, self.settings.game.topmost);
        }
        tool_win.set_window_level(if self.settings.game.topmost {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });

        let surface = self
            .descriptors
            .wgpu_instance
            .create_surface(Arc::clone(&tool_win))
            .context("failed to create wgpu surface for detached automation window")?;
        let caps = surface.get_capabilities(&self.descriptors.adapter);
        let surface_format = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ]
        .into_iter()
        .find(|fmt| caps.formats.contains(fmt))
        .or_else(|| caps.formats.first().copied())
        .unwrap_or(self.surface_format);

        let raw_size = tool_win.inner_size();
        let size = PhysicalSize::new(raw_size.width.max(1), raw_size.height.max(1));
        configure_surface(
            &surface,
            &self.descriptors.adapter,
            &self.descriptors.device,
            surface_format,
            size,
            30, // Low-power tear-free Fifo for the auxiliary control window
            self.hardware.display.refresh_hz,
        );

        let egui_ctx = egui::Context::default();
        egui_ctx.set_zoom_factor(scale.zoom);
        egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let _ = install_cjk_fonts(&egui_ctx, &self.font_db);
        let _ = apply_theme(&egui_ctx, self.settings.display.theme);

        let mut egui_winit = egui_winit::State::new(
            egui_ctx,
            egui::ViewportId::ROOT,
            tool_win.as_ref(),
            Some(tool_win.scale_factor() as f32),
            None,
            None,
        );
        egui_winit.set_max_texture_side(self.descriptors.limits.max_texture_dimension_2d as usize);

        let egui_renderer = egui_wgpu::Renderer::new(
            &self.descriptors.device,
            surface_format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                depth_stencil_format: None,
                dithering: false,
                predictable_texture_filtering: false,
            },
        );

        self.logger.log_src(
            LogLevel::Info,
            "ui",
            format!(
                "独立辅助控制窗口已就绪 ({}x{}, format={:?})",
                size.width, size.height, surface_format
            ),
        );

        let now = Instant::now();
        Ok(ToolWindowRuntime {
            egui_renderer,
            surface,
            egui_winit,
            window: tool_win,
            hwnd,
            surface_format,
            size,
            visible: false,
            dirty: true,
            urgent_redraw: true,
            last_draw: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            user_moved: false,
        })
    }

    /// Snaps the detached Automation Control Window cleanly beside the right edge
    /// of the main game window, clamped inside the current monitor bounds.
    fn position_tool_window_beside_game(&self) {
        let Some(tw) = self.tool_window.as_ref() else {
            return;
        };
        let Ok(game_pos) = self.window.outer_position() else {
            return;
        };
        let game_outer = self.window.outer_size();
        let tool_outer = tw.window.outer_size();
        let gap = 8i32;

        let mut x = game_pos.x + game_outer.width as i32 + gap;
        let mut y = game_pos.y;

        if let Some(mon) = self
            .window
            .current_monitor()
            .or_else(|| self.window.primary_monitor())
        {
            let mpos = mon.position();
            let msize = mon.size();
            let m_right = mpos.x + msize.width as i32;
            let m_bottom = mpos.y + msize.height as i32;
            let tw_w = tool_outer.width as i32;
            let tw_h = tool_outer.height as i32;

            if x + tw_w > m_right {
                // Try docking on the left edge of the game window if right edge lacks room;
                // otherwise clamp cleanly flush inside the right edge of the monitor.
                let left_x = game_pos.x - tw_w - gap;
                x = if left_x >= mpos.x {
                    left_x
                } else {
                    (m_right - tw_w - 8).max(mpos.x)
                };
            }
            if y + tw_h > m_bottom {
                y = (m_bottom - tw_h - 40).max(mpos.y);
            }
            if y < mpos.y {
                y = mpos.y;
            }
        }
        tw.window.set_outer_position(PhysicalPosition::new(x, y));
    }

    fn handle_tool_window_event(&mut self, event: WindowEvent) {
        match &event {
            WindowEvent::CloseRequested => {
                // Closing the detached Automation Control Window ONLY hides it; the game keeps running!
                self.settings.display.sidebar_collapsed = true;
                if let Some(tw) = self.tool_window.as_mut() {
                    tw.visible = false;
                    tw.window.set_visible(false);
                }
                self.ui_dirty = true;
                self.ui_urgent_redraw = true;
                return;
            }
            WindowEvent::Resized(new_size) => {
                if new_size.width > 0 && new_size.height > 0 {
                    if let Some(tw) = self.tool_window.as_mut() {
                        tw.size = *new_size;
                        configure_surface(
                            &tw.surface,
                            &self.descriptors.adapter,
                            &self.descriptors.device,
                            tw.surface_format,
                            tw.size,
                            30,
                            self.hardware.display.refresh_hz,
                        );
                        tw.dirty = true;
                        tw.urgent_redraw = true;
                    }
                }
            }
            WindowEvent::Moved(_) => {
                if let Some(tw) = self.tool_window.as_mut() {
                    if tw.visible {
                        tw.user_moved = true;
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        logical_key: Key::Named(NamedKey::F2),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                self.settings.display.sidebar_collapsed = true;
                if let Some(tw) = self.tool_window.as_mut() {
                    tw.visible = false;
                    tw.window.set_visible(false);
                }
                self.ui_dirty = true;
                self.ui_urgent_redraw = true;
                return;
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(tw) = self.tool_window.as_mut() {
                    let inner = tw.window.inner_size();
                    if inner.width > 0 && inner.height > 0 && inner != tw.size {
                        tw.size = inner;
                        configure_surface(
                            &tw.surface,
                            &self.descriptors.adapter,
                            &self.descriptors.device,
                            tw.surface_format,
                            tw.size,
                            30,
                            self.hardware.display.refresh_hz,
                        );
                    }
                    tw.dirty = true;
                    tw.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.render_tool_window(None);
                return;
            }
            _ => {}
        }

        if let Some(tw) = self.tool_window.as_mut() {
            let resp = tw.egui_winit.on_window_event(&tw.window, &event);
            if resp.repaint {
                tw.dirty = true;
                if !matches!(&event, WindowEvent::CursorMoved { .. }) {
                    tw.urgent_redraw = true;
                }
            }
        }
    }

    pub fn render_tool_window(&mut self, smoke_capture_path: Option<&Path>) {
        if self.tool_window.is_none() {
            return;
        }
        let (size, surface_format) = {
            let tw = self.tool_window.as_ref().unwrap();
            if tw.size.width == 0 || tw.size.height == 0 {
                if smoke_capture_path.is_none() {
                    return;
                }
                (
                    PhysicalSize::new(TOOL_WINDOW_WIDTH as u32, TOOL_WINDOW_HEIGHT as u32),
                    tw.surface_format,
                )
            } else {
                (tw.size, tw.surface_format)
            }
        };

        let surface_texture = if smoke_capture_path.is_none() {
            let tw = self.tool_window.as_ref().unwrap();
            match tw.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(tex)
                | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => Some(tex),
                wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                    configure_surface(
                        &tw.surface,
                        &self.descriptors.adapter,
                        &self.descriptors.device,
                        surface_format,
                        size,
                        30,
                        self.hardware.display.refresh_hz,
                    );
                    return;
                }
                wgpu::CurrentSurfaceTexture::Timeout
                | wgpu::CurrentSurfaceTexture::Occluded
                | wgpu::CurrentSurfaceTexture::Validation => return,
            }
        } else {
            None
        };

        self.refresh_ui_snapshots_if_needed();

        let (raw_input, scale_factor, tool_ctx) = {
            let tw = self.tool_window.as_mut().unwrap();
            let mut raw = tw.egui_winit.take_egui_input(&tw.window);
            let sf = tw.window.scale_factor() as f32;
            if smoke_capture_path.is_some() && raw.screen_rect.is_none() {
                raw.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::Vec2::new(
                        size.width as f32 / sf.max(0.5),
                        size.height as f32 / sf.max(0.5),
                    ),
                ));
            }
            (raw, sf, tw.egui_winit.egui_ctx().clone())
        };

        let stage_load = self.stage_load();
        let pending_login = self.pending_login_url.as_deref();
        let login_status = self.login_status_text.as_str();
        let toast_msg = self.toast.as_ref().map(|(m, _)| m.as_str());
        let mut actions = Vec::new();
        let mut full_output = tool_ctx.run_ui(raw_input, |ui| {
            let mut view = UiViewData {
                settings: &mut self.settings,
                hardware: &self.hardware,
                telemetry: &self.latest_telemetry,
                ram_series: &self.cached_ram_series,
                fps_series: &self.cached_fps_series,
                automation: &self.cached_automation_snap,
                world: &self.cached_world_snap,
                recent_logs: &self.cached_recent_logs,
                recent_ei_calls: &self.cached_recent_ei,
                recent_packets: &self.cached_recent_packets,
                stage_texture: None,
                stage_load,
                login_phase: self.login_phase,
                pending_login_url: pending_login,
                external_page: self.external_page.as_ref().map(ExternalPage::prompt),
                login_status_text: login_status,
                saved_replays: &self.saved_replays,
                formations: &self.formations,
                toast_message: toast_msg,
            };
            actions = self.ui_app.draw_control_window(&tool_ctx, ui, &mut view);
        });
        let used_rect_w = tool_ctx.globally_used_rect().width();

        let effective_ppp = if full_output.pixels_per_point.is_finite()
            && full_output.pixels_per_point > 0.1
        {
            full_output.pixels_per_point
        } else {
            scale_factor.max(0.5)
        };
        let clipped_primitives = tool_ctx.tessellate(full_output.shapes, effective_ppp);
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size.width, size.height],
            pixels_per_point: effective_ppp,
        };

        if let Some(tw) = self.tool_window.as_mut() {
            tw.egui_winit
                .handle_platform_output(&tw.window, full_output.platform_output);
            for (id, image_deltas) in full_output.textures_delta.set.drain() {
                for image_delta in &image_deltas {
                    tw.egui_renderer.update_texture(
                        &self.descriptors.device,
                        &self.descriptors.queue,
                        id,
                        image_delta,
                    );
                }
            }

            if let Some(out_path) = smoke_capture_path {
                match capture_composite_png(
                    &self.descriptors.device,
                    &self.descriptors.queue,
                    &mut tw.egui_renderer,
                    surface_format,
                    size.width,
                    size.height,
                    &clipped_primitives,
                    &screen_descriptor,
                    out_path,
                ) {
                    Ok((w, h, bytes)) => {
                        self.logger.log_src(
                            LogLevel::Info,
                            "smoke",
                            format!(
                                "TOOL_SNAP tab={:?} size={w}x{h} ppp={effective_ppp:.2} logical_w={:.1} used_w={used_rect_w:.1} bytes={bytes} path={}",
                                self.settings.display.panel_tab,
                                size.width as f32 / effective_ppp,
                                out_path.display()
                            ),
                        );
                    }
                    Err(err) => {
                        self.logger.log_src(
                            LogLevel::Error,
                            "smoke",
                            format!("独立辅助窗口 QA 截图失败: {err:#}"),
                        );
                        self.smoke_error = Some(err);
                    }
                }
            } else if let Some(surface_texture) = surface_texture {
                let mut encoder = self.descriptors.device.create_command_encoder(
                    &wgpu::CommandEncoderDescriptor {
                        label: Some("aoqi tool window egui encoder"),
                    },
                );
                let mut command_buffers = tw.egui_renderer.update_buffers(
                    &self.descriptors.device,
                    &self.descriptors.queue,
                    &mut encoder,
                    &clipped_primitives,
                    &screen_descriptor,
                );
                {
                    let surface_view = surface_texture
                        .texture
                        .create_view(&wgpu::TextureViewDescriptor::default());
                    let mut render_pass = encoder
                        .begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("aoqi tool window pass"),
                            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                view: &surface_view,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: wgpu::LoadOp::Clear(wgpu::Color {
                                        r: 0.04,
                                        g: 0.07,
                                        b: 0.12,
                                        a: 1.0,
                                    }),
                                    store: wgpu::StoreOp::Store,
                                },
                                depth_slice: None,
                            })],
                            ..Default::default()
                        })
                        .forget_lifetime();
                    tw.egui_renderer.render(
                        &mut render_pass,
                        &clipped_primitives,
                        &screen_descriptor,
                    );
                }
                command_buffers.push(encoder.finish());
                self.descriptors.queue.submit(command_buffers);
                tw.window.pre_present_notify();
                self.descriptors.queue.present(surface_texture);
            }

            for id in full_output.textures_delta.free.drain() {
                tw.egui_renderer.free_texture(&id);
            }
            tw.last_draw = Instant::now();
            tw.dirty = false;
            tw.urgent_redraw = false;
        }

        self.sync_direct_settings();
        if !actions.is_empty() {
            self.handle_ui_actions(actions);
            self.ui_snapshots_dirty = true;
            self.ui_dirty = true;
            self.mark_tool_window_dirty();
        }
    }

    /// Toggles 1080P Cinema / Borderless Fullscreen mode (`F11` / Topbar「1080P」).
    pub fn set_fullscreen_cinema(&mut self, enabled: bool) {
        self.ui_app.state.fullscreen_cinema = enabled;
        if let Some(h) = self.hwnd {
            let _ = aoqi_win32::set_window_corners(h, !enabled);
        }
        if self.smoke_cfg.is_none() {
            if enabled {
                self.window
                    .set_fullscreen(Some(Fullscreen::Borderless(None)));
            } else {
                self.window.set_fullscreen(None);
            }
        }
        self.ui_dirty = true;
        self.show_toast(if enabled {
            "已进入 1080P 全屏影院模式（按 F11 或 Esc 退出）".to_owned()
        } else {
            "已退出 1080P 全屏模式".to_owned()
        });
    }

    pub fn show_toast(&mut self, msg: String) {
        self.toast = Some((msg, Instant::now() + TOAST_TTL));
        self.ui_dirty = true;
    }

    pub fn broadcast_ipc(&self, event: EngineEvent) {
        if let Some(server) = self.ipc_server.as_ref() {
            server.broadcast_event(event);
        }
    }

    pub fn effective_target_fps(&self) -> u32 {
        if self.settings.performance.headless_grind_0fps
            || matches!(self.settings.performance.preset, PerformancePreset::HeadlessGrind)
        {
            return 0;
        }
        match self.settings.performance.fps_target {
            FrameRateTarget::Auto => self
                .hardware
                .resolve_fps(FrameRateTarget::Auto, self.settings.performance.preset),
            explicit => explicit.as_fps().unwrap_or(self.settings.performance.target_fps),
        }
    }

    pub fn reconfigure_surface_if_fps_changed(&mut self) {
        let target_fps = self.effective_target_fps();
        if target_fps == self.surface_target_fps {
            return;
        }
        self.surface_target_fps = target_fps;
        if self.size.width > 0 && self.size.height > 0 {
            configure_surface(
                &self.surface,
                &self.descriptors.adapter,
                &self.descriptors.device,
                self.surface_format,
                self.size,
                target_fps,
                self.hardware.display.refresh_hz,
            );
        }
    }

    fn sync_automation_eco_throttle(&mut self) {
        let daily_running =
            self.cached_automation_snap.daily.active && !self.cached_automation_snap.daily.paused;
        let queue_running = self.cached_automation_snap.queue.state == QueueRunState::Running;
        let active_automation = daily_running || queue_running;

        let desired_cap = if active_automation
            && self.settings.performance.automation_eco_throttle
            && !self.is_headless_paused()
        {
            if !self.window_focused {
                // Unfocused automation: drop GPU presentation to 15 FPS so Daily & Queue Xt
                // packets run at 100% speed with ~75% lower GPU/CPU footprint.
                Some(15)
            } else if self
                .hardware
                .gpu
                .as_ref()
                .is_some_and(|g| g.tier.is_low_spec_tier())
                || matches!(self.settings.performance.preset, PerformancePreset::Potato)
            {
                // Foreground automation on entry Intel/AMD iGPU or Potato PCs: cap to 30 FPS
                // so AVM2 & socket automation stay silky responsive with zero jitter.
                Some(30)
            } else {
                // High-spec / mainstream foreground play: keep full 60/90/120 FPS!
                None
            }
        } else {
            None
        };

        self.automation_eco_active = desired_cap.is_some();
        if let Some(engine) = self.engine.as_mut() {
            engine.set_automation_fps_cap(desired_cap);
        }
    }

    pub(super) fn is_headless_paused(&self) -> bool {
        self.settings.performance.headless_grind_0fps
            || self
                .engine
                .as_ref()
                .is_some_and(|e| e.low_spec_state().headless_render_paused)
    }

    fn is_window_minimized(&self) -> bool {
        self.window.is_minimized().unwrap_or(false) || self.size.width == 0 || self.size.height == 0
    }

    fn handle_window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        match &event {
            WindowEvent::CloseRequested => {
                if self.smoke_cfg.is_none() && self.settings.game.confirm_close
                    && !aoqi_win32::dialogs::confirm(self.hwnd.unwrap_or(0), "退出奥奇传说", "退出游戏并停止当前任务？") {
                    return;
                }
                self.shutdown_requested = true;
                self.shutdown_cleanup();
                event_loop.exit();
                return;
            }
            WindowEvent::Resized(new_size) => {
                if new_size.width > 0 && new_size.height > 0 {
                    self.size = *new_size;
                    configure_surface(
                        &self.surface,
                        &self.descriptors.adapter,
                        &self.descriptors.device,
                        self.surface_format,
                        self.size,
                        self.effective_target_fps(),
                        self.hardware.display.refresh_hz,
                    );
                    self.ui_dirty = true;
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        logical_key: Key::Named(NamedKey::F2),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } if !self.ui_app.state.fullscreen_cinema => {
                self.settings.display.sidebar_collapsed =
                    !self.settings.display.sidebar_collapsed;
                self.tool_window_focus_requested = !self.settings.display.sidebar_collapsed;
                self.sync_tool_window_visibility(event_loop);
                self.ui_dirty = true;
                self.ui_urgent_redraw = true;
                return;
            }
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        logical_key: Key::Named(NamedKey::F11),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                let next = !self.ui_app.state.fullscreen_cinema;
                self.set_fullscreen_cinema(next);
                return;
            }
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        logical_key: Key::Named(NamedKey::Escape),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } if self.ui_app.state.fullscreen_cinema => {
                self.set_fullscreen_cinema(false);
                return;
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                // Re-query current monitor in case window moved between 1080p/2K/4K/60Hz/120Hz screens.
                let new_display = detect_window_display_spec(&self.window);
                if new_display != self.hardware.display {
                    if let Some(gpu) = self.hardware.gpu.clone() {
                        self.hardware.apply_live_gpu_and_display(gpu, new_display);
                    } else {
                        self.hardware.display = new_display;
                    }
                }
                let inner = self.window.inner_size();
                if inner.width > 0 && inner.height > 0 && inner != self.size {
                    self.size = inner;
                    configure_surface(
                        &self.surface,
                        &self.descriptors.adapter,
                        &self.descriptors.device,
                        self.surface_format,
                        self.size,
                        self.effective_target_fps(),
                        self.hardware.display.refresh_hz,
                    );
                }
                self.ui_dirty = true;
                self.window.request_redraw();
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = *occluded;
                if !*occluded {
                    self.ui_dirty = true;
                    self.window.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = *mods;
            }
            WindowEvent::Focused(focused) => {
                self.window_focused = *focused;
                self.sync_automation_eco_throttle();
                if let Some(engine) = self.engine.as_mut() {
                    let _ = engine.handle_event(if *focused {
                        PlayerEvent::FocusGained
                    } else {
                        PlayerEvent::FocusLost
                    });
                }
            }
            WindowEvent::RedrawRequested => {
                self.render_frame(None);
                return;
            }
            _ => {}
        }

        // Let egui observe window events first (allow Tab to reach Flash when egui doesn't want keyboard).
        let skip_egui_tab = matches!(
            &event,
            WindowEvent::KeyboardInput {
                event: winit::event::KeyEvent {
                    logical_key: Key::Named(NamedKey::Tab),
                    ..
                },
                ..
            }
        ) && !self.egui_winit.egui_ctx().egui_wants_keyboard_input();

        let egui_resp = if skip_egui_tab {
            egui_winit::EventResponse {
                repaint: false,
                consumed: false,
            }
        } else {
            self.egui_winit.on_window_event(&self.window, &event)
        };

        // Route stage input cleanly without letting CentralPanel's `egui_wants_pointer_input()`
        // swallow clicks, and coalesce high-frequency CursorMoved so 1000Hz mice never stall VSync!
        let routed_to_stage = if self.login_session.is_none()
            && !self.is_headless_paused() && self.engine.is_some() {
            self.forward_event_to_stage(&event, egui_resp.consumed)
        } else {
            false
        };

        // Schedule UI repaints intelligently:
        // - Discrete UI interactions (button clicks, typing, scrolling outside stage) redraw immediately
        //   (throttled to <= 125 Hz) so sidebar/topbar clicks respond in < 8 ms!
        // - Raw CursorMoved NEVER forces a synchronous VSync stall; on_about_to_wait paints smoothly at 60 FPS.
        if egui_resp.repaint {
            let is_cursor_move = matches!(&event, WindowEvent::CursorMoved { .. });
            if !routed_to_stage {
                self.ui_dirty = true;
                if !is_cursor_move {
                    self.ui_urgent_redraw = true;
                }
            } else if !is_cursor_move {
                // Discrete click/key on stage still marks ui_dirty so egui clears focus rings / popups cleanly.
                self.ui_dirty = true;
            }
        }
    }

    fn current_pixels_per_point(&self) -> f64 {
        let ppp = f64::from(self.egui_winit.egui_ctx().pixels_per_point());
        if ppp.is_finite() && ppp > 0.1 {
            ppp
        } else {
            self.window.scale_factor().max(0.5)
        }
    }

    /// Returns `true` when physical cursor position `pos` hits the unobstructed
    /// Flash stage (not over topbar/sidebar, not over an open egui ComboBox/modal
    /// layer, not over a stage overlay button, and not while dragging an egui widget).
    fn can_route_pointer_to_stage(&self, pos: PhysicalPosition<f64>) -> bool {
        if self.is_headless_paused() || self.engine.is_none() {
            return false;
        }
        let Some(stage_rect) = self.last_stage_rect else {
            return false;
        };
        should_route_pointer_to_stage(
            self.egui_winit.egui_ctx(),
            pos,
            stage_rect,
            &self.last_stage_overlay_rects,
            self.current_pixels_per_point(),
        )
    }

    /// Flushes any coalesced stage `MouseMove` coordinate into `AoqiFlashEngine`.
    fn flush_pending_stage_mouse(&mut self, force: bool) {
        let Some((x, y)) = self.pending_stage_mouse else {
            return;
        };
        if !force && self.last_stage_mouse_sent.elapsed() < STAGE_MOUSE_COALESCE_INTERVAL {
            return;
        }
        self.pending_stage_mouse = None;
        self.last_stage_mouse_sent = Instant::now();
        if let Some(engine) = self.engine.as_mut() {
            let _ = engine.handle_event(PlayerEvent::MouseMove { x, y });
        }
    }

    fn forward_event_to_stage(&mut self, event: &WindowEvent, egui_consumed: bool) -> bool {
        let egui_wants_kb = self.egui_winit.egui_ctx().egui_wants_keyboard_input();
        let ppp = self.current_pixels_per_point();

        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse_pos = *position;
                let Some(stage_rect) = self.last_stage_rect else {
                    return false;
                };
                if self.stage_pointer_down {
                    let (x, y) = window_pos_to_stage_clamped(*position, stage_rect, ppp);
                    self.pending_stage_mouse = Some((x, y));
                    self.flush_pending_stage_mouse(false);
                    return true;
                }
                if self.can_route_pointer_to_stage(*position) {
                    if let Some((x, y)) = window_pos_to_stage(*position, stage_rect, ppp) {
                        self.pending_stage_mouse = Some((x, y));
                        self.flush_pending_stage_mouse(false);
                        return true;
                    }
                }
                false
            }
            WindowEvent::CursorLeft { .. } => {
                self.pending_stage_mouse = None;
                if let Some(engine) = self.engine.as_mut() {
                    let _ = engine.handle_event(PlayerEvent::MouseLeave);
                }
                false
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let ruffle_btn = winit_mouse_button_to_ruffle(*button);
                let Some(stage_rect) = self.last_stage_rect else {
                    return false;
                };
                match state {
                    ElementState::Pressed => {
                        if self.can_route_pointer_to_stage(self.mouse_pos) {
                            if let Some((x, y)) =
                                window_pos_to_stage(self.mouse_pos, stage_rect, ppp)
                            {
                                // Release any sidebar TextEdit focus so keyboard/chat immediately works in Flash.
                                self.egui_winit.egui_ctx().memory_mut(|m| {
                                    if let Some(focused_id) = m.focused() {
                                        m.surrender_focus(focused_id);
                                    }
                                });
                                self.stage_pointer_down = true;
                                self.pending_stage_mouse = Some((x, y));
                                self.flush_pending_stage_mouse(true);
                                let rendered_now = if let Some(engine) = self.engine.as_mut() {
                                    let _ = engine.handle_event(PlayerEvent::MouseDown {
                                        x,
                                        y,
                                        button: ruffle_btn,
                                        index: None,
                                    });
                                    engine.render_if_dirty_immediate()
                                } else {
                                    false
                                };
                                if rendered_now {
                                    self.sync_stage_texture();
                                    self.ui_dirty = true;
                                    self.ui_urgent_redraw = true;
                                }
                                return true;
                            }
                        }
                        false
                    }
                    ElementState::Released => {
                        let was_dragging_stage = self.stage_pointer_down;
                        self.stage_pointer_down = false;
                        let pos_opt = if was_dragging_stage {
                            Some(window_pos_to_stage_clamped(
                                self.mouse_pos,
                                stage_rect,
                                ppp,
                            ))
                        } else if self.can_route_pointer_to_stage(self.mouse_pos) {
                            window_pos_to_stage(self.mouse_pos, stage_rect, ppp)
                        } else {
                            None
                        };
                        if let Some((x, y)) = pos_opt {
                            self.pending_stage_mouse = Some((x, y));
                            self.flush_pending_stage_mouse(true);
                            let rendered_now = if let Some(engine) = self.engine.as_mut() {
                                let _ = engine.handle_event(PlayerEvent::MouseUp {
                                    x,
                                    y,
                                    button: ruffle_btn,
                                });
                                engine.render_if_dirty_immediate()
                            } else {
                                false
                            };
                            if rendered_now {
                                self.sync_stage_texture();
                                self.ui_dirty = true;
                                self.ui_urgent_redraw = true;
                            }
                            return true;
                        }
                        false
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.can_route_pointer_to_stage(self.mouse_pos) {
                    self.flush_pending_stage_mouse(true);
                    let ruffle_delta = winit_wheel_to_ruffle(*delta);
                    let rendered_now = if let Some(engine) = self.engine.as_mut() {
                        let _ = engine.handle_event(PlayerEvent::MouseWheel {
                            delta: ruffle_delta,
                        });
                        engine.render_if_dirty_immediate()
                    } else {
                        false
                    };
                    if rendered_now {
                        self.sync_stage_texture();
                        self.ui_dirty = true;
                        self.ui_urgent_redraw = true;
                    }
                    return true;
                }
                false
            }
            WindowEvent::KeyboardInput { event: key_ev, .. } => {
                if !egui_consumed && !egui_wants_kb {
                    let key = winit_input_to_ruffle_key_descriptor(key_ev);
                    if let Some(engine) = self.engine.as_mut() {
                        match key_ev.state {
                            ElementState::Pressed => {
                                let _ = engine.handle_event(PlayerEvent::KeyDown { key });
                                if let Some(code) =
                                    winit_to_ruffle_text_control(key_ev, self.modifiers)
                                {
                                    let _ = engine.handle_event(PlayerEvent::TextControl { code });
                                } else if let Some(ref text) = key_ev.text {
                                    for codepoint in text.chars() {
                                        if !codepoint.is_control() {
                                            let _ = engine.handle_event(PlayerEvent::TextInput {
                                                codepoint,
                                            });
                                        }
                                    }
                                }
                            }
                            ElementState::Released => {
                                let _ = engine.handle_event(PlayerEvent::KeyUp { key });
                            }
                        }
                    }
                    return true;
                }
                false
            }
            WindowEvent::Ime(ime) => {
                if !egui_consumed && !egui_wants_kb {
                    if let Some(engine) = self.engine.as_mut() {
                        match ime {
                            Ime::Preedit(text, cursor) => {
                                let _ = engine.handle_event(PlayerEvent::Ime(ImeEvent::Preedit(
                                    text.clone(),
                                    *cursor,
                                )));
                            }
                            Ime::Commit(text) => {
                                let _ = engine
                                    .handle_event(PlayerEvent::Ime(ImeEvent::Commit(text.clone())));
                            }
                            Ime::Enabled | Ime::Disabled => {}
                        }
                    }
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn on_about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutdown_requested {
            self.shutdown_cleanup();
            event_loop.exit();
            return;
        }

        let now = Instant::now();

        self.sync_companion(event_loop, now);
        if self.ui_app.state.battle_card.as_ref().is_some_and(|(end, _, _)| *end <= now) {
            self.ui_app.state.battle_card = None;
            self.ui_dirty = true;
        }
        if self.ui_app.state.battle_card.is_none() && self.card_images.iter().any(Option::is_some) {
            self.card_images = [None, None];
            self.ui_dirty = true;
        }

        // Expire transient toast cleanly.
        if let Some((_, expires_at)) = &self.toast {
            if now >= *expires_at {
                self.toast = None;
                self.ui_dirty = true;
            }
        }

        // Poll IPC, embedded login, observed Xt packets, and AutomationHub.
        self.drain_ipc_commands();
        if self.shutdown_requested {
            self.shutdown_cleanup();
            event_loop.exit();
            return;
        }
        self.poll_web_login();
        self.drain_observed_packets();
        self.drive_automation(now);

        // Periodic telemetry sampling (every 1s) + soft-limit auto-trim.
        if now.duration_since(self.last_telemetry_sample) >= TELEMETRY_SAMPLE_INTERVAL {
            self.sample_telemetry_now();
            self.enforce_soft_memory_guard(now);
            self.ui_dirty = true;
        }

        // Periodic log/CSV rotation maintenance (every 30s).
        if now.duration_since(self.last_maintenance_at) >= MAINTENANCE_INTERVAL {
            self.last_maintenance_at = now;
            self.logger.maintain();
            self.telemetry_history.maintain_csv();
        }

        let minimized = self.is_window_minimized();
        let bg_sleep = minimized && self.settings.performance.background_sleep;
        let headless = self.is_headless_paused();
        if headless || minimized || self.occluded || self.engine.is_none() {
            self.frame_pacing.reset();
        }
        self.sync_automation_eco_throttle();
        self.sync_win11_power_profile(headless || bg_sleep || (self.automation_eco_active && !self.window_focused));

        // Tick AoqiFlashEngine on drift-compensated precision 30/60/90/120 FPS schedule.
        let tick_interval = self.desired_tick_interval(headless, bg_sleep);
        let mut present_due = false;

        if now >= self.next_tick_at {
            // Flush any coalesced stage mouse hover before ticking Flash so button hover states stay crisp at 60 Hz!
            self.flush_pending_stage_mouse(true);

            let dt_ms = now.duration_since(self.last_tick).as_secs_f64() * 1000.0;
            self.last_tick = now;
            self.next_tick_at += tick_interval;
            if now.duration_since(self.next_tick_at) > Duration::from_millis(60) {
                self.next_tick_at = now + tick_interval;
            }

            if let Some(engine) = self.engine.as_mut() {
                let work_t0 = Instant::now();
                let report = engine.tick_and_render(dt_ms, minimized || self.occluded);
                let work_ms = work_t0.elapsed().as_secs_f32() * 1000.0;
                present_due = report.present_due;
                if report.present_due {
                    if self.frame_times_ms.len() >= 120 {
                        self.frame_times_ms.pop_front();
                    }
                    self.frame_times_ms.push_back(work_ms);
                }
                if let Some(err) = engine.last_download_error() {
                    self.last_error_message = Some(err);
                }
                if !report.ui_actions.is_empty() {
                    self.handle_host_actions(report.ui_actions);
                }
                self.sync_stage_texture();
            }
        }

        // Reconcile detached Automation Control Window visibility (lazy creation / show / hide).
        self.sync_tool_window_visibility(event_loop);

        // Request UI redraws cleanly without VSync-stalling on 1000Hz mouse moves:
        // - Urgent discrete UI interactions (clicks/typing/scroll) present within <= 6 ms.
        // - Hover/dirty updates & Flash renders coalesce cleanly onto the active 30/60/90/120 FPS cadence.
        let should_present = !minimized && !self.occluded;
        if should_present {
            let ui_interval = if headless || self.engine.is_none() {
                HEADLESS_UI_REFRESH
            } else {
                tick_interval
            };
            let since_ui = now.duration_since(self.last_ui_draw);
            let urgent_gate = tick_interval.min(Duration::from_millis(6));
            let dirty_gate = tick_interval.min(Duration::from_millis(14));
            let want_urgent = self.ui_urgent_redraw && since_ui >= urgent_gate;
            let want_dirty = self.ui_dirty && since_ui >= dirty_gate;
            if present_due || want_urgent || want_dirty || since_ui >= ui_interval {
                self.window.request_redraw();
            }
        }

        // Detached Automation Control Window redraws ONLY on input or relaxed 4 Hz telemetry tick
        // (zero GPU overhead when hidden, zero impact on main game 60/90/120 FPS pacing!).
        if let Some(tw) = self.tool_window.as_ref() {
            let tw_minimized =
                tw.window.is_minimized().unwrap_or(false) || tw.size.width == 0 || tw.size.height == 0;
            if tw.visible && !tw_minimized {
                let since_tool = now.duration_since(tw.last_draw);
                let want_tool_urgent = tw.urgent_redraw && since_tool >= Duration::from_millis(6);
                let want_tool_dirty = tw.dirty && since_tool >= Duration::from_millis(16);
                if want_tool_urgent || want_tool_dirty || since_tool >= TOOL_WINDOW_IDLE_REFRESH {
                    tw.window.request_redraw();
                }
            }
        }

        // Full AVM2 GC and forced heap compaction can stall a foreground battle.
        // Reserve those for background maintenance or severe memory pressure.
        let uptime_s = now.duration_since(self.started_at).as_secs();
        if !self.post_boot_gc_done && uptime_s >= 10 {
            self.post_boot_gc_done = true;
            if let Some(engine) = self.engine.as_mut() {
                if minimized || headless {
                    engine.trigger_gc();
                } else {
                    engine.soft_maintenance_trim();
                }
            }
            if minimized || headless {
                crate::mimalloc_collect_now();
                let _ = aoqi_win32::trim_current_process_working_set();
            }
            self.logger.log_src(
                LogLevel::Info,
                "memory",
                "已完成启动期 (10s) 闲置 GPU 纹理回收",
            );
        }
        if !self.post_boot_deep_gc_done && uptime_s >= 30 {
            self.post_boot_deep_gc_done = true;
            if let Some(engine) = self.engine.as_mut() {
                if minimized || headless {
                    engine.trigger_gc();
                } else {
                    engine.soft_maintenance_trim();
                }
                if !self.battle_mode_synced_live {
                    if let Ok(note) = engine.apply_battle_mode(self.settings.game.battle_mode.as_u8()) {
                        self.battle_mode_synced_live = true;
                        self.logger.log_src(
                            LogLevel::Info,
                            "battle",
                            format!("已原生同步游戏内战斗模式：{note}"),
                        );
                    }
                }
            }
            if minimized || headless {
                crate::mimalloc_collect_now();
                let _ = aoqi_win32::compact_current_process_heap();
                let _ = aoqi_win32::trim_current_process_working_set();
            }
            self.ram_slope_window.clear();
            self.sample_telemetry_now();
            self.settled_private_bytes = self.latest_telemetry.memory.private_bytes;
            let diag = self.engine.as_ref().map(|e| e.memory_diagnostics()).unwrap_or_default();
            self.logger.log_src(
                LogLevel::Info,
                "memory",
                format!(
                    "稳态基线已建立 (30s): Priv={} MB | WS={} MB | GPU Tex={} ({:.1} MB) | Evicted sh={} bm={}",
                    aoqi_protocol::format_mb(self.latest_telemetry.memory.private_bytes),
                    aoqi_protocol::format_mb(self.latest_telemetry.memory.working_set_bytes),
                    diag.live_textures,
                    diag.live_texture_bytes as f64 / (1024.0 * 1024.0),
                    diag.evicted_shapes_total,
                    diag.evicted_bitmaps_total
                ),
            );
        }

        // Automated visual QA smoke clicks, Xt probes, screenshot capture & clean exit.
        let (due_clicks, due_xts, due_snaps, due_sidebars) =
            if let Some(ref mut smoke) = self.smoke_cfg {
                let elapsed_secs = now.duration_since(self.started_at).as_secs_f64();
                let mut clicks = Vec::new();
                for click in &mut smoke.clicks {
                    if !click.fired && elapsed_secs >= click.at_secs {
                        click.fired = true;
                        clicks.push((click.stage_x, click.stage_y, click.at_secs));
                    }
                }
                let mut xts = Vec::new();
                for xt in &mut smoke.xts {
                    if !xt.fired && elapsed_secs >= xt.at_secs {
                        xt.fired = true;
                        xts.push((xt.ext.clone(), xt.cmd.clone(), xt.at_secs));
                    }
                }
                let mut snaps = Vec::new();
                for snap in &mut smoke.snaps {
                    if !snap.fired && elapsed_secs >= snap.at_secs {
                        snap.fired = true;
                        snaps.push((snap.path.clone(), snap.at_secs));
                    }
                }
                let mut sidebars = Vec::new();
                for sb in &mut smoke.sidebars {
                    if !sb.fired && elapsed_secs >= sb.at_secs {
                        sb.fired = true;
                        sidebars.push(sb.at_secs);
                    }
                }
                (clicks, xts, snaps, sidebars)
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };

        if !due_clicks.is_empty()
            || !due_xts.is_empty()
            || !due_snaps.is_empty()
            || !due_sidebars.is_empty()
        {
            let (phys_w, phys_h) = self.last_stage_phys_size;
            for (sx, sy, at_s) in due_clicks {
                let x = (sx / 960.0) * f64::from(phys_w.max(64));
                let y = (sy / 560.0) * f64::from(phys_h.max(64));
                if let Some(engine) = self.engine.as_mut() {
                    let _ = engine.handle_event(PlayerEvent::MouseMove { x, y });
                    let _ = engine.handle_event(PlayerEvent::MouseDown {
                        x,
                        y,
                        button: ruffle_core::events::MouseButton::Left,
                        index: None,
                    });
                    let _ = engine.handle_event(PlayerEvent::MouseUp {
                        x,
                        y,
                        button: ruffle_core::events::MouseButton::Left,
                    });
                    self.logger.log_src(
                        LogLevel::Info,
                        "smoke",
                        format!(
                            "已触发 E2E 舞台点击 ({sx:.0},{sy:.0}) @ {at_s:.1}s -> phys({x:.1},{y:.1})"
                        ),
                    );
                }
            }
            for (ext, cmd, at_s) in due_xts {
                if ext == "__ui__" {
                    match cmd.as_str() {
                        "clear_spinner" => {
                            self.handle_ui_actions(vec![aoqi_ui::UiAction::ClearLoadingSpinner]);
                        }
                        "battle_mode_1" => {
                            self.handle_ui_actions(vec![aoqi_ui::UiAction::SetBattleMode(
                                aoqi_protocol::BattleMode::Simplified,
                            )]);
                        }
                        "battle_mode_2" => {
                            self.handle_ui_actions(vec![aoqi_ui::UiAction::SetBattleMode(
                                aoqi_protocol::BattleMode::UltraFast,
                            )]);
                        }
                        "read_formation" => {
                            self.handle_ui_actions(vec![aoqi_ui::UiAction::ReadLiveFormation]);
                            let live = self.hub.live_formation();
                            self.logger.log_src(
                                LogLevel::Info,
                                "smoke_func",
                                format!(
                                    "LIVE_FORMATION_CHECK @ {at_s:.1}s cached={}",
                                    live.as_ref()
                                        .map(|f| format!("{} ({} pets)", f.name, f.slots.len()))
                                        .unwrap_or_else(|| "none".to_owned())
                                ),
                            );
                        }
                        "record_normal" => {
                            if self.settings.queue.stages.is_empty() {
                                self.settings.queue.stages.push(aoqi_protocol::QueueStage::new(
                                    "压测录制阶段",
                                    aoqi_protocol::GrindAction::Run,
                                    "ChallengeExtensionV2/1024_1",
                                ));
                            }
                            self.handle_ui_actions(vec![aoqi_ui::UiAction::ToggleRecordPacket(
                                aoqi_protocol::PacketRecordMode::NormalChallenge(0),
                            )]);
                        }
                        "suicide_guard" => {
                            let prev = self.settings.game.auto_recovery;
                            self.settings.game.auto_recovery = true;
                            self.handle_ui_actions(vec![aoqi_ui::UiAction::TriggerSuicideGrind]);
                            let toast_msg = self
                                .toast
                                .as_ref()
                                .map(|(m, _)| m.clone())
                                .unwrap_or_default();
                            self.settings.game.auto_recovery = prev;
                            self.logger.log_src(
                                LogLevel::Info,
                                "smoke_func",
                                format!("SUICIDE_GUARD_CHECK @ {at_s:.1}s toast='{toast_msg}'"),
                            );
                        }
                        "tab_daily" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Daily;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_queue" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Queue;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_battle" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Battle;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_accounts" | "tab_settings" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Accounts;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_resources" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Resources;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_activity" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Activity;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_story" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Story;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        "tab_other" => {
                            self.settings.display.panel_tab = aoqi_protocol::PanelTab::Other;
                            self.settings.display.sidebar_collapsed = false;
                            self.sync_tool_window_visibility(event_loop);
                            self.mark_tool_window_dirty();
                            self.ui_dirty = true;
                        }
                        _ => {}
                    }
                    continue;
                }
                if let Some(engine) = self.engine.as_ref() {
                    let before_out = self.packet_tap.stats().outbound_bytes;
                    match engine.send_xt(&ext, &cmd, &serde_json::json!({})) {
                        Ok(()) => {
                            let after_out = self.packet_tap.stats().outbound_bytes;
                            self.logger.log_src(
                                LogLevel::Info,
                                "smoke",
                                format!(
                                    "已通过原生 AVM2 发送只读 Xt 指令 {ext}/{cmd} @ {at_s:.1}s (out_bytes={before_out}->{after_out})"
                                ),
                            );
                        }
                        Err(err) => {
                            self.logger.log_src(
                                LogLevel::Warn,
                                "smoke",
                                format!("发送只读 Xt 指令 {ext}/{cmd} 失败: {err}"),
                            );
                        }
                    }
                }
            }
            for at_s in due_sidebars {
                if self.ui_app.state.fullscreen_cinema {
                    self.set_fullscreen_cinema(false);
                    self.settings.display.sidebar_collapsed = false;
                } else {
                    self.settings.display.sidebar_collapsed =
                        !self.settings.display.sidebar_collapsed;
                }
                self.ui_dirty = true;
                self.ui_urgent_redraw = true;
                self.logger.log_src(
                    LogLevel::Info,
                    "smoke",
                    format!(
                        "已切换控制中心侧栏 @ {at_s:.1}s -> collapsed={}",
                        self.settings.display.sidebar_collapsed
                    ),
                );
            }
            for (snap_path, at_s) in due_snaps {
                self.sync_stage_texture();
                self.sample_telemetry_now();
                let t = &self.latest_telemetry;
                let world = self.hub.world_snapshot();
                let tap = self.packet_tap.stats();
                let name = snap_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("snap");
                self.logger.log_src(
                    LogLevel::Info,
                    "scene_snap",
                    format!(
                        "SCENE_SNAP name={name} t={at_s:.1}s disp_fps={:.1} swf_fps={:.1} engine_work_avg={:.2}ms p95={:.2}ms p99={:.2}ms priv={}MB ws={}MB gpu_tex={}({:.1}MB) cache={}/{} pkts={} tasks={} daily_pts={:?} sidebar_collapsed={}",
                        t.fps,
                        t.swf_fps,
                        t.frame_time_avg_ms,
                        t.frame_time_p95_ms,
                        t.frame_time_p99_ms,
                        aoqi_protocol::format_mb(t.memory.private_bytes),
                        aoqi_protocol::format_mb(t.memory.working_set_bytes),
                        t.gpu_textures,
                        t.gpu_texture_bytes as f64 / (1024.0 * 1024.0),
                        t.cache_hits,
                        t.cache_misses,
                        tap.decoded_packets,
                        world.tasks.len(),
                        world.active_daily_points,
                        self.settings.display.sidebar_collapsed,
                    ),
                );
                if name.to_ascii_lowercase().contains("tool") {
                    self.settings.display.sidebar_collapsed = false;
                    self.sync_tool_window_visibility(event_loop);
                    // Run 1 warm-up pass so egui layout settles before screenshot capture.
                    self.render_tool_window(None);
                    self.render_tool_window(Some(&snap_path));
                } else {
                    self.render_frame(Some(&snap_path));
                }
            }
        }

        if let Some(smoke) = self.smoke_cfg.clone() {
            let smoke_elapsed = now.duration_since(self.started_at);
            if !self.smoke_captured && smoke_elapsed >= Duration::from_secs(smoke.duration_secs) {
                self.perform_smoke_capture(&smoke.screenshot_path);
                self.smoke_captured = true;
                self.shutdown_requested = true;
                self.shutdown_cleanup();
                event_loop.exit();
                return;
            }
        }

        // Compute exact WaitUntil wake-up deadline so CPU stays idle between frames!
        let next_ui_wake = if should_present {
            let ui_interval = if headless || self.engine.is_none() {
                HEADLESS_UI_REFRESH
            } else {
                tick_interval
            };
            self.last_ui_draw + ui_interval
        } else {
            now + Duration::from_millis(250)
        };
        let next_telemetry_wake = self.last_telemetry_sample + TELEMETRY_SAMPLE_INTERVAL;
        let mut wakeup = self.next_tick_at.min(next_ui_wake).min(next_telemetry_wake);
        if let Some(ref smoke) = self.smoke_cfg {
            let smoke_deadline = self.started_at + Duration::from_secs(smoke.duration_secs);
            wakeup = wakeup.min(smoke_deadline);
        }
        // Sub-millisecond wakeup clamp so locked 60 / 90 / 120 FPS never drifts.
        let min_sleep_dur = if tick_interval <= Duration::from_millis(12) {
            Duration::from_micros(400)
        } else {
            Duration::from_millis(1)
        };
        let min_sleep = now + min_sleep_dur;
        event_loop.set_control_flow(ControlFlow::WaitUntil(wakeup.max(min_sleep)));
    }

    fn desired_tick_interval(&self, headless: bool, bg_sleep: bool) -> Duration {
        if self.engine.is_none() {
            return HEADLESS_UI_REFRESH;
        }
        if headless {
            // Smooth 25 Hz AVM2 tick with 0 GPU renders.
            return Duration::from_millis(40);
        }
        if bg_sleep {
            let bg_fps = self.settings.performance.background_fps;
            if bg_fps == 0 {
                return Duration::from_millis(100);
            }
            let ns = 1_000_000_000u64 / u64::from(bg_fps.clamp(1, 60));
            return Duration::from_nanos(ns);
        }
        let mut fps = self.effective_target_fps();
        if fps == 0 {
            return HEADLESS_UI_REFRESH;
        }
        if self.automation_eco_active && !self.window_focused {
            // Keep AVM2 & Xt sockets ticking cleanly at 25 Hz while unfocused GPU presentation is 15 FPS.
            fps = fps.min(25);
        } else if self.automation_eco_active {
            fps = fps.min(30);
        }
        let ns = 1_000_000_000u64 / u64::from(fps.clamp(10, 120));
        Duration::from_nanos(ns)
    }

    fn perform_smoke_capture(&mut self, output_path: &Path) {
        // Ensure at least one layout pass has established exact stage_rect and rendered a Flash frame.
        if self.last_stage_rect.is_none() {
            self.run_headless_layout_warmup();
        }
        let headless = self.is_headless_paused();
        if !headless {
            if let Some(engine) = self.engine.as_mut() {
                let _ = engine.tick_and_render(16.67, false);
            }
        }
        self.sync_stage_texture();
        self.sample_telemetry_now();
        let t = &self.latest_telemetry;
        let world = self.hub.world_snapshot();
        let tap = self.packet_tap.stats();
        let live_form_summary = self
            .hub
            .live_formation()
            .map(|f| format!("{}({}pets)", f.name, f.slots.len()))
            .unwrap_or_else(|| "none".to_owned());
        let rec_stage0 = self
            .settings
            .queue
            .stages
            .first()
            .and_then(|s| Some(format!("{}/{}", s.recorded_ext.as_deref()?, s.recorded_cmd.as_deref()?)))
            .unwrap_or_else(|| "none".to_owned());
        let ls = self.engine.as_ref().map(|e| e.low_spec_state());
        let (int_w, int_h, eff_q) = ls.as_ref().map_or((0, 0, "none"), |s| {
            (s.internal_width, s.internal_height, s.effective_quality.as_str())
        });
        let gpu_tier_str = self
            .hardware
            .gpu
            .as_ref()
            .map_or("Unknown".to_owned(), |g| format!("{:?}/{:?}", g.vendor, g.tier));
        self.logger.log_src(
            LogLevel::Info,
            "smoke_summary",
            format!(
                "SOAK_SUMMARY win={}x{} stage={}x{} internal={}x{} res={:?} eff_q={} target_fps={} gpu='{}' ({}, {}) disp_fps={:.1} swf_fps={:.1} engine_work_avg={:.2}ms p95={:.2}ms p99={:.2}ms priv={}MB ws={}MB slope={} gpu_tex={} ({:.1}MB) pkts={} in_bytes={} out_bytes={} tasks={} daily_pts={:?} live_form='{}' rec_stage0='{}'",
                self.size.width,
                self.size.height,
                t.stage_width,
                t.stage_height,
                int_w,
                int_h,
                self.settings.performance.resolution,
                eff_q,
                t.target_fps,
                t.gpu_adapter_name,
                t.gpu_backend,
                gpu_tier_str,
                t.fps,
                t.swf_fps,
                t.frame_time_avg_ms,
                t.frame_time_p95_ms,
                t.frame_time_p99_ms,
                aoqi_protocol::format_mb(t.memory.private_bytes),
                aoqi_protocol::format_mb(t.memory.working_set_bytes),
                if t.ram_slope_samples < 10 { "insufficient".to_owned() }
                else { format!("{:+.2}MB/min", t.ram_slope_mb_per_min) },
                t.gpu_textures,
                t.gpu_texture_bytes as f64 / (1024.0 * 1024.0),
                tap.decoded_packets,
                tap.inbound_bytes,
                tap.outbound_bytes,
                world.tasks.len(),
                world.active_daily_points,
                live_form_summary,
                rec_stage0,
            ),
        );
        self.render_frame(Some(output_path));
    }

    fn run_headless_layout_warmup(&mut self) {
        let mut raw_input = self.egui_winit.take_egui_input(&self.window);
        let scale = self.window.scale_factor() as f32;
        if raw_input.screen_rect.is_none() {
            raw_input.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(
                    self.size.width as f32 / scale.max(0.5),
                    self.size.height as f32 / scale.max(0.5),
                ),
            ));
        }
        let t_egui_ui = Instant::now();
        let (frame_out, mut full_output) = self.run_ui_pass(raw_input);
        self.egui_ui_us_accum += t_egui_ui.elapsed().as_micros() as u64;
        // Never discard textures_delta.set (frame 1 uploads the egui font atlas!).
        for (id, image_deltas) in full_output.textures_delta.set.drain() {
            for image_delta in &image_deltas {
                self.egui_renderer.update_texture(
                    &self.descriptors.device,
                    &self.descriptors.queue,
                    id,
                    image_delta,
                );
            }
        }
        for id in full_output.textures_delta.free.drain() {
            self.egui_renderer.free_texture(&id);
        }
        self.apply_frame_layout_and_actions(frame_out, full_output.pixels_per_point);
    }

    fn refresh_ui_snapshots_if_needed(&mut self) {
        let now = Instant::now();
        let diag_visible = !self.ui_app.state.fullscreen_cinema
            && !self.settings.display.sidebar_collapsed
            && self.settings.display.panel_tab == aoqi_protocol::PanelTab::Diagnostics;

        let refresh_interval = if self.automation_eco_active && !self.window_focused {
            Duration::from_millis(500)
        } else {
            DIAG_REFRESH_INTERVAL
        };
        if self.ui_snapshots_dirty || now.duration_since(self.last_diag_refresh) >= refresh_interval {
            self.cached_automation_snap = self.hub.status_snapshot();
            self.ui_app.state.ride_status = self.feedback.ride.status();
            self.cached_world_snap = self.hub.world_snapshot();
            if diag_visible {
                self.cached_recent_logs = self.logger.recent();
                self.cached_recent_ei = self.bridge.recent_calls();
                self.cached_recent_packets = self.packet_tap.recent_packets();
            }
            self.last_diag_refresh = now;
            self.ui_snapshots_dirty = false;
        }
    }

    pub(super) fn companion_connected(&self) -> bool {
        self.cached_automation_snap.socket_connected
    }

    pub(super) fn stage_load(&self) -> StageLoad {
        match &self.engine {
            Some(engine) if engine.last_download_error().is_some() => StageLoad::Failed,
            Some(engine) if !engine.has_active_socket() && self.bridge.closed_movie_loaded() => StageLoad::Closed,
            Some(engine) if engine.root_movie_loaded() => StageLoad::Ready,
            None if self.engine_state == EngineState::Failed => StageLoad::Failed,
            None if self.engine_state == EngineState::Stopped => StageLoad::Stopped,
            _ => StageLoad::Loading,
        }
    }

    fn run_ui_pass(&mut self, raw_input: egui::RawInput) -> (UiFrameOutput, egui::FullOutput) {
        self.refresh_ui_snapshots_if_needed();

        let stage_tex = if self.engine.is_some() {
            self.stage_texture_id
        } else {
            None
        };
        let stage_load = self.stage_load();
        let pending_login = self.pending_login_url.as_deref();
        let login_status = self.login_status_text.as_str();
        let toast_msg = self.toast.as_ref().map(|(m, _)| m.as_str());

        let mut frame_out = UiFrameOutput::default();
        let ctx = self.egui_winit.egui_ctx().clone();
        let full_output = ctx.run_ui(raw_input, |ui| {
            let mut view = UiViewData {
                settings: &mut self.settings,
                hardware: &self.hardware,
                telemetry: &self.latest_telemetry,
                ram_series: &self.cached_ram_series,
                fps_series: &self.cached_fps_series,
                automation: &self.cached_automation_snap,
                world: &self.cached_world_snap,
                recent_logs: &self.cached_recent_logs,
                recent_ei_calls: &self.cached_recent_ei,
                recent_packets: &self.cached_recent_packets,
                stage_texture: stage_tex,
                stage_load,
                login_phase: self.login_phase,
                pending_login_url: pending_login,
                external_page: self.external_page.as_ref().map(ExternalPage::prompt),
                login_status_text: login_status,
                saved_replays: &self.saved_replays,
                formations: &self.formations,
                toast_message: toast_msg,
            };
            frame_out = self.ui_app.draw(&ctx, ui, &mut view);
        });

        (frame_out, full_output)
    }

    fn apply_frame_layout_and_actions(&mut self, frame_out: UiFrameOutput, pixels_per_point: f32) {
        self.last_stage_rect = frame_out.stage_rect;
        self.last_stage_overlay_rects = frame_out.stage_overlay_rects;
        self.stage_hovered = frame_out.stage_hovered;

        // Keep Flash stage texture 1:1 pixel-perfectly sized to `stage_rect` using the exact
        // `pixels_per_point` egui rendered with (zero sub-pixel bilinear blur on HiDPI Win11!).
        if let Some(rect) = frame_out.stage_rect {
            let scale = if pixels_per_point.is_finite() && pixels_per_point > 0.1 {
                f64::from(pixels_per_point)
            } else {
                self.window.scale_factor().max(0.5)
            };
            let phys_w = ((f64::from(rect.width()) * scale).round() as u32).clamp(64, 4096);
            let phys_h = ((f64::from(rect.height()) * scale).round() as u32).clamp(64, 4096);
            if (phys_w, phys_h) != self.last_stage_phys_size
                || (scale - self.last_stage_scale).abs() > 0.001
            {
                self.last_stage_phys_size = (phys_w, phys_h);
                self.last_stage_scale = scale;
                if let Some(engine) = self.engine.as_mut() {
                    engine.resize_stage(phys_w, phys_h, scale);
                    self.sync_stage_texture();
                }
                self.ui_dirty = true;
            }
        }

        // Propagate any direct settings slider edits (cache_max_mb, background_fps, gc_interval, strategy).
        self.sync_direct_settings();

        // Dispatch emitted UiActions and request an immediate refresh so toggles/buttons feel instant.
        if !frame_out.actions.is_empty() {
            self.handle_ui_actions(frame_out.actions);
            self.ui_snapshots_dirty = true;
            self.ui_dirty = true;
        }
    }

    fn sync_direct_settings(&mut self) {
        self.sync_window_scales();
        if self.settings.cache_max_mb != self.last_cache_max_mb {
            self.sync_cache_budget();
        }
        if self.settings.performance.background_fps != self.last_background_fps {
            self.last_background_fps = self.settings.performance.background_fps;
            if let Some(engine) = self.engine.as_mut() {
                engine.set_background_sleep(
                    self.settings.performance.background_sleep,
                    self.settings.performance.background_fps,
                );
            }
        }
        if self.settings.performance.gc_interval_secs != self.last_gc_interval_secs {
            self.last_gc_interval_secs = self.settings.performance.gc_interval_secs;
            if let Some(engine) = self.engine.as_mut() {
                engine.set_gc_interval_secs(self.settings.performance.gc_interval_secs);
            }
        }
        if self.settings.strategy != self.last_strategy {
            self.last_strategy = self.settings.strategy.clone();
            self.hub.apply_settings(&self.settings);
        }
    }

    fn sync_window_scales(&mut self) {
        let scales = (self.settings.game.window_scale, self.settings.game.function_window_scale);
        if scales == self.last_window_scales || self.ui_app.state.fullscreen_cinema {
            return;
        }
        // Wait for the slider release so the control does not move under the pointer.
        if self.tool_window.as_ref().is_some_and(|tw| {
            tw.egui_winit.egui_ctx().input(|input| input.pointer.any_down())
        }) {
            return;
        }
        if scales.0 != self.last_window_scales.0 {
            WindowSizing::Game.apply(scales.0, &self.window, self.egui_winit.egui_ctx());
            self.ui_dirty = true;
        }
        if let Some(tw) = self.tool_window.as_mut() {
            if scales.1 != self.last_window_scales.1 {
                WindowSizing::Tools.apply(scales.1, &tw.window, tw.egui_winit.egui_ctx());
                tw.dirty = true;
            }
            if !tw.user_moved {
                self.position_tool_window_beside_game();
            }
        }
        self.last_window_scales = scales;
    }

    fn render_frame(&mut self, smoke_capture_path: Option<&Path>) {
        if self.size.width == 0 || self.size.height == 0 {
            if smoke_capture_path.is_none() {
                return;
            }
            self.size = PhysicalSize::new(
                DEFAULT_WINDOW_WIDTH as u32,
                DEFAULT_WINDOW_HEIGHT as u32,
            );
        }

        self.sync_stage_texture();

        let surface_texture = if smoke_capture_path.is_none() {
            match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(tex)
                | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => Some(tex),
                wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                    configure_surface(
                        &self.surface,
                        &self.descriptors.adapter,
                        &self.descriptors.device,
                        self.surface_format,
                        self.size,
                        self.effective_target_fps(),
                        self.hardware.display.refresh_hz,
                    );
                    return;
                }
                wgpu::CurrentSurfaceTexture::Timeout => return,
                wgpu::CurrentSurfaceTexture::Occluded => {
                    self.occluded = true;
                    return;
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    self.logger
                        .log_src(LogLevel::Error, "gpu", "wgpu surface validation error");
                    return;
                }
            }
        } else {
            None
        };

        let mut raw_input = self.egui_winit.take_egui_input(&self.window);
        let scale_factor = self.window.scale_factor() as f32;
        if smoke_capture_path.is_some() && raw_input.screen_rect.is_none() {
            raw_input.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(
                    self.size.width as f32 / scale_factor.max(0.5),
                    self.size.height as f32 / scale_factor.max(0.5),
                ),
            ));
        }

        let t_egui_ui = Instant::now();
        let (frame_out, mut full_output) = self.run_ui_pass(raw_input);
        self.egui_ui_us_accum += t_egui_ui.elapsed().as_micros() as u64;

        // Apply Flash cursor icon (PointingHand / IBeam / Arrow) when pointer hovers over the
        // unobstructed Flash stage — NEVER block on `egui_wants_pointer_input()` (true on CentralPanel).
        if frame_out.stage_hovered
            && !self.is_headless_paused()
            && !self.egui_winit.egui_ctx().egui_is_using_pointer()
        {
            if let Some(engine) = self.engine.as_ref() {
                full_output.platform_output.cursor_icon = if engine.mouse_visible() {
                    ruffle_cursor_to_egui(engine.cursor())
                } else {
                    egui::CursorIcon::None
                };
            }
        }

        self.egui_winit
            .handle_platform_output(&self.window, full_output.platform_output);

        let effective_ppp = if full_output.pixels_per_point.is_finite()
            && full_output.pixels_per_point > 0.1
        {
            full_output.pixels_per_point
        } else {
            scale_factor.max(0.5)
        };

        let clipped_primitives = self
            .egui_winit
            .egui_ctx()
            .tessellate(full_output.shapes, effective_ppp);

        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.size.width, self.size.height],
            pixels_per_point: effective_ppp,
        };

        for (id, image_deltas) in full_output.textures_delta.set.drain() {
            for image_delta in &image_deltas {
                self.egui_renderer.update_texture(
                    &self.descriptors.device,
                    &self.descriptors.queue,
                    id,
                    image_delta,
                );
            }
        }

        let user_capture = if smoke_capture_path.is_none() {
            self.pending_window_capture.take()
        } else {
            None
        };
        if let Some(out_path) = smoke_capture_path.or(user_capture.as_deref()) {
            let result = capture_composite_png(
                &self.descriptors.device,
                &self.descriptors.queue,
                &mut self.egui_renderer,
                self.surface_format,
                self.size.width,
                self.size.height,
                &clipped_primitives,
                &screen_descriptor,
                out_path,
            );
            match result {
                captured if user_capture.is_some() => self.finish_user_screenshot(out_path, captured),
                Ok((w, h, bytes)) => {
                    self.logger.log_src(
                        LogLevel::Info,
                        "smoke",
                        format!(
                            "视觉 QA 全窗合成截图已保存 ({w}x{h}, {bytes} bytes): {}",
                            out_path.display()
                        ),
                    );
                }
                Err(err) => {
                    self.logger.log_src(
                        LogLevel::Error,
                        "smoke",
                        format!("视觉 QA 截图失败: {err:#}"),
                    );
                    self.smoke_error = Some(err);
                }
            }
        }
        if let Some(surface_texture) = surface_texture {
            let mut encoder = self.descriptors.device.create_command_encoder(
                &wgpu::CommandEncoderDescriptor {
                    label: Some("aoqi egui encoder"),
                },
            );

            let mut command_buffers = self.egui_renderer.update_buffers(
                &self.descriptors.device,
                &self.descriptors.queue,
                &mut encoder,
                &clipped_primitives,
                &screen_descriptor,
            );

            {
                let surface_view = surface_texture
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor::default());
                let mut render_pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("aoqi composite pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &surface_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color {
                                    r: 0.04,
                                    g: 0.07,
                                    b: 0.12,
                                    a: 1.0,
                                }),
                                store: wgpu::StoreOp::Store,
                            },
                            depth_slice: None,
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();

                self.egui_renderer.render(
                    &mut render_pass,
                    &clipped_primitives,
                    &screen_descriptor,
                );
            }

            let t_pres = Instant::now();
            command_buffers.push(encoder.finish());
            self.descriptors.queue.submit(command_buffers);
            self.window.pre_present_notify();
            self.descriptors.queue.present(surface_texture);
            if !self.is_headless_paused() && !self.occluded && !self.is_window_minimized() {
                if let Some(engine) = &self.engine {
                    self.frame_pacing.record(Instant::now(), engine.frame_counts());
                }
            }
            let _ = self.descriptors.device.poll(wgpu::PollType::Poll);
            self.egui_present_us_accum += t_pres.elapsed().as_micros() as u64;
            self.egui_frames_accum += 1;
        }

        // Free obsolete egui textures ONLY after GPU submission.
        for id in full_output.textures_delta.free.drain() {
            self.egui_renderer.free_texture(&id);
        }

        self.last_ui_draw = Instant::now();
        self.ui_dirty = false;
        self.ui_urgent_redraw = false;
        self.rendered_ui_frames = self.rendered_ui_frames.saturating_add(1);

        self.apply_frame_layout_and_actions(frame_out, effective_ppp);
    }

    pub fn sample_telemetry_now(&mut self) {
        self.last_telemetry_sample = Instant::now();

        let mem = aoqi_win32::sample_current_process().unwrap_or(MemorySample::default());
        let cache_stats = self.cache.stats();
        let low_spec = self.engine.as_ref().map(|e| e.low_spec_state());
        let diag = self
            .engine
            .as_ref()
            .map(|e| e.memory_diagnostics())
            .unwrap_or_default();

        // Update bounded 60-sample post-warmup RAM slope regression window (MB/min).
        let elapsed_s = self.started_at.elapsed().as_secs_f64();
        let priv_mb = mem.private_bytes as f64 / (1024.0 * 1024.0);
        if elapsed_s >= 15.0 {
            if self.ram_slope_window.len() >= 60 {
                self.ram_slope_window.pop_front();
            }
            self.ram_slope_window.push_back((elapsed_s, priv_mb));
        }
        let ram_slope_mb_per_min = compute_ram_slope_mb_per_min(&self.ram_slope_window);

        let (frame_avg, frame_p95, frame_p99) = compute_frame_percentiles(&self.frame_times_ms);
        let present = self.frame_pacing.sample(self.last_telemetry_sample);
        if self.log_frame_pacing {
            if let Some(s) = &low_spec {
                self.logger.log_src(LogLevel::Info, "frame_pacing", format!(
                    "t={elapsed_s:.1}s focused={} stage={:?} connected={} login_ui={} headless={} internal={}x{} output={}x{} quality={} target={} interp={} n={} elapsed_ms={:.0} present_fps={:.1} output_fps={:.1} swf_fps={:.1} p95_ms={:.2} p99_ms={:.2} max_ms={:.2} over_50_ms={} over_100_ms={} engine_work_p95_ms={frame_p95:.2}",
                    self.window_focused, self.stage_load(), self.companion_connected(),
                    self.login_phase != LoginPhase::Idle, self.is_headless_paused(),
                    s.internal_width, s.internal_height, s.present_width, s.present_height,
                    s.effective_quality.as_str(), s.target_fps, s.frame_interp, present.interval_count,
                    present.elapsed_ms, present.present_fps, present.output_fps, present.swf_fps,
                    present.p95_ms, present.p99_ms, present.max_ms, present.over_50_ms, present.over_100_ms,
                ));
            }
        }

        let snap = TelemetrySnapshot {
            timestamp_ms: unix_millis(),
            state: self.engine_state,
            pid: Some(std::process::id()),
            memory: mem,
            uptime_secs: self.started_at.elapsed().as_secs(),
            fps: present.present_fps,
            swf_fps: present.swf_fps,
            present,
            target_fps: low_spec
                .as_ref()
                .map_or(self.settings.performance.target_fps, |s| s.target_fps),
            speed_multiplier: low_spec
                .as_ref()
                .map_or(self.settings.performance.speed, |s| s.speed_multiplier),
            headless_render_paused: self.is_headless_paused(),
            frame_time_avg_ms: frame_avg,
            frame_time_p95_ms: frame_p95,
            frame_time_p99_ms: frame_p99,
            ram_slope_mb_per_min,
            ram_slope_samples: self.ram_slope_window.len() as u32,
            gpu_textures: diag.live_textures,
            gpu_texture_bytes: diag.live_texture_bytes,
            gc_heap_bytes: diag.gc_heap_bytes,
            stage_width: low_spec
                .as_ref()
                .map_or(self.last_stage_phys_size.0, |s| s.present_width),
            stage_height: low_spec
                .as_ref()
                .map_or(self.last_stage_phys_size.1, |s| s.present_height),
            gpu_adapter_name: self.gpu_adapter_name.clone(),
            gpu_backend: self.gpu_backend_name.clone(),
            cache_hits: cache_stats.hits,
            cache_misses: cache_stats.misses,
            cache_bytes: cache_stats.total_bytes,
            total_restarts: self.total_restarts,
            restarts_in_window: self.total_restarts,
            soft_limit_bytes: self.settings.soft_bytes(),
            hard_limit_bytes: self.settings.hard_bytes(),
            last_message: self.last_status_message.clone(),
            last_error: self.last_error_message.clone(),
        };

        self.telemetry_history.push(snap.clone());
        self.cached_ram_series = self.telemetry_history.ram_mb_series();
        self.cached_fps_series = self.telemetry_history.fps_series();
        self.ui_snapshots_dirty = true;
        self.latest_telemetry = snap.clone();
        self.broadcast_ipc(EngineEvent::Telemetry(snap));

        let uptime_s = self.latest_telemetry.uptime_secs;
        if crate::perf_xray_enabled()
            && uptime_s > 0
            && (uptime_s <= 45 && uptime_s % 5 == 0 || uptime_s % 15 == 0)
        {
            self.logger.log_src(
                LogLevel::Info,
                "mem_xray",
                format!(
                    "t={}s priv={}MB ws={}MB fps={:.1} swf={:.1} tex={}({:.1}MB) grad={} mesh={}({:.1}MB) pool={}/{} gpu={:.1}/{:.1}MB({}a/{}b) ctex=e{}/b{}/s{} gc={} evict={}/{}",
                    uptime_s,
                    aoqi_protocol::format_mb(self.latest_telemetry.memory.private_bytes),
                    aoqi_protocol::format_mb(self.latest_telemetry.memory.working_set_bytes),
                    self.latest_telemetry.fps,
                    self.latest_telemetry.swf_fps,
                    diag.live_textures,
                    diag.live_texture_bytes as f64 / (1024.0 * 1024.0),
                    diag.live_gradients,
                    diag.live_meshes,
                    diag.live_mesh_bytes as f64 / (1024.0 * 1024.0),
                    diag.pool_textures,
                    diag.pool_buffers,
                    diag.gpu_alloc_bytes as f64 / (1024.0 * 1024.0),
                    diag.gpu_reserved_bytes as f64 / (1024.0 * 1024.0),
                    diag.gpu_alloc_count,
                    diag.gpu_block_count,
                    diag.created_empty_textures,
                    diag.created_bitmap_textures,
                    diag.created_static_textures,
                    diag.gc_heap_bytes,
                    diag.evicted_shapes_total,
                    diag.evicted_bitmaps_total,
                ),
            );
            self.logger.log_src(
                LogLevel::Info,
                "alloc_xray",
                format!("t={}s {}", uptime_s, crate::alloc_xray_summary()),
            );
            if let Some(engine) = self.engine.as_mut() {
                let (p, pool_us, post_us, post_calls) = engine.take_perf_stats();
                let egui_ui_us = std::mem::take(&mut self.egui_ui_us_accum);
                let egui_pres_us = std::mem::take(&mut self.egui_present_us_accum);
                let egui_n = std::mem::take(&mut self.egui_frames_accum).max(1);
                let rf = p.run_frame_calls.max(1) as f64;
                let rc = p.render_calls.max(1) as f64;
                let mc = p.update_mouse_calls.max(1) as f64;
                let gc_c = p.gc_debt_calls.max(1) as f64;
                let (b_in, b_off, b_am) = ruffle_render_wgpu::take_blend_stats();
                let (cab_h, cab_m) = ruffle_render_wgpu::take_cab_pool_stats();
                let b_modes = ruffle_render_wgpu::take_offscreen_blend_breakdown();
                let (sub_cab_us, sub_draw_us, sub_fin_us, sub_q_us, sub_poll_us, sub_f, sub_ch, sub_dr) =
                    ruffle_render_wgpu::take_submit_timing_stats();
                let (dr_tex, dr_col, dr_grd) = ruffle_render_wgpu::take_draw_kind_stats();
                let sf = sub_f.max(1) as f64;
                let sub_pure_q_us = sub_q_us
                    .saturating_sub(sub_fin_us)
                    .saturating_sub(sub_poll_us);
                self.logger.log_src(
                    LogLevel::Info,
                    "perf_xray",
                    format!(
                        "t={}s ticks={} rf={} pre={:.2}ms/f avm2={:.2}ms/f avm1={:.2}ms/f mouse={}({:.2}ms tot,{:.2}ms/c) gc={}({:.2}ms tot,max={:.2}ms) sock={:.1}ms tim={:.1}ms wrk={:.1}ms str={:.1}ms pool={:.1}ms | ren={} bc={:.2}ms/f vp={:.2}ms/f sub={:.2}ms/f(cab={:.2}/drw={:.2}/fin={:.2}/q={:.2}/pl={:.2} ch={:.1} d={:.0}[t{:.0}/c{:.0}/g{:.0}]) max={:.2}ms cab={}/{}(h{}/m{}) blend=in{}/off{}/am{}[{}] | post={}({:.2}ms/f) egui={}({:.2}ms ui,{:.2}ms pres)",
                        uptime_s,
                        p.tick_calls,
                        p.run_frame_calls,
                        p.preload_us as f64 / 1000.0 / rf,
                        p.avm2_us as f64 / 1000.0 / rf,
                        p.avm1_us as f64 / 1000.0 / rf,
                        p.update_mouse_calls,
                        p.update_mouse_us as f64 / 1000.0,
                        p.update_mouse_us as f64 / 1000.0 / mc,
                        p.gc_debt_calls,
                        p.gc_debt_us as f64 / 1000.0,
                        p.gc_debt_max_us as f64 / 1000.0,
                        p.sockets_us as f64 / 1000.0,
                        p.timers_us as f64 / 1000.0,
                        p.workers_us as f64 / 1000.0,
                        p.streams_us as f64 / 1000.0,
                        pool_us as f64 / 1000.0,
                        p.render_calls,
                        p.render_broadcast_us as f64 / 1000.0 / rc,
                        p.render_viewport_us as f64 / 1000.0 / rc,
                        p.render_submit_us as f64 / 1000.0 / rc,
                        sub_cab_us as f64 / 1000.0 / sf,
                        sub_draw_us as f64 / 1000.0 / sf,
                        sub_fin_us as f64 / 1000.0 / sf,
                        sub_pure_q_us as f64 / 1000.0 / sf,
                        sub_poll_us as f64 / 1000.0 / sf,
                        sub_ch as f64 / sf,
                        sub_dr as f64 / sf,
                        dr_tex as f64 / sf,
                        dr_col as f64 / sf,
                        dr_grd as f64 / sf,
                        p.render_max_us as f64 / 1000.0,
                        p.cab_draws,
                        p.cab_filtered,
                        cab_h,
                        cab_m,
                        b_in,
                        b_off,
                        b_am,
                        b_modes,
                        post_calls,
                        post_us as f64 / 1000.0 / post_calls.max(1) as f64,
                        egui_n,
                        egui_ui_us as f64 / 1000.0 / egui_n as f64,
                        egui_pres_us as f64 / 1000.0 / egui_n as f64,
                    ),
                );
                if uptime_s == 5 || uptime_s == 20 || uptime_s == 35 || uptime_s == 55 || uptime_s % 30 == 0 {
                    let hx = engine.heap_xray_summary();
                    let mi = crate::mimalloc_stats_line();
                    let vq = aoqi_win32::private_commit_xray();
                    self.logger.log_src(
                        LogLevel::Info,
                        "heap_xray",
                        format!("t={}s {hx} | {mi} | {vq}", uptime_s),
                    );
                }
                let _ = gc_c;
            }
        }
    }

    fn sync_win11_power_profile(&mut self, want_efficiency_mode: bool) {
        if want_efficiency_mode == self.eco_qos_throttled {
            return;
        }
        self.eco_qos_throttled = want_efficiency_mode;
        let _ = aoqi_win32::set_process_eco_qos(want_efficiency_mode);
        if want_efficiency_mode {
            // Release 1 ms multimedia timer in Zen 0-FPS / minimized sleep to save laptop battery.
            self.high_res_timer = None;
        } else if self.high_res_timer.is_none() {
            self.high_res_timer = Some(aoqi_win32::HighResTimerGuard::acquire(1));
        }
    }

    fn enforce_soft_memory_guard(&mut self, now: Instant) {
        if !self.settings.memory.trim_on_soft {
            return;
        }
        let soft_bytes = self.settings.soft_bytes();
        let current_priv = self.latest_telemetry.memory.private_bytes;
        let over_soft = soft_bytes > 0 && current_priv >= soft_bytes;
        let drift_over_baseline = self.settled_private_bytes > 0
            && current_priv > self.settled_private_bytes.saturating_add(128 * 1024 * 1024);
        if !over_soft && !drift_over_baseline {
            return;
        }
        let trim_interval = Duration::from_millis(self.settings.memory.trim_interval_ms.max(20_000));
        if now.duration_since(self.last_trim_at) < trim_interval {
            return;
        }
        self.last_trim_at = now;

        let active_foreground = !self.is_window_minimized() && !self.is_headless_paused();
        let severe_over_soft = soft_bytes > 0
            && current_priv >= soft_bytes.saturating_add(512 * 1024 * 1024);
        if active_foreground {
            // Zero-stutter path during active 60 FPS gameplay: NEVER call EmptyWorkingSet!
            if let Some(engine) = self.engine.as_mut() {
                if severe_over_soft {
                    engine.trigger_gc();
                } else {
                    engine.soft_maintenance_trim();
                }
            }
            if severe_over_soft {
                let _ = aoqi_win32::compact_current_process_heap();
            }
            self.logger.log_src(
                LogLevel::Debug,
                "memory",
                if severe_over_soft {
                    "私有内存高于软限 +512 MB，已执行无工作集驱逐的 AVM2 GC 与堆整理"
                } else {
                    "已执行前台增量 GPU 缓存回收"
                },
            );
        } else {
            if let Some(engine) = self.engine.as_mut() {
                engine.trigger_gc();
            }
            let _ = aoqi_win32::trim_current_process_working_set();
            self.logger.log_src(
                LogLevel::Info,
                "memory",
                if over_soft {
                    "后台私有内存达到软限阈值，已触发完整 GPU 纹理回收、AVM2 GC 与工作集裁剪"
                } else {
                    "后台检测到内存相对基线漂移 >128 MB，已执行稳态 GC 与 GPU 缓存清理"
                },
            );
        }
    }

    pub fn shutdown_cleanup(&mut self) {
        if self.cleaned_up {
            return;
        }
        self.cleaned_up = true;
        if self.feedback.elite.active() { self.toggle_elite_watch(false); }

        // 1. Close the child HWND and finish temporary profile cleanup before exit.
        if let Some(session) = self.login_session.take() {
            session.shutdown();
        }

        // 2. Save settings.toml cleanly (skip overwriting user config during automated smoke QA).
        if self.smoke_cfg.is_none() {
            self.settings.normalize();
            if let Err(err) = self.profile.save(&self.paths, &self.settings) {
                self.logger.log_src(
                    LogLevel::Warn,
                    "shutdown",
                    format!("退出保存 settings.toml 失败: {err}"),
                );
            }
        }

        // 3. Flush bounded asset cache index.
        let _ = self.cache.flush_index();

        // 4. Shut down optional IPC server cleanly.
        if let Some(mut server) = self.ipc_server.take() {
            server.shutdown();
        }

        // 5. Drop detached Automation Control Window & Flash engine before releasing shared GPU descriptors.
        self.tool_window = None;
        self.engine = None;
        self.high_res_timer = None;
        let _ = aoqi_win32::set_process_eco_qos(false);

        self.logger
            .log_src(LogLevel::Info, "shutdown", "aoqi-client 已安全清理并退出");
    }
}

fn detect_window_display_spec(window: &Window) -> DisplaySpec {
    let win32_fallback = detect_primary_display();
    let Some(monitor) = window.current_monitor().or_else(|| window.primary_monitor()) else {
        return win32_fallback;
    };
    let size = monitor.size();
    let refresh_hz = monitor
        .refresh_rate_millihertz()
        .map(|mhz| ((mhz + 500) / 1000).clamp(24, 500))
        .unwrap_or(win32_fallback.refresh_hz);
    if size.width >= 640 && size.height >= 480 {
        DisplaySpec {
            width: size.width,
            height: size.height,
            refresh_hz,
        }
    } else {
        win32_fallback
    }
}

fn configure_surface(
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    size: PhysicalSize<u32>,
    target_fps: u32,
    monitor_refresh_hz: u32,
) {
    let caps = surface.get_capabilities(adapter);
    let monitor_hz = monitor_refresh_hz.max(60);
    // Smart PresentMode selection across Intel/AMD iGPUs & NVIDIA/AMD/Intel dGPUs:
    // - 30 FPS eco mode: prefer Fifo for tear-free ultra-low power consumption.
    // - High-refresh target above monitor Hz (e.g. 90/120 FPS on 60Hz display): prefer
    //   Mailbox -> Immediate -> Fifo so our sub-ms WaitUntil pacer hits true 90/120 FPS.
    // - Standard 60/90/120 FPS within monitor Hz: prefer Mailbox -> Fifo for minimal input lag.
    let present_mode = if target_fps > 0 && target_fps <= 35 {
        if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes
                .first()
                .copied()
                .unwrap_or(wgpu::PresentMode::Fifo)
        }
    } else if target_fps > monitor_hz {
        if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else if caps.present_modes.contains(&wgpu::PresentMode::Immediate) {
            wgpu::PresentMode::Immediate
        } else {
            wgpu::PresentMode::Fifo
        }
    } else if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    };
    let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
        wgpu::CompositeAlphaMode::Opaque
    } else {
        caps.alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto)
    };
    surface.configure(
        device,
        &wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats: Vec::new(),
        },
    );
}

fn compute_frame_percentiles(samples: &VecDeque<f32>) -> (f32, f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut sorted: Vec<f32> = samples.iter().copied().collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let avg = sorted.iter().sum::<f32>() / sorted.len() as f32;
    let pick = |q: f32| -> f32 {
        let idx = ((sorted.len() as f32) * q).ceil() as usize;
        sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
    };
    (avg, pick(0.95), pick(0.99))
}

fn compute_ram_slope_mb_per_min(window: &VecDeque<(f64, f64)>) -> f32 {
    // Only compute linear slope once we have at least 10 seconds of observations.
    if window.len() < 10 {
        return 0.0;
    }
    let n = window.len() as f64;
    let mean_x = window.iter().map(|(x, _)| *x).sum::<f64>() / n;
    let mean_y = window.iter().map(|(_, y)| *y).sum::<f64>() / n;
    let mut num = 0.0;
    let mut den = 0.0;
    for &(x, y) in window {
        let dx = x - mean_x;
        num += dx * (y - mean_y);
        den += dx * dx;
    }
    if den <= 1e-6 {
        0.0
    } else {
        ((num / den) * 60.0) as f32
    }
}

fn theme_border_rgb(theme: aoqi_protocol::ThemeKind) -> (u8, u8, u8) {
    match theme {
        aoqi_protocol::ThemeKind::ObsidianDark => (36, 54, 84),
        aoqi_protocol::ThemeKind::DaylightSilk => (196, 208, 224),
        aoqi_protocol::ThemeKind::MidnightNeon => (42, 168, 232),
    }
}

pub(super) fn extract_hwnd(window: &Window) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

/// Pure, unit-testable pointer routing gate for `CentralPanel`-hosted Flash stages.
///
/// In `egui 0.38`, `CentralPanel` occupies `root_ui_available_rect`, so
/// `ctx.egui_wants_pointer_input()` is `true` even over the game canvas.
/// Instead, we route directly to Flash whenever:
/// 1. `egui` is not actively dragging/interacting (`!ctx.egui_is_using_pointer()`),
/// 2. No dropdown/popup is open (`!egui::Popup::is_any_open(ctx)`),
/// 3. The physical pointer lands inside `stage_rect`,
/// 4. No higher-order `egui` layer (`Order::Middle`/`Foreground`) covers that point, and
/// 5. The point does not fall inside any stage overlay widget rect.
pub(crate) fn should_route_pointer_to_stage(
    ctx: &egui::Context,
    pos: PhysicalPosition<f64>,
    stage_rect: egui::Rect,
    overlay_rects: &[egui::Rect],
    pixels_per_point: f64,
) -> bool {
    if ctx.egui_is_using_pointer() || egui::Popup::is_any_open(ctx) {
        return false;
    }
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.1 {
        pixels_per_point
    } else {
        1.0
    };
    if window_pos_to_stage(pos, stage_rect, ppp).is_none() {
        return false;
    }
    let logical_pos = egui::Pos2::new((pos.x / ppp) as f32, (pos.y / ppp) as f32);
    if let Some(layer) = ctx.layer_id_at(logical_pos) {
        if layer.order != egui::Order::Background {
            return false;
        }
    }
    if overlay_rects.iter().any(|r| r.contains(logical_pos)) {
        return false;
    }
    true
}

fn load_embedded_window_icon() -> Option<winit::window::Icon> {
    const ICON_PNG: &[u8] = include_bytes!("../../../assets/aoqi_pura_64.png");
    let img = image::load_from_memory(ICON_PNG).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    winit::window::Icon::from_rgba(img.into_raw(), w, h).ok()
}

#[cfg(test)]
mod stage_routing_tests {
    use super::*;

    #[test]
    fn central_panel_stage_clicks_route_to_flash_while_overlays_and_panels_are_protected() {
        let ctx = egui::Context::default();
        let stage_rect = egui::Rect::from_min_max(
            egui::Pos2::new(4.0, 50.0),
            egui::Pos2::new(1080.0, 678.0),
        );
        let overlay = egui::Rect::from_min_size(
            egui::Pos2::new(940.0, 56.0),
            egui::Vec2::new(130.0, 26.0),
        );

        // Simulate a CentralPanel frame where pointer hovers inside stage_rect (which makes
        // egui's `egui_wants_pointer_input()` return true, yet clicks MUST reach Flash!).
        let center_logical = stage_rect.center();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1440.0, 820.0),
            )),
            events: vec![egui::Event::PointerMoved(center_logical)],
            ..Default::default()
        };
        let mut full_output = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let _ = ui.allocate_rect(stage_rect, egui::Sense::hover());
            });
        });
        full_output.textures_delta.clear();

        let ppp = 1.5_f64;
        let center_phys = PhysicalPosition::new(
            f64::from(center_logical.x) * ppp,
            f64::from(center_logical.y) * ppp,
        );
        // 1. Inside unobstructed stage -> MUST route to Flash!
        assert!(should_route_pointer_to_stage(
            &ctx,
            center_phys,
            stage_rect,
            &[overlay],
            ppp
        ));

        // 2. Inside topbar (above stage_rect) -> MUST NOT route to Flash!
        assert!(!should_route_pointer_to_stage(
            &ctx,
            PhysicalPosition::new(200.0 * ppp, 20.0 * ppp),
            stage_rect,
            &[overlay],
            ppp
        ));

        // 3. Inside right sidebar (to the right of stage_rect) -> MUST NOT route to Flash!
        assert!(!should_route_pointer_to_stage(
            &ctx,
            PhysicalPosition::new(1250.0 * ppp, 300.0 * ppp),
            stage_rect,
            &[overlay],
            ppp
        ));

        // 4. Inside stage overlay button (e.g. fullscreen exit chip / login banner) -> MUST NOT route!
        assert!(!should_route_pointer_to_stage(
            &ctx,
            PhysicalPosition::new(980.0 * ppp, 66.0 * ppp),
            stage_rect,
            &[overlay],
            ppp
        ));
    }
}
