//! Core Aoqi Legend Flash engine controller (`AoqiFlashEngine`), launch config,
//! and low-spec render-gate / speed / FPS / periodic GC scheduler.

use std::any::Any;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use aoqi_cache::AssetCache;
use aoqi_compat::{
    AoqiHostBridge, HostAction, HostValue, PacketTap, PatchManifest, DEFAULT_BASE_URL,
    DEFAULT_PAGE_URL,
};
use aoqi_config::{AppSettings, PerformanceSettings, DEFAULT_REFERER, DEFAULT_SWF_URL};
use aoqi_protocol::{
    GpuTier, LoginSessionCookie, PerformancePreset, ResolutionTarget, StageQualityPref,
};
use aoqi_telemetry::{LogLevel, Logger};
use futures::executor::LocalPool;
use ruffle_core::backend::audio::NullAudioBackend;
use ruffle_core::backend::storage::{MemoryStorageBackend, StorageBackend};
use ruffle_core::backend::ui::MouseCursor;
use ruffle_core::config::Letterbox;
use ruffle_core::{FloatDuration, LoadBehavior, Player, PlayerBuilder, PlayerEvent, TickMode};
use ruffle_frontend_utils::backends::audio::CpalAudioBackend;
use ruffle_frontend_utils::backends::storage::DiskStorageBackend;
use ruffle_render::backend::null::NullRenderer;
use ruffle_render::backend::ViewportDimensions;
use ruffle_render_wgpu::backend::WgpuRenderBackend;
use ruffle_render_wgpu::descriptors::Descriptors;
use ruffle_video_software::backend::SoftwareVideoBackend;
use url::Url;

use crate::external::{
    external_to_host, host_to_external, install_ruffle_tracing_bridge,
    AoqiExternalInterfaceProvider, AoqiFsCommandProvider, AoqiLogBackend,
};
use crate::navigator::{AoqiNavigatorBackend, AoqiNavigatorConfig, SocketRegistry};
use crate::postprocess::StagePostProcessor;
use crate::renderer::{stage_quality_from_pref, StageTextureTarget};
use crate::ui_backend::{
    configure_default_chinese_fonts, load_chinese_font_database, AoqiUiBackend, SharedUiState,
};

const MAX_REAL_DT_MS: f64 = 250.0;
const MAX_EFFECTIVE_TICK_DT_MS: f64 = 500.0;
const IDLE_GPU_CACHE_EVICT_FRAMES: u64 = 180;

/// Live GPU + AVM2 GC memory diagnostics snapshot from [`AoqiFlashEngine`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineMemoryDiagnostics {
    pub live_textures: u64,
    pub live_texture_bytes: u64,
    pub live_meshes: u64,
    pub live_mesh_bytes: u64,
    pub live_gradients: u64,
    pub pool_textures: u64,
    pub pool_buffers: u64,
    pub created_empty_textures: u64,
    pub created_bitmap_textures: u64,
    pub created_static_textures: u64,
    pub gpu_alloc_bytes: u64,
    pub gpu_reserved_bytes: u64,
    pub gpu_alloc_count: u64,
    pub gpu_block_count: u64,
    pub gc_heap_bytes: u64,
    pub evicted_shapes_total: u64,
    pub evicted_bitmaps_total: u64,
}

/// Launch parameters for [`AoqiFlashEngine`].
#[derive(Debug, Clone)]
pub struct EngineLaunchConfig {
    pub swf_url: String,
    pub base_url: String,
    pub referer: String,
    pub page_url: String,
    pub save_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub cache_max_bytes: u64,
    pub initial_cookies: Vec<LoginSessionCookie>,
    pub performance: PerformanceSettings,
    pub muted: bool,
    pub volume: f32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub enhance: bool,
    pub frame_interp: i32,
    pub battle_mode: u8,
    pub gpu_tier: GpuTier,
    pub resolved_resolution: ResolutionTarget,
}

impl Default for EngineLaunchConfig {
    fn default() -> Self {
        Self {
            swf_url: DEFAULT_SWF_URL.to_owned(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            referer: DEFAULT_REFERER.to_owned(),
            page_url: DEFAULT_PAGE_URL.to_owned(),
            save_dir: PathBuf::new(),
            cache_dir: PathBuf::new(),
            cache_max_bytes: 512 * 1024 * 1024,
            initial_cookies: Vec::new(),
            performance: PerformanceSettings::default(),
            muted: false,
            volume: 0.8,
            width: 960,
            height: 560,
            scale_factor: 1.0,
            enhance: true,
            frame_interp: 0,
            battle_mode: 1,
            gpu_tier: GpuTier::MainstreamIgpu,
            resolved_resolution: ResolutionTarget::P1080,
        }
    }
}

impl EngineLaunchConfig {
    /// Builds an [`EngineLaunchConfig`] from persisted [`AppSettings`] and account directories.
    pub fn from_settings(
        settings: &AppSettings,
        save_dir: PathBuf,
        cache_dir: PathBuf,
        initial_cookies: Vec<LoginSessionCookie>,
    ) -> Self {
        Self {
            swf_url: settings.engine.swf_url.clone(),
            base_url: settings.engine.base_url.clone(),
            referer: settings.engine.referer.clone(),
            page_url: settings.engine.referer.clone(),
            save_dir,
            cache_dir,
            cache_max_bytes: settings.cache_max_mb.saturating_mul(1024 * 1024),
            initial_cookies,
            performance: settings.performance.clone(),
            muted: settings.display.muted,
            volume: settings.display.volume,
            width: settings.engine.width,
            height: settings.engine.height,
            scale_factor: 1.0,
            enhance: settings.display.enhance,
            frame_interp: settings.display.frame_interp,
            battle_mode: settings.game.battle_mode.as_u8(),
            gpu_tier: GpuTier::MainstreamIgpu,
            resolved_resolution: match settings.performance.resolution {
                ResolutionTarget::Auto => ResolutionTarget::P1080,
                explicit => explicit,
            },
        }
    }
}

/// Live low-spec performance, resolution-scaler, render-gate, and frame-pacing telemetry state.
#[derive(Debug, Clone, PartialEq)]
pub struct LowSpecState {
    pub preset: PerformancePreset,
    pub speed_multiplier: u8,
    pub target_fps: u32,
    pub automation_fps_cap: Option<u32>,
    pub quality: StageQualityPref,
    pub effective_quality: StageQualityPref,
    pub resolution_target: ResolutionTarget,
    pub resolved_resolution: ResolutionTarget,
    pub auto_adapt: bool,
    pub gpu_tier: GpuTier,
    pub slim_effects: bool,
    pub enhance: bool,
    pub frame_interp: i32,
    pub headless_render_paused: bool,
    pub background_sleep: bool,
    pub background_fps: u32,
    pub gc_interval_secs: u64,
    pub estimated_fps: f32,
    pub swf_fps: f32,
    pub present_width: u32,
    pub present_height: u32,
    pub internal_width: u32,
    pub internal_height: u32,
    pub rendered_frames: u64,
    pub swf_rendered_frames: u64,
    pub skipped_renders: u64,
    pub gc_cycles: u64,
}

impl LowSpecState {
    pub fn from_performance(perf: &PerformanceSettings) -> Self {
        let target_fps = if perf.headless_grind_0fps || perf.target_fps == 0 {
            0
        } else {
            perf.target_fps.clamp(10, 120)
        };
        let resolved_resolution = match perf.resolution {
            ResolutionTarget::Auto => ResolutionTarget::P1080,
            explicit => explicit,
        };
        Self {
            preset: perf.preset,
            speed_multiplier: perf.speed.clamp(1, 10),
            target_fps,
            automation_fps_cap: None,
            quality: perf.quality,
            effective_quality: perf.quality,
            resolution_target: perf.resolution,
            resolved_resolution,
            auto_adapt: perf.auto_adapt,
            gpu_tier: GpuTier::MainstreamIgpu,
            slim_effects: perf.slim_effects,
            enhance: true,
            frame_interp: 0,
            headless_render_paused: perf.headless_grind_0fps,
            background_sleep: perf.background_sleep,
            background_fps: perf.background_fps.clamp(0, 60),
            gc_interval_secs: perf.gc_interval_secs.clamp(5, 3_600),
            estimated_fps: 0.0,
            swf_fps: 0.0,
            present_width: 960,
            present_height: 560,
            internal_width: 960,
            internal_height: 560,
            rendered_frames: 0,
            swf_rendered_frames: 0,
            skipped_renders: 0,
            gc_cycles: 0,
        }
    }

    /// Applies one of the four hardware-adaptive performance presets.
    pub fn apply_preset(&mut self, preset: PerformancePreset) {
        self.preset = preset;
        self.quality = preset.recommended_quality();
        self.slim_effects = preset.recommended_slim_effects();

        match preset {
            PerformancePreset::Potato => {
                self.target_fps = 60;
                self.background_sleep = true;
                self.background_fps = 1;
                self.headless_render_paused = false;
                self.gc_interval_secs = 15;
            }
            PerformancePreset::Balanced => {
                self.target_fps = 60;
                self.background_sleep = true;
                self.background_fps = 5;
                self.headless_render_paused = false;
                self.gc_interval_secs = 30;
            }
            PerformancePreset::HighQuality => {
                self.target_fps = 60;
                self.background_sleep = false;
                self.background_fps = 15;
                self.headless_render_paused = false;
                self.gc_interval_secs = 60;
            }
            PerformancePreset::HeadlessGrind => {
                self.target_fps = 0;
                self.background_sleep = true;
                self.background_fps = 0;
                self.headless_render_paused = true;
                self.gc_interval_secs = 20;
            }
        }
    }

    /// Computes the active render FPS cap given whether the window is minimized
    /// and whether an automation eco-throttle cap is currently active.
    /// Returns `0` when rendering should be completely skipped.
    pub fn effective_render_fps(&self, window_minimized: bool) -> u32 {
        if self.headless_render_paused {
            return 0;
        }
        if window_minimized && self.background_sleep {
            return self.background_fps;
        }
        let base = self.target_fps;
        if base == 0 {
            return 0;
        }
        if let Some(cap) = self.automation_fps_cap {
            if cap == 0 {
                return 0;
            }
            return base.min(cap);
        }
        base
    }

    /// Evaluates the low-spec render gate for `real_dt_ms`, updating `render_accum_ms`.
    pub fn evaluate_render_gate(
        &self,
        real_dt_ms: f64,
        window_minimized: bool,
        render_accum_ms: &mut f64,
    ) -> bool {
        let fps = self.effective_render_fps(window_minimized);
        if fps == 0 {
            *render_accum_ms = 0.0;
            return false;
        }

        let interval_ms = 1000.0 / f64::from(fps);
        *render_accum_ms += real_dt_ms;
        // The window and renderer are both paced. Small wake-up jitter must not
        // turn one slightly early tick into an entire additional frame of lag.
        // Keep the negative balance so this cannot increase sustained FPS.
        let tolerance = (interval_ms * 0.08).min(1.0);
        if *render_accum_ms + tolerance >= interval_ms {
            *render_accum_ms = (*render_accum_ms - interval_ms).clamp(-tolerance, interval_ms);
            true
        } else {
            false
        }
    }
}

/// Summary returned by each [`AoqiFlashEngine::tick_and_render`] step.
#[derive(Debug, Clone, Default)]
pub struct TickReport {
    pub avm_ticked: bool,
    /// A presentation slot is due, even when the existing texture is reused.
    pub present_due: bool,
    /// Flash redrew or a temporal pass produced a new output texture.
    pub rendered: bool,
    pub skipped_render: bool,
    pub gc_ran: bool,
    pub invoked_callbacks: Vec<String>,
    pub ui_actions: Vec<HostAction>,
    pub effective_dt_ms: f64,
    pub estimated_fps: f32,
    pub current_frame: Option<u16>,
}

enum RuntimeHolder {
    Owned(Option<tokio::runtime::Runtime>),
    External(tokio::runtime::Handle),
}

impl RuntimeHolder {
    fn acquire() -> anyhow::Result<Self> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            Ok(Self::External(handle))
        } else {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("aoqi-engine-io")
                .build()
                .context("failed to start aoqi-engine tokio I/O runtime")?;
            Ok(Self::Owned(Some(rt)))
        }
    }

    fn handle(&self) -> tokio::runtime::Handle {
        match self {
            Self::Owned(Some(rt)) => rt.handle().clone(),
            Self::Owned(None) => unreachable!("RuntimeHolder accessed after drop"),
            Self::External(h) => h.clone(),
        }
    }
}

impl Drop for RuntimeHolder {
    fn drop(&mut self) {
        if let Self::Owned(opt) = self {
            if let Some(rt) = opt.take() {
                // Bound shutdown so idle HTTP keep-alive/blocking tasks never stall app exit for 30s.
                rt.shutdown_timeout(Duration::from_millis(150));
            }
        }
    }
}

#[derive(Clone)]
enum EngineRenderMode {
    Wgpu {
        descriptors: Arc<Descriptors>,
        stage_generation: Arc<AtomicU64>,
    },
    HeadlessNull,
}

/// Pure-Rust, ultra-low-spec-optimized Aoqi Legend Flash engine wrapping `ruffle_core::Player`.
pub struct AoqiFlashEngine {
    cfg: EngineLaunchConfig,
    render_mode: EngineRenderMode,
    runtime: RuntimeHolder,
    local_pool: LocalPool,
    player: Arc<Mutex<Player>>,
    bridge: AoqiHostBridge,
    packet_tap: PacketTap,
    cache: AssetCache,
    logger: Logger,
    patch_manifest: Arc<RwLock<PatchManifest>>,
    sockets: SocketRegistry,
    ui_state: SharedUiState,
    font_db: Arc<fontdb::Database>,
    registered_callbacks: Arc<Mutex<HashSet<String>>>,
    low_spec: LowSpecState,
    postprocess: Option<StagePostProcessor>,
    battle_mode: u8,
    muted: bool,
    volume: f32,
    render_accum_ms: f64,
    fps_window_ms: f64,
    fps_window_frames: u32,
    swf_fps_window_frames: u32,
    swf_frame_elapsed_ms: f64,
    swf_frame_period_ms: f64,
    transition_pending: bool,
    has_rendered_first_frame: bool,
    gc_accum_ms: f64,
    last_gc_live_textures: u64,
    swf_render_ema_ms: f64,
    drs_scale: f32,
    drs_eval_ms: f64,
    evicted_shapes_total: u64,
    evicted_bitmaps_total: u64,
    extra_pool_us: u64,
    extra_post_us: u64,
    extra_post_calls: u64,
}

impl AoqiFlashEngine {
    /// Creates a full GPU-accelerated Flash engine rendering into [`StageTextureTarget`],
    /// sharing `Arc<Descriptors>` with `aoqi-client` so there is only ONE GPU device.
    pub fn new_with_wgpu(
        cfg: EngineLaunchConfig,
        descriptors: Arc<Descriptors>,
        bridge: AoqiHostBridge,
        packet_tap: PacketTap,
        cache: AssetCache,
        logger: Logger,
    ) -> anyhow::Result<Self> {
        let render_mode = EngineRenderMode::Wgpu {
            descriptors,
            stage_generation: Arc::new(AtomicU64::new(0)),
        };
        Self::create_internal(cfg, render_mode, None, bridge, packet_tap, cache, logger)
    }

    /// Creates a zero-GPU, zero-window headless Flash engine backed by `NullRenderer`
    /// (ideal for automated live SWF testing, CI verification, and headless grind mode).
    pub fn new_headless_probe(
        cfg: EngineLaunchConfig,
        bridge: AoqiHostBridge,
        packet_tap: PacketTap,
        cache: AssetCache,
        logger: Logger,
    ) -> anyhow::Result<Self> {
        Self::create_internal(
            cfg,
            EngineRenderMode::HeadlessNull,
            None,
            bridge,
            packet_tap,
            cache,
            logger,
        )
    }

    /// Convenience headless constructor that mounts raw in-memory SWF bytes immediately
    /// without performing any network or disk root-movie fetch.
    pub fn new_headless_with_swf_bytes(
        cfg: EngineLaunchConfig,
        swf_bytes: &[u8],
        bridge: AoqiHostBridge,
        packet_tap: PacketTap,
        cache: AssetCache,
        logger: Logger,
    ) -> anyhow::Result<Self> {
        Self::create_internal(
            cfg,
            EngineRenderMode::HeadlessNull,
            Some(swf_bytes.to_vec()),
            bridge,
            packet_tap,
            cache,
            logger,
        )
    }

    fn create_internal(
        mut cfg: EngineLaunchConfig,
        render_mode: EngineRenderMode,
        inline_swf_bytes: Option<Vec<u8>>,
        bridge: AoqiHostBridge,
        packet_tap: PacketTap,
        cache: AssetCache,
        logger: Logger,
    ) -> anyhow::Result<Self> {
        cfg.width = cfg.width.max(1);
        cfg.height = cfg.height.max(1);
        cfg.scale_factor = if cfg.scale_factor.is_finite() && cfg.scale_factor > 0.0 {
            cfg.scale_factor
        } else {
            1.0
        };
        cfg.volume = if cfg.volume.is_finite() {
            cfg.volume.clamp(0.0, 1.0)
        } else {
            0.8
        };

        if !cfg.page_url.is_empty() {
            bridge.set_page_url(cfg.page_url.clone());
        }
        if !cfg.initial_cookies.is_empty() {
            bridge.sync_cookies(&cfg.initial_cookies);
        }
        install_ruffle_tracing_bridge(logger.clone());

        // Enable persistent pre-decompressed SWF (`.swfd`), pre-decoded bitmap (`.txc`),
        // and Lyon vector mesh (`.mshc`) caches inside the account cache directory for
        // near-instant scene/panel/pet loading.
        if !cfg.cache_dir.as_os_str().is_empty() {
            ruffle_core::tag_utils::set_swfd_cache_dir(cfg.cache_dir.join("swfd"));
            ruffle_core::set_txc_cache_dir(cfg.cache_dir.join("txc"));
            ruffle_render_wgpu::backend::set_mshc_cache_dir(cfg.cache_dir.join("mshc"));
        }

        let runtime = RuntimeHolder::acquire()?;
        let local_pool = LocalPool::new();
        let patch_manifest = Arc::new(RwLock::new(load_default_patch_manifest(&cfg)));
        let sockets = SocketRegistry::new();
        let ui_state = SharedUiState::default();
        let font_db = load_chinese_font_database();
        let registered_callbacks = Arc::new(Mutex::new(HashSet::new()));
        let mut low_spec = LowSpecState::from_performance(&cfg.performance);
        low_spec.enhance = cfg.enhance;
        low_spec.frame_interp = cfg.frame_interp.clamp(0, 2);
        low_spec.gpu_tier = cfg.gpu_tier;
        low_spec.resolved_resolution = cfg.resolved_resolution;
        let max_tex_dim = match &render_mode {
            EngineRenderMode::Wgpu { descriptors, .. } => {
                descriptors.limits.max_texture_dimension_2d.clamp(1024, 4096)
            }
            EngineRenderMode::HeadlessNull => 4096,
        };
        let (internal_w, internal_h) = compute_internal_stage_size(
            cfg.width,
            cfg.height,
            low_spec.resolution_target,
            low_spec.resolved_resolution,
            low_spec.preset,
            1.0,
            max_tex_dim,
        );
        low_spec.effective_quality =
            effective_stage_quality(low_spec.quality, low_spec.gpu_tier, internal_h);
        low_spec.present_width = cfg.width;
        low_spec.present_height = cfg.height;
        low_spec.internal_width = internal_w;
        low_spec.internal_height = internal_h;

        let mut internal_cfg = cfg.clone();
        internal_cfg.width = internal_w;
        internal_cfg.height = internal_h;

        let player = build_player(
            &internal_cfg,
            &render_mode,
            &low_spec,
            inline_swf_bytes.as_deref(),
            local_pool.spawner(),
            runtime.handle(),
            bridge.clone(),
            packet_tap.clone(),
            cache.clone(),
            Arc::clone(&patch_manifest),
            sockets.clone(),
            ui_state.clone(),
            Arc::clone(&font_db),
            Arc::clone(&registered_callbacks),
            logger.clone(),
        )?;

        let postprocess = match &render_mode {
            EngineRenderMode::Wgpu { descriptors, .. } => Some(StagePostProcessor::new(
                &descriptors.device,
                internal_w,
                internal_h,
                cfg.width,
                cfg.height,
            )),
            EngineRenderMode::HeadlessNull => None,
        };

        let muted = cfg.muted;
        let volume = cfg.volume;
        let battle_mode = cfg.battle_mode;

        let mut engine = Self {
            cfg,
            render_mode,
            runtime,
            local_pool,
            player,
            bridge,
            packet_tap,
            cache,
            logger,
            patch_manifest,
            sockets,
            ui_state,
            font_db,
            registered_callbacks,
            low_spec,
            postprocess,
            battle_mode,
            muted,
            volume,
            render_accum_ms: 0.0,
            fps_window_ms: 0.0,
            fps_window_frames: 0,
            swf_fps_window_frames: 0,
            swf_frame_elapsed_ms: 0.0,
            swf_frame_period_ms: 40.0,
            transition_pending: false,
            has_rendered_first_frame: false,
            gc_accum_ms: 0.0,
            last_gc_live_textures: 0,
            swf_render_ema_ms: 4.0,
            drs_scale: 1.0,
            drs_eval_ms: 0.0,
            evicted_shapes_total: 0,
            evicted_bitmaps_total: 0,
            extra_pool_us: 0,
            extra_post_us: 0,
            extra_post_calls: 0,
        };

        // Prime any queued root-movie fetch future immediately.
        engine.local_pool.run_until_stalled();
        Ok(engine)
    }

    /// Runs one engine cycle: polls async futures, advances AVM1/AVM2 by
    /// `real_dt_ms * speed_multiplier`, drains `AoqiHostBridge` actions (invoking
    /// ActionScript callbacks directly), renders Flash ONLY on dirty frames
    /// (`player.needs_render()`), runs single-pass 1080p CAS + temporal frame
    /// interpolation at up to locked 60 FPS, and executes periodic LRU GPU cache
    /// eviction + AVM2 GC.
    pub fn tick_and_render(&mut self, real_dt_ms: f64, window_minimized: bool) -> TickReport {
        let clamped_dt = if real_dt_ms.is_finite() && real_dt_ms > 0.0 {
            real_dt_ms.min(MAX_REAL_DT_MS)
        } else {
            0.0
        };
        let effective_dt_ms = (clamped_dt * f64::from(self.low_spec.speed_multiplier))
            .min(MAX_EFFECTIVE_TICK_DT_MS);

        // 1. Poll pending async loader/network futures BEFORE locking `player`.
        //    During active foreground gameplay, cap each poll slice to 6 ms so a
        //    50-SWF burst never freezes the UI for multiple seconds!
        let pool_budget = if window_minimized
            || self.low_spec.headless_render_paused
            || !self.has_rendered_first_frame
        {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(6)
        };
        let t_pool0 = std::time::Instant::now();
        self.poll_local_pool_budgeted(pool_budget);
        self.extra_pool_us += t_pool0.elapsed().as_micros() as u64;

        // 2. Advance AVM1/AVM2 timeline, sockets, timers, and audio.
        let current_frame = {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.tick(FloatDuration::from_millis(effective_dt_ms));
            player.current_frame()
        };

        // 2b. Drain any intercepted plaintext outbound `SocketClient.sendXtMessage` calls
        //     when live protocol recording ("录制常规 / 录制重置") is armed.
        for (ext, cmd, ext_params) in ruffle_core::drain_aoqi_recorded_xts() {
            let params_json = external_to_host(&ext_params).to_json();
            let raw_preview = serde_json::to_string(&params_json)
                .unwrap_or_default()
                .chars()
                .take(220)
                .collect::<String>();
            self.packet_tap.record_plaintext_packet(aoqi_protocol::XtPacket {
                direction: aoqi_protocol::PacketDirection::Outbound,
                ext,
                cmd,
                room_id: None,
                params: params_json,
                raw_preview,
                timestamp_ms: aoqi_telemetry::unix_millis(),
            });
        }

        // 3. Poll any new futures spawned during `tick()` with a tight 3 ms slice.
        let t_pool1 = std::time::Instant::now();
        self.poll_local_pool_budgeted(Duration::from_millis(3));
        self.extra_pool_us += t_pool1.elapsed().as_micros() as u64;

        // 4. Drain queued host bridge actions: invoke AS callbacks directly and
        //    surface UI-facing actions (`OpenWebLogin`, `OpenExternalOverlay`, `CloseOverlay`).
        let mut invoked_callbacks = Vec::new();
        let mut ui_actions = Vec::new();
        for action in self.bridge.drain_actions() {
            match action {
                HostAction::InvokeAsCallback { name, args } => {
                    let ext_args: Vec<_> = args.iter().map(host_to_external).collect();
                    {
                        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = player.call_internal_interface(&name, ext_args);
                    }
                    invoked_callbacks.push(name);
                }
                other => ui_actions.push(other),
            }
        }
        if !invoked_callbacks.is_empty() {
            let started = std::time::Instant::now();
            self.poll_local_pool_budgeted(Duration::from_millis(1));
            self.extra_pool_us += started.elapsed().as_micros() as u64;
        }

        // 5. Decoupled 60 FPS presentation gate + smart dirty-frame Flash rendering.
        self.swf_frame_elapsed_ms += clamped_dt;
        let should_present = self.low_spec.evaluate_render_gate(
            clamped_dt,
            window_minimized,
            &mut self.render_accum_ms,
        );

        let rendered = if should_present {
            // The network pump and callback handlers above can also dirty the stage.
            let do_swf_render = !self.has_rendered_first_frame
                || self.player.lock().unwrap_or_else(|e| e.into_inner()).needs_render();
            if do_swf_render {
                // Snapshot previous stage frame on GPU before Ruffle overwrites it (~0.03 ms).
                self.transition_pending = false;
                if self.has_rendered_first_frame && self.low_spec.frame_interp > 0
                    && self.swf_frame_elapsed_ms < 120.0 {
                    if let (EngineRenderMode::Wgpu { descriptors, .. }, Some(post)) =
                        (&self.render_mode, self.postprocess.as_mut())
                    {
                        let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(renderer) =
                            <dyn Any>::downcast_ref::<WgpuRenderBackend<StageTextureTarget>>(
                                player.renderer(),
                            )
                        {
                            post.snapshot_prev_frame(
                                &descriptors.device,
                                &descriptors.queue,
                                renderer.target().texture(),
                            );
                            self.transition_pending = true;
                        }
                    }
                }

                let render_t0 = std::time::Instant::now();
                {
                    let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
                    player.render();
                }
                let render_ms = render_t0.elapsed().as_secs_f64() * 1000.0;
                self.swf_render_ema_ms = self.swf_render_ema_ms * 0.85 + render_ms * 0.15;

                if self.has_rendered_first_frame && self.swf_frame_elapsed_ms >= 6.0 {
                    // Exponential moving average of live SWF frame interval (~40 ms for 25 FPS Aoqi,
                    // down to 8.33 ms at 2x-10x battle speedup for smooth 90/120 FPS interpolation).
                    let sample = self.swf_frame_elapsed_ms.clamp(8.0, 100.0);
                    self.swf_frame_period_ms = self.swf_frame_period_ms * 0.8 + sample * 0.2;
                }
                self.swf_frame_elapsed_ms = 0.0;
                self.has_rendered_first_frame = true;
                self.low_spec.swf_rendered_frames =
                    self.low_spec.swf_rendered_frames.saturating_add(1);
                self.swf_fps_window_frames = self.swf_fps_window_frames.saturating_add(1);
            }

            // Finish a blend exactly once. A static stage can then reuse the previous
            // GPU output, even when temporal smoothing is enabled.
            let update_output = do_swf_render || self.transition_pending;
            if self.uses_postprocess() && update_output {
                let t_post = std::time::Instant::now();
                if let (EngineRenderMode::Wgpu { descriptors, .. }, Some(post)) =
                    (&self.render_mode, self.postprocess.as_mut())
                {
                    let alpha = if self.transition_pending {
                        (self.swf_frame_elapsed_ms / self.swf_frame_period_ms.max(8.33))
                            .clamp(0.0, 1.0) as f32
                    } else {
                        1.0
                    };
                    self.transition_pending = alpha < 0.995;
                    let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(renderer) =
                        <dyn Any>::downcast_ref::<WgpuRenderBackend<StageTextureTarget>>(
                            player.renderer(),
                        )
                    {
                        let target = renderer.target();
                        // Potato uses the ultra-fast 5-tap CAS + 1-tap Interp path so 2-CU iGPUs lock 60 FPS;
                        // Balanced & HighQuality enable 5-tap Catmull-Rom bicubic whenever upscaling.
                        let use_bicubic = !matches!(self.low_spec.preset, PerformancePreset::Potato);
                        post.render(
                            &descriptors.device,
                            &descriptors.queue,
                            target.texture(),
                            target.texture_view(),
                            target.generation(),
                            self.low_spec.present_width,
                            self.low_spec.present_height,
                            self.low_spec.enhance,
                            self.low_spec.frame_interp,
                            alpha,
                            use_bicubic,
                        );
                    }
                }
                self.extra_post_us += t_post.elapsed().as_micros() as u64;
                self.extra_post_calls += 1;
            }

            update_output
        } else {
            false
        };
        if rendered {
            self.low_spec.rendered_frames = self.low_spec.rendered_frames.saturating_add(1);
            self.fps_window_frames = self.fps_window_frames.saturating_add(1);
        } else {
            self.low_spec.skipped_renders = self.low_spec.skipped_renders.saturating_add(1);
            if self.low_spec.effective_render_fps(window_minimized) == 0 {
                self.low_spec.estimated_fps = 0.0;
                self.low_spec.swf_fps = 0.0;
                self.fps_window_ms = 0.0;
                self.fps_window_frames = 0;
                self.swf_fps_window_frames = 0;
            }
        }

        // Count actual elapsed time including stalls, not the capped AVM time step.
        // Neither engine output nor SWF redraw rates measure swapchain presentation.
        if real_dt_ms.is_finite() && real_dt_ms > 0.0 {
            self.fps_window_ms += real_dt_ms;
        }
        if self.fps_window_ms >= 500.0 {
            self.low_spec.estimated_fps =
                (f64::from(self.fps_window_frames) * 1000.0 / self.fps_window_ms) as f32;
            self.low_spec.swf_fps =
                (f64::from(self.swf_fps_window_frames) * 1000.0 / self.fps_window_ms) as f32;
            self.fps_window_ms = 0.0;
            self.fps_window_frames = 0;
            self.swf_fps_window_frames = 0;
        }

        // 5b. Universal Auto-Adaptive Dynamic Resolution Scaler (DRS):
        //     Protects Intel/AMD iGPUs and loaded GPUs from sustained frame-budget overruns
        //     without falsely downscaling fast RTX/RX/Arc dGPUs rendering 2K/4K @ 90-120 FPS.
        if self.low_spec.auto_adapt
            && !window_minimized
            && !self.low_spec.headless_render_paused
        {
            self.drs_eval_ms += clamped_dt;
            if self.drs_eval_ms >= 3_500.0 {
                self.drs_eval_ms = 0.0;
                let prev = self.drs_scale;
                let high_thresh_ms = if self.low_spec.gpu_tier.is_integrated_or_software() {
                    14.5
                } else {
                    22.0
                };
                let low_thresh_ms = high_thresh_ms * 0.48;
                if self.swf_render_ema_ms > high_thresh_ms && self.drs_scale > 0.72 {
                    self.drs_scale = (self.drs_scale - 0.12).max(0.70);
                } else if self.swf_render_ema_ms < low_thresh_ms && self.drs_scale < 0.99 {
                    self.drs_scale = (self.drs_scale + 0.12).min(1.0);
                }
                if (self.drs_scale - prev).abs() > 0.01 {
                    let (pw, ph) = (self.low_spec.present_width, self.low_spec.present_height);
                    let sf = self.cfg.scale_factor;
                    self.resize_stage(pw, ph, sf);
                }
            }
        } else {
            if (self.drs_scale - 1.0).abs() > 0.01 {
                self.drs_scale = 1.0;
                let (pw, ph) = (self.low_spec.present_width, self.low_spec.present_height);
                let sf = self.cfg.scale_factor;
                self.resize_stage(pw, ph, sf);
            }
            self.drs_eval_ms = 0.0;
        }

        // 6. Zero-stutter periodic maintenance during active 60 FPS gameplay:
        //    never trigger stop-the-world GC on transient HighQuality CAB churn!
        let mut gc_ran = false;
        self.gc_accum_ms += clamped_dt;
        let gc_period_ms = (self.low_spec.gc_interval_secs.saturating_mul(1_000)) as f64;
        let pressure_gc = if self.gc_accum_ms >= 12_000.0 {
            let stats = {
                let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
                player.render_memory_stats()
            };
            // Reclaim closed-panel (Pet Bag / World Map / Activity) GPU textures & meshes promptly
            // (zero-stutter because `.mshc` reloads any revisited shape in ~0.03 ms!).
            (stats.live_textures > self.last_gc_live_textures.saturating_add(180)
                && stats.live_textures > 420)
                || stats.live_meshes > 1_450
        } else {
            false
        };
        if pressure_gc {
            self.gc_accum_ms = 0.0;
            if window_minimized || self.low_spec.headless_render_paused {
                self.trigger_gc();
            } else {
                self.soft_maintenance_trim();
            }
            gc_ran = true;
        } else if gc_period_ms > 0.0 && self.gc_accum_ms >= gc_period_ms {
            self.gc_accum_ms = 0.0;
            if window_minimized || self.low_spec.headless_render_paused {
                self.trigger_gc();
            } else {
                self.soft_maintenance_trim();
            }
            gc_ran = true;
        }

        TickReport {
            avm_ticked: true,
            present_due: should_present,
            rendered,
            skipped_render: !rendered,
            gc_ran,
            invoked_callbacks,
            ui_actions,
            effective_dt_ms,
            estimated_fps: self.low_spec.estimated_fps,
            current_frame,
        }
    }

    fn poll_local_pool_budgeted(&mut self, max_duration: Duration) {
        let deadline = std::time::Instant::now() + max_duration;
        while self.local_pool.try_run_one() {
            if std::time::Instant::now() >= deadline {
                break;
            }
        }
    }

    /// Immediately renders the Flash stage + post-process pass if an interactive input
    /// event (`MouseDown`/`MouseUp`/`MouseWheel`/`KeyDown`) dirtied the display list,
    /// eliminating up to 40 ms of wait until the next 25 FPS SWF tick!
    pub fn render_if_dirty_immediate(&mut self) -> bool {
        if self.low_spec.headless_render_paused {
            return false;
        }
        let needs_render = {
            let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.needs_render()
        };
        if !needs_render {
            return false;
        }
        {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.render();
        }
        self.swf_frame_elapsed_ms = 0.0;
        // Never blend stale history back in after a direct mouse/keyboard update.
        self.transition_pending = false;
        self.low_spec.rendered_frames = self.low_spec.rendered_frames.saturating_add(1);
        self.fps_window_frames = self.fps_window_frames.saturating_add(1);
        self.has_rendered_first_frame = true;
        self.low_spec.swf_rendered_frames = self.low_spec.swf_rendered_frames.saturating_add(1);
        self.swf_fps_window_frames = self.swf_fps_window_frames.saturating_add(1);

        if self.uses_postprocess() {
            if let (EngineRenderMode::Wgpu { descriptors, .. }, Some(post)) =
                (&self.render_mode, self.postprocess.as_mut())
            {
                let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(renderer) =
                    <dyn Any>::downcast_ref::<WgpuRenderBackend<StageTextureTarget>>(
                        player.renderer(),
                    )
                {
                    let target = renderer.target();
                    let use_bicubic = !matches!(self.low_spec.preset, PerformancePreset::Potato);
                    post.render(
                        &descriptors.device,
                        &descriptors.queue,
                        target.texture(),
                        target.texture_view(),
                        target.generation(),
                        self.low_spec.present_width,
                        self.low_spec.present_height,
                        self.low_spec.enhance,
                        self.low_spec.frame_interp,
                        1.0,
                        use_bicubic,
                    );
                }
            }
        }
        true
    }

    fn uses_postprocess(&self) -> bool {
        self.postprocess.is_some()
            && (self.low_spec.enhance
                || self.low_spec.frame_interp > 0
                || self.low_spec.internal_width != self.low_spec.present_width
                || self.low_spec.internal_height != self.low_spec.present_height)
    }

    /// Applies one of the four hardware-adaptive performance presets live.
    pub fn apply_preset(&mut self, preset: PerformancePreset) {
        self.low_spec.apply_preset(preset);
        self.render_accum_ms = 0.0;
        self.drs_scale = 1.0;
        let (pw, ph) = (self.low_spec.present_width, self.low_spec.present_height);
        let sf = self.cfg.scale_factor;
        self.resize_stage(pw, ph, sf);
        let max_bm = self.current_max_bitmap_dim();
        {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.set_max_bitmap_dimension(max_bm);
            player.set_slim_effects(self.low_spec.slim_effects);
        }
        self.logger.log_src(
            LogLevel::Info,
            "engine",
            format!(
                "applied preset {:?} (quality={}->eff={}, res={:?}[{:?}], internal={}x{}, target_fps={}, max_bm={}px, headless_pause={})",
                preset,
                self.low_spec.quality.as_str(),
                self.low_spec.effective_quality.as_str(),
                self.low_spec.resolution_target,
                self.low_spec.resolved_resolution,
                self.low_spec.internal_width,
                self.low_spec.internal_height,
                self.low_spec.target_fps,
                max_bm,
                self.low_spec.headless_render_paused
            ),
        );
    }

    /// Updates target resolution tier (`Auto / 720P / 1080P / 1440P / 4K`) live,
    /// recalculating internal Flash stage size, MSAA VRAM safety clamp, and bitmap cap.
    pub fn set_resolution_target(
        &mut self,
        target: ResolutionTarget,
        resolved_auto: ResolutionTarget,
    ) {
        self.low_spec.resolution_target = target;
        self.low_spec.resolved_resolution = resolved_auto;
        self.cfg.performance.resolution = target;
        self.cfg.resolved_resolution = resolved_auto;
        self.drs_scale = 1.0;
        let (pw, ph) = (self.low_spec.present_width, self.low_spec.present_height);
        let sf = self.cfg.scale_factor;
        self.resize_stage(pw, ph, sf);
        let max_bm = self.current_max_bitmap_dim();
        {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.set_max_bitmap_dimension(max_bm);
        }
        self.logger.log_src(
            LogLevel::Info,
            "engine",
            format!(
                "resolution target updated: {:?} (resolved={:?}) -> internal={}x{} present={}x{} eff_quality={} max_bm={}px",
                target,
                resolved_auto,
                self.low_spec.internal_width,
                self.low_spec.internal_height,
                self.low_spec.present_width,
                self.low_spec.present_height,
                self.low_spec.effective_quality.as_str(),
                max_bm,
            ),
        );
    }

    /// Enables or disables universal runtime dynamic resolution adaptation (`auto_adapt`).
    pub fn set_auto_adapt(&mut self, enabled: bool) {
        self.low_spec.auto_adapt = enabled;
        self.cfg.performance.auto_adapt = enabled;
        if !enabled && (self.drs_scale - 1.0).abs() > 0.01 {
            self.drs_scale = 1.0;
            let (pw, ph) = (self.low_spec.present_width, self.low_spec.present_height);
            let sf = self.cfg.scale_factor;
            self.resize_stage(pw, ph, sf);
        }
    }

    /// Updates detected live GPU tier so 4K MSAA/bitmap limits match the active adapter.
    pub fn set_gpu_tier(&mut self, tier: GpuTier) {
        self.low_spec.gpu_tier = tier;
        self.cfg.gpu_tier = tier;
        let (pw, ph) = (self.low_spec.present_width, self.low_spec.present_height);
        let sf = self.cfg.scale_factor;
        self.resize_stage(pw, ph, sf);
    }

    /// Sets or clears a transient presentation FPS cap during background/low-spec automation
    /// without altering the user's configured `target_fps`.
    pub fn set_automation_fps_cap(&mut self, cap: Option<u32>) {
        if self.low_spec.automation_fps_cap != cap {
            self.low_spec.automation_fps_cap = cap;
            self.render_accum_ms = 0.0;
        }
    }

    fn current_max_bitmap_dim(&self) -> u32 {
        let eff_res = match self.low_spec.resolution_target {
            ResolutionTarget::Auto => self.low_spec.resolved_resolution,
            explicit => explicit,
        };
        effective_max_bitmap_dim(self.low_spec.preset, eff_res, self.low_spec.gpu_tier)
    }

    fn max_texture_dimension(&self) -> u32 {
        match &self.render_mode {
            EngineRenderMode::Wgpu { descriptors, .. } => {
                descriptors.limits.max_texture_dimension_2d.clamp(1024, 4096)
            }
            EngineRenderMode::HeadlessNull => 4096,
        }
    }

    /// Toggles low-spec slim-effects mode live (skips heavy multi-pass GPU filters
    /// and non-mask CAB offscreen render targets on iGPUs).
    pub fn set_slim_effects(&mut self, enabled: bool) {
        self.low_spec.slim_effects = enabled;
        self.cfg.performance.slim_effects = enabled;
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.set_slim_effects(enabled);
    }

    /// Toggles WGSL Contrast-Adaptive Sharpening (`display.enhance`) live.
    pub fn set_enhance(&mut self, enabled: bool) {
        if self.low_spec.enhance != enabled {
            self.has_rendered_first_frame = false;
        }
        self.low_spec.enhance = enabled;
        self.cfg.enhance = enabled;
    }

    /// Configures temporal frame interpolation mode (`0=off, 1=smooth 60fps, 2=high dynamic`).
    pub fn set_frame_interp(&mut self, mode: i32) {
        if self.low_spec.frame_interp != mode.clamp(0, 2) {
            self.has_rendered_first_frame = false;
            self.transition_pending = false;
        }
        self.low_spec.frame_interp = mode.clamp(0, 2);
        self.cfg.frame_interp = self.low_spec.frame_interp;
    }

    /// Hooks Aoqi's native AVM2 `BattleSimpleResManager` & `BattleFlowManager` for
    /// BattleMode `0` (Full) / `1` (Simplified) / `2` (UltraFast Skip).
    pub fn apply_battle_mode(&mut self, mode: u8) -> Result<String, String> {
        self.battle_mode = mode;
        self.cfg.battle_mode = mode;
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.apply_aoqi_battle_mode(mode)
    }

    /// Invokes Aoqi's native AVM2 `mmo.common.Loading.reset()/close()` to dismiss
    /// stuck loading spinners ("消除卡圈").
    pub fn clear_loading_spinner(&mut self) -> Result<String, String> {
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.clear_aoqi_loading_spinner()
    }

    /// Sets the AVM speed multiplier (clamped to `1..=10`).
    pub fn set_speed(&mut self, speed: u8) {
        self.low_spec.speed_multiplier = speed.clamp(1, 10);
    }

    /// Sets the target presentation frame rate (`0` pauses rendering; non-zero clamped to `10..=120`).
    pub fn set_target_fps(&mut self, fps: u32) {
        self.low_spec.target_fps = if fps == 0 { 0 } else { fps.clamp(10, 120) };
        self.render_accum_ms = 0.0;
    }

    /// Applies a new Flash stage quality (`Low` / `Medium` / `High` / `Best`) live,
    /// respecting 4K / iGPU VRAM safety bounds.
    pub fn set_quality(&mut self, quality: StageQualityPref) {
        self.low_spec.quality = quality;
        let eff = effective_stage_quality(
            quality,
            self.low_spec.gpu_tier,
            self.low_spec.internal_height,
        );
        self.low_spec.effective_quality = eff;
        let ruffle_quality = stage_quality_from_pref(eff);
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.set_quality(ruffle_quality);
    }

    /// Toggles zero-GPU headless grind mode (0 FPS stage render while AVM2 runs at full speed).
    pub fn set_headless_render_paused(&mut self, paused: bool) {
        self.low_spec.headless_render_paused = paused;
        self.render_accum_ms = 0.0;
        if paused {
            self.low_spec.estimated_fps = 0.0;
        }
    }

    /// Configures background-sleep throttling when the window is minimized.
    pub fn set_background_sleep(&mut self, enabled: bool, background_fps: u32) {
        self.low_spec.background_sleep = enabled;
        self.low_spec.background_fps = background_fps.clamp(0, 60);
        self.render_accum_ms = 0.0;
    }

    /// Configures the periodic incremental GC / cache maintenance cadence (seconds).
    pub fn set_gc_interval_secs(&mut self, secs: u64) {
        self.low_spec.gc_interval_secs = secs.clamp(5, 3_600);
    }

    /// Mutes or unmutes audio without losing the saved volume level.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        let effective = if self.muted { 0.0 } else { self.volume };
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.set_volume(effective);
    }

    /// Sets master linear volume (`0.0..=1.0`), respecting the current mute flag.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.8
        };
        let effective = if self.muted { 0.0 } else { self.volume };
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.set_volume(effective);
    }

    /// Resizes the presentation viewport (`width x height`) and updates internal
    /// Flash stage dimensions according to `resolution_target` (`Auto / 720P / 1080P / 1440P / 4K`),
    /// active preset, and dynamic anti-stutter scale (`drs_scale`).
    pub fn resize_stage(&mut self, width: u32, height: u32, scale_factor: f64) {
        let width = width.max(1);
        let height = height.max(1);
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let max_tex_dim = self.max_texture_dimension();
        let (internal_w, internal_h) = compute_internal_stage_size(
            width,
            height,
            self.low_spec.resolution_target,
            self.low_spec.resolved_resolution,
            self.low_spec.preset,
            self.drs_scale,
            max_tex_dim,
        );
        let eff_quality = effective_stage_quality(
            self.low_spec.quality,
            self.low_spec.gpu_tier,
            internal_h,
        );
        let quality_changed = eff_quality != self.low_spec.effective_quality;
        self.low_spec.effective_quality = eff_quality;

        self.cfg.width = width;
        self.cfg.height = height;
        self.cfg.scale_factor = scale_factor;
        self.low_spec.present_width = width;
        self.low_spec.present_height = height;
        self.low_spec.internal_width = internal_w;
        self.low_spec.internal_height = internal_h;

        if let (EngineRenderMode::Wgpu { descriptors, .. }, Some(post)) =
            (&self.render_mode, self.postprocess.as_mut())
        {
            post.ensure_output_size(&descriptors.device, width, height);
            post.reset_history();
        }

        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        if quality_changed {
            player.set_quality(stage_quality_from_pref(eff_quality));
        }
        player.set_viewport_dimensions(ViewportDimensions {
            width: internal_w,
            height: internal_h,
            scale_factor,
        });
        self.has_rendered_first_frame = false;
    }

    /// Dispatches a window/input event (`PlayerEvent`) into the Flash stage,
    /// transparently scaling pointer coordinates from presentation pixels to internal
    /// Flash stage pixels when adaptive low-spec render scaling is active.
    pub fn handle_event(&mut self, mut event: PlayerEvent) -> bool {
        let pw = self.low_spec.present_width.max(1) as f64;
        let ph = self.low_spec.present_height.max(1) as f64;
        let iw = self.low_spec.internal_width.max(1) as f64;
        let ih = self.low_spec.internal_height.max(1) as f64;
        if (iw - pw).abs() > 0.5 || (ih - ph).abs() > 0.5 {
            let sx = iw / pw;
            let sy = ih / ph;
            match &mut event {
                PlayerEvent::MouseMove { x, y }
                | PlayerEvent::MouseDown { x, y, .. }
                | PlayerEvent::MouseUp { x, y, .. } => {
                    *x *= sx;
                    *y *= sy;
                }
                _ => {}
            }
        }
        let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.handle_event(event)
    }

    /// Synchronizes browser/webview login session cookies into [`AoqiHostBridge`]
    /// and optionally reloads the root SWF movie so the new session takes effect.
    pub fn inject_cookies(&mut self, cookies: &[LoginSessionCookie], reload: bool) {
        self.bridge.sync_cookies(cookies);
        if reload {
            self.reload_movie(None);
        }
    }

    /// Reloads the root SWF movie (optionally overriding its URL) by cleanly
    /// rebuilding the `Player` while reusing GPU descriptors, cache, and cookies.
    pub fn reload_movie(&mut self, url_override: Option<String>) {
        if let Err(err) = self.try_reload_movie(url_override) {
            self.logger.log_src(
                LogLevel::Error,
                "engine",
                format!("reload_movie failed: {err}"),
            );
        }
    }

    /// Fallible variant of [`Self::reload_movie`] returning an `anyhow::Result<()>`.
    pub fn try_reload_movie(&mut self, url_override: Option<String>) -> anyhow::Result<()> {
        if let Some(url) = url_override {
            if !url.trim().is_empty() {
                self.cfg.swf_url = url;
            }
        }

        self.packet_tap.reset_streams();
        self.registered_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // Keep the previous movie's load status intact if building the next player fails.
        let next_ui_state = SharedUiState::default();
        let new_pool = LocalPool::new();
        let mut internal_cfg = self.cfg.clone();
        internal_cfg.width = self.low_spec.internal_width.max(1);
        internal_cfg.height = self.low_spec.internal_height.max(1);
        let new_player = build_player(
            &internal_cfg,
            &self.render_mode,
            &self.low_spec,
            None,
            new_pool.spawner(),
            self.runtime.handle(),
            self.bridge.clone(),
            self.packet_tap.clone(),
            self.cache.clone(),
            Arc::clone(&self.patch_manifest),
            self.sockets.clone(),
            next_ui_state.clone(),
            Arc::clone(&self.font_db),
            Arc::clone(&self.registered_callbacks),
            self.logger.clone(),
        )?;

        self.local_pool = new_pool;
        self.ui_state = next_ui_state;
        self.player = new_player;
        self.has_rendered_first_frame = false;
        if let Some(post) = self.postprocess.as_mut() {
            post.reset_history();
        }
        self.set_muted(self.muted);
        self.render_accum_ms = 0.0;
        self.local_pool.run_until_stalled();

        self.logger.log_src(
            LogLevel::Info,
            "engine",
            format!("reloaded SWF movie: {}", self.cfg.swf_url),
        );
        Ok(())
    }

    pub fn league_sign_once(&self) -> anyhow::Result<()> {
        self.player.lock().unwrap_or_else(|e| e.into_inner()).aoqi_league_sign_once()
            .map_err(anyhow::Error::msg)
    }

    pub fn hunt_once(&self, click: bool) -> anyhow::Result<()> {
        self.player.lock().unwrap_or_else(|e| e.into_inner()).aoqi_hunt_once(click)
            .map_err(anyhow::Error::msg)
    }

    pub fn click_ranked_button(&self, ready: bool) -> bool {
        self.player.lock().unwrap_or_else(|e| e.into_inner()).click_aoqi_ranked_button(ready)
    }

    pub fn ranked_playback_finished(&self) -> bool {
        self.player.lock().unwrap_or_else(|e| e.into_inner()).aoqi_ranked_playback_finished()
    }

    pub fn close_ranked_battle_notice(&self) -> bool {
        self.player.lock().unwrap_or_else(|e| e.into_inner()).close_aoqi_ranked_battle_notice()
    }

    pub fn close_ranked_result(&self, detail: bool) -> bool {
        self.player.lock().unwrap_or_else(|e| e.into_inner()).close_aoqi_ranked_result(detail)
    }

    /// Sends an outbound Xt command to the live game server.
    ///
    /// When Aoqi Legend's live `mmo.ServerClient` is loaded inside AVM2, dispatches
    /// natively through `ServerClient.instance.socketServerClient.sendXtMessage` so
    /// outbound frames carry authentic FlasCC `MsgSeq` sequence numbers & encryption;
    /// otherwise falls back to raw SmartFox JSON framing over [`SocketRegistry`].
    pub fn send_xt(
        &self,
        ext: &str,
        cmd: &str,
        params: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let host_params = HostValue::from_json(params);
        let ext_params = host_to_external(&host_params);
        let avm_res = {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.send_aoqi_xt_message(ext, cmd, ext_params)
        };
        match avm_res {
            Ok(()) => {
                // Drain immediately if the AVM2 sendXtMessage hook captured this outbound call.
                let recorded = ruffle_core::drain_aoqi_recorded_xts();
                if recorded.is_empty() {
                    let raw_preview = serde_json::to_string(params)
                        .unwrap_or_default()
                        .chars()
                        .take(220)
                        .collect::<String>();
                    self.packet_tap.record_plaintext_packet(aoqi_protocol::XtPacket {
                        direction: aoqi_protocol::PacketDirection::Outbound,
                        ext: ext.to_owned(),
                        cmd: cmd.to_owned(),
                        room_id: None,
                        params: params.clone(),
                        raw_preview,
                        timestamp_ms: aoqi_telemetry::unix_millis(),
                    });
                } else {
                    for (r_ext, r_cmd, ext_params) in recorded {
                        let params_json = external_to_host(&ext_params).to_json();
                        let raw_preview = serde_json::to_string(&params_json)
                            .unwrap_or_default()
                            .chars()
                            .take(220)
                            .collect::<String>();
                        self.packet_tap.record_plaintext_packet(aoqi_protocol::XtPacket {
                            direction: aoqi_protocol::PacketDirection::Outbound,
                            ext: r_ext,
                            cmd: r_cmd,
                            room_id: None,
                            params: params_json,
                            raw_preview,
                            timestamp_ms: aoqi_telemetry::unix_millis(),
                        });
                    }
                }
                self.logger.log_src(
                    LogLevel::Info,
                    "engine",
                    format!("sent native AVM2 Xt command: {ext}/{cmd}"),
                );
                Ok(())
            }
            Err(avm_err) => {
                // Only fall back to raw plaintext SmartFox framing when `mmo.ServerClient`
                // is not loaded (e.g., unit tests / raw SmartFox servers); never inject
                // unencrypted JSON onto a live FlasCC-encrypted Aoqi TCP socket!
                if avm_err.contains("unavailable") && self.sockets.has_active_socket() {
                    self.logger.log_src(
                        LogLevel::Debug,
                        "engine",
                        format!("AVM2 ServerClient unavailable ({avm_err}); using raw SmartFox socket fallback for {ext}/{cmd}"),
                    );
                    self.sockets.send_xt(ext, cmd, -1, params).map_err(|sock_err| {
                        anyhow!("raw SmartFox socket fallback failed ({sock_err})")
                    })
                } else {
                    self.logger.log_src(
                        LogLevel::Warn,
                        "engine",
                        format!("native AVM2 sendXtMessage({ext}, {cmd}) failed: {avm_err}"),
                    );
                    Err(anyhow!("native AVM2 sendXtMessage failed: {avm_err}"))
                }
            }
        }
    }

    /// Sends a raw byte frame directly over the active game TCP socket.
    pub fn send_raw_socket_frame(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
        self.sockets.send_raw_frame(bytes)
    }

    /// Arms or disarms zero-cost live AVM2 outbound `sendXtMessage` protocol recording.
    pub fn set_record_outbound_xt(&self, enabled: bool) {
        ruffle_core::set_aoqi_record_outbound_xt(enabled);
    }

    /// Record the next standard evolution choice without collecting other commands.
    pub fn watch_evolution(&self) {
        ruffle_core::watch_aoqi_evolution();
    }

    /// Directly invokes a registered ActionScript ExternalInterface callback.
    pub fn invoke_as_callback(&mut self, name: &str, args: &[HostValue]) -> HostValue {
        let ext_args: Vec<_> = args.iter().map(host_to_external).collect();
        let res = {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.call_internal_interface(name, ext_args)
        };
        self.poll_local_pool_budgeted(Duration::from_millis(1));
        external_to_host(&res)
    }

    /// Zero-stutter incremental maintenance for active 60 FPS gameplay (< 0.5 ms):
    /// evicts idle GPU tessellation/bitmap caches (>180 renders idle), advances
    /// incremental GC debt, and trims oversized renderer pools non-blockingly.
    pub fn soft_maintenance_trim(&mut self) {
        let ((evicted_shapes, evicted_bitmaps), live_after) = {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            let evicted = player.soft_trim_gpu_caches(IDLE_GPU_CACHE_EVICT_FRAMES);
            let live_after = player.render_memory_stats().live_textures;
            (evicted, live_after)
        };
        self.last_gc_live_textures = live_after;
        self.evicted_shapes_total = self
            .evicted_shapes_total
            .saturating_add(evicted_shapes as u64);
        self.evicted_bitmaps_total = self
            .evicted_bitmaps_total
            .saturating_add(evicted_bitmaps as u64);
        self.low_spec.gc_cycles = self.low_spec.gc_cycles.saturating_add(1);
    }

    /// Immediately evicts idle GPU tessellation/bitmap caches (>180 renders idle),
    /// runs a full AVM1/AVM2 GC cycle, and trims wgpu texture/buffer pools.
    pub fn trigger_gc(&mut self) {
        let ((evicted_shapes, evicted_bitmaps), live_after) = {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            let evicted = player.trim_gpu_caches(IDLE_GPU_CACHE_EVICT_FRAMES);
            let live_after = player.render_memory_stats().live_textures;
            (evicted, live_after)
        };
        self.last_gc_live_textures = live_after;
        self.evicted_shapes_total = self
            .evicted_shapes_total
            .saturating_add(evicted_shapes as u64);
        self.evicted_bitmaps_total = self
            .evicted_bitmaps_total
            .saturating_add(evicted_bitmaps as u64);
        self.low_spec.gc_cycles = self.low_spec.gc_cycles.saturating_add(1);
    }

    /// Returns live GPU texture/mesh/pool and AVM2 GC heap diagnostics.
    pub fn memory_diagnostics(&self) -> EngineMemoryDiagnostics {
        let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        let stats = player.render_memory_stats();
        EngineMemoryDiagnostics {
            live_textures: stats.live_textures,
            live_texture_bytes: stats.live_texture_bytes,
            live_meshes: stats.live_meshes,
            live_mesh_bytes: stats.live_mesh_bytes,
            live_gradients: stats.live_gradients,
            pool_textures: stats.pool_textures,
            pool_buffers: stats.pool_buffers,
            created_empty_textures: stats.created_empty_textures,
            created_bitmap_textures: stats.created_bitmap_textures,
            created_static_textures: stats.created_static_textures,
            gpu_alloc_bytes: stats.gpu_alloc_bytes,
            gpu_reserved_bytes: stats.gpu_reserved_bytes,
            gpu_alloc_count: stats.gpu_alloc_count,
            gpu_block_count: stats.gpu_block_count,
            gc_heap_bytes: player.gc_heap_bytes() as u64,
            evicted_shapes_total: self.evicted_shapes_total,
            evicted_bitmaps_total: self.evicted_bitmaps_total,
        }
    }

    /// Takes and resets microsecond-level per-phase execution timings from `Player` + host loop.
    pub fn take_perf_stats(&mut self) -> (ruffle_core::PlayerPerfStats, u64, u64, u64) {
        let p = {
            let mut player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            player.take_perf_stats()
        };
        let pool_us = std::mem::take(&mut self.extra_pool_us);
        let post_us = std::mem::take(&mut self.extra_post_us);
        let post_calls = std::mem::take(&mut self.extra_post_calls);
        (p, pool_us, post_us, post_calls)
    }

    /// Returns one-line deep breakdown of loaded movies, characters, AVM2 domains, ABC/ops, and GC.
    pub fn heap_xray_summary(&self) -> String {
        let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.heap_xray_summary()
    }

    /// Captures the current GPU stage texture (post-processed crisp 1080p when active)
    /// as PNG bytes, optionally saving to `save_path`.
    pub fn capture_screenshot_png(
        &mut self,
        save_path: Option<&Path>,
    ) -> anyhow::Result<(u32, u32, Vec<u8>)> {
        let descriptors = match &self.render_mode {
            EngineRenderMode::Wgpu { descriptors, .. } => Arc::clone(descriptors),
            EngineRenderMode::HeadlessNull => {
                bail!("screenshot capture requires GPU wgpu renderer (engine is in headless NullRenderer mode)")
            }
        };

        let (width, height, png_bytes) = if self.uses_postprocess() {
            if let Some(post) = self.postprocess.as_ref() {
                post.capture_png(&descriptors.device, &descriptors.queue)?
            } else {
                unreachable!()
            }
        } else {
            let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
            let renderer = <dyn Any>::downcast_ref::<WgpuRenderBackend<StageTextureTarget>>(
                player.renderer(),
            )
            .ok_or_else(|| {
                anyhow!("active renderer is not WgpuRenderBackend<StageTextureTarget>")
            })?;
            renderer
                .target()
                .capture_png(&descriptors.device, &descriptors.queue)?
        };

        if let Some(path) = save_path {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).with_context(|| {
                        format!("failed to create screenshot directory {}", parent.display())
                    })?;
                }
            }
            std::fs::write(path, &png_bytes).with_context(|| {
                format!("failed to write screenshot PNG to {}", path.display())
            })?;
        }

        Ok((width, height, png_bytes))
    }

    /// Returns the live stage `wgpu::TextureView` (post-processed 1080p CAS+Interp when
    /// enabled, or direct stage texture otherwise) and its generation counter so
    /// `aoqi-client` can bind or re-register the stage directly inside `egui`.
    pub fn stage_texture_view(&mut self) -> Option<(wgpu::TextureView, u64)> {
        if !matches!(self.render_mode, EngineRenderMode::Wgpu { .. }) {
            return None;
        }
        if self.uses_postprocess() {
            if let Some(post) = self.postprocess.as_ref() {
                let (view, gen) = post.output_view();
                // Combine with bit 63 flag so switching between postprocess and direct always re-binds.
                return Some((view.clone(), gen | (1u64 << 63)));
            }
        }
        let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        let renderer = <dyn Any>::downcast_ref::<WgpuRenderBackend<StageTextureTarget>>(
            player.renderer(),
        )?;
        let target = renderer.target();
        Some((target.texture_view().clone(), target.generation()))
    }

    /// Replaces the active SHA-256 verified compatibility [`PatchManifest`] live.
    pub fn set_patch_manifest(&mut self, manifest: PatchManifest) {
        *self
            .patch_manifest
            .write()
            .unwrap_or_else(|e| e.into_inner()) = manifest;
    }

    pub fn bridge(&self) -> &AoqiHostBridge {
        &self.bridge
    }

    pub fn packet_tap(&self) -> &PacketTap {
        &self.packet_tap
    }

    pub fn cache(&self) -> &AssetCache {
        &self.cache
    }

    pub fn low_spec_state(&self) -> LowSpecState {
        self.low_spec.clone()
    }

    /// Cumulative Flash redraws and updated stage textures, including immediate
    /// input renders and excluding skipped render work on an unchanged stage.
    pub fn frame_counts(&self) -> (u64, u64) {
        (self.low_spec.swf_rendered_frames, self.low_spec.rendered_frames)
    }

    pub fn cursor(&self) -> MouseCursor {
        self.ui_state.cursor()
    }

    pub fn mouse_visible(&self) -> bool {
        self.ui_state.mouse_visible()
    }

    pub fn swf_url(&self) -> &str {
        &self.cfg.swf_url
    }

    pub fn last_download_error(&self) -> Option<String> {
        self.ui_state.last_download_error()
    }

    /// True after parsing this movie's SWF header, independent of target allocation.
    pub fn root_movie_loaded(&self) -> bool {
        self.ui_state.root_movie_loaded.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn has_active_socket(&self) -> bool {
        self.sockets.has_active_socket()
    }

    pub fn active_socket_endpoints(&self) -> Vec<(String, u16)> {
        self.sockets.active_endpoints()
    }

    pub fn is_playing(&self) -> bool {
        let player = self.player.lock().unwrap_or_else(|e| e.into_inner());
        player.is_playing()
    }

    pub fn registered_callbacks(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .registered_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        names.sort();
        names
    }

    pub fn has_callback(&self, name: &str) -> bool {
        self.registered_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name)
    }
}

#[expect(clippy::too_many_arguments)]
fn build_player(
    cfg: &EngineLaunchConfig,
    render_mode: &EngineRenderMode,
    low_spec: &LowSpecState,
    inline_swf_bytes: Option<&[u8]>,
    spawner: futures::executor::LocalSpawner,
    runtime: tokio::runtime::Handle,
    bridge: AoqiHostBridge,
    packet_tap: PacketTap,
    cache: AssetCache,
    patch_manifest: Arc<RwLock<PatchManifest>>,
    sockets: SocketRegistry,
    ui_state: SharedUiState,
    font_db: Arc<fontdb::Database>,
    registered_callbacks: Arc<Mutex<HashSet<String>>>,
    logger: Logger,
) -> anyhow::Result<Arc<Mutex<Player>>> {
    let base_url = parse_base_url(&cfg.base_url, &cfg.swf_url)?;
    let nav_cfg = AoqiNavigatorConfig::new(base_url, cfg.referer.clone());
    let navigator = AoqiNavigatorBackend::new(
        nav_cfg,
        spawner,
        runtime,
        bridge.clone(),
        packet_tap,
        cache,
        patch_manifest,
        sockets,
        logger.clone(),
    )?;

    let storage: Box<dyn StorageBackend> = if !cfg.save_dir.as_os_str().is_empty() {
        Box::new(DiskStorageBackend::new(cfg.save_dir.clone()))
    } else {
        Box::new(MemoryStorageBackend::new())
    };

    let root_loaded = Arc::clone(&ui_state.root_movie_loaded);
    let ui_backend = AoqiUiBackend::new(font_db, ui_state, logger.clone());
    let ext_provider =
        AoqiExternalInterfaceProvider::new(bridge, logger.clone(), registered_callbacks);

    let mut builder = PlayerBuilder::new()
        .with_navigator(navigator)
        .with_storage(storage)
        .with_ui(ui_backend)
        .with_video(SoftwareVideoBackend::new())
        .with_log(AoqiLogBackend::new(logger.clone()))
        .with_external_interface(Box::new(ext_provider))
        .with_fs_commands(Box::new(AoqiFsCommandProvider::new(logger.clone())))
        .with_autoplay(true)
        .with_letterbox(Letterbox::On)
        .with_tick_mode(TickMode::ConstantRate)
        .with_load_behavior(LoadBehavior::Streaming)
        .with_quality(stage_quality_from_pref(low_spec.effective_quality))
        .with_viewport_dimensions(cfg.width, cfg.height, cfg.scale_factor)
        .with_max_execution_duration(Duration::from_secs(30))
        .with_page_url(if cfg.page_url.is_empty() {
            None
        } else {
            Some(cfg.page_url.clone())
        });

    match render_mode {
        EngineRenderMode::Wgpu {
            descriptors,
            stage_generation,
        } => {
            let target = StageTextureTarget::with_generation_counter(
                &descriptors.device,
                cfg.width,
                cfg.height,
                Arc::clone(stage_generation),
            );
            let renderer = WgpuRenderBackend::new(Arc::clone(descriptors), target)
                .map_err(|e| anyhow!("failed to create WgpuRenderBackend: {e}"))?;
            builder = builder.with_renderer(renderer);

            match CpalAudioBackend::new(None) {
                Ok(audio) => {
                    builder = builder.with_audio(audio);
                }
                Err(err) => {
                    logger.log_src(
                        LogLevel::Warn,
                        "audio",
                        format!("CPAL audio unavailable ({err}); falling back to NullAudioBackend"),
                    );
                    builder = builder.with_audio(NullAudioBackend::new());
                }
            }
        }
        EngineRenderMode::HeadlessNull => {
            builder = builder
                .with_renderer(NullRenderer::new(ViewportDimensions {
                    width: cfg.width,
                    height: cfg.height,
                    scale_factor: cfg.scale_factor,
                }))
                .with_audio(NullAudioBackend::new());
        }
    }

    if let Some(swf_bytes) = inline_swf_bytes {
        let movie = ruffle_core::tag_utils::SwfMovieData::from_data(
            swf_bytes,
            cfg.swf_url.clone(),
            None,
            None,
        )
        .map_err(|e| anyhow!("invalid inline SWF bytes: {e}"))?;
        builder = builder.with_movie(movie);
        root_loaded.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    let player = builder.build();
    {
        let mut guard = player.lock().unwrap_or_else(|e| e.into_inner());
        configure_default_chinese_fonts(&mut guard);
        let eff_res = match low_spec.resolution_target {
            ResolutionTarget::Auto => low_spec.resolved_resolution,
            explicit => explicit,
        };
        guard.set_max_bitmap_dimension(effective_max_bitmap_dim(
            low_spec.preset,
            eff_res,
            low_spec.gpu_tier,
        ));
        guard.set_slim_effects(low_spec.slim_effects);

        let effective_vol = if cfg.muted { 0.0 } else { cfg.volume };
        guard.set_volume(effective_vol);

        if inline_swf_bytes.is_none() && !cfg.swf_url.trim().is_empty() {
            let swf_url = cfg.swf_url.clone();
            let meta_logger = logger.clone();
            guard.fetch_root_movie(
                swf_url,
                Vec::new(),
                Box::new(move |header| {
                    root_loaded.store(true, std::sync::atomic::Ordering::Relaxed);
                    meta_logger.log_src(
                        LogLevel::Info,
                        "engine",
                        format!(
                            "root SWF header loaded: version={}, fps={}, frames={}",
                            header.version(),
                            header.frame_rate().to_f32(),
                            header.num_frames()
                        ),
                    );
                }),
            );
        }
    }

    Ok(player)
}

fn clamp_aspect_preserving(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(64);
    let w = w.max(1);
    let h = h.max(1);
    if w <= max_dim && h <= max_dim {
        return (w, h);
    }
    let scale = f64::from(max_dim) / f64::from(w.max(h));
    (
        ((f64::from(w) * scale).round() as u32).clamp(1, max_dim),
        ((f64::from(h) * scale).round() as u32).clamp(1, max_dim),
    )
}

/// Computes internal Flash stage pixel dimensions for any `ResolutionTarget`
/// (`Auto / 720P / 1080P / 1440P / 4K`), preserving presentation aspect ratio,
/// honoring runtime anti-stutter `drs_scale`, and clamping to GPU `max_texture_dim`.
pub(crate) fn compute_internal_stage_size(
    out_w: u32,
    out_h: u32,
    resolution_target: ResolutionTarget,
    resolved_auto_res: ResolutionTarget,
    preset: PerformancePreset,
    drs_scale: f32,
    max_texture_dim: u32,
) -> (u32, u32) {
    let out_w = out_w.max(1);
    let out_h = out_h.max(1);
    let max_dim = max_texture_dim.clamp(64, 4_096);
    let drs = drs_scale.clamp(0.65, 1.0);
    let aspect = f64::from(out_w) / f64::from(out_h);

    match resolution_target {
        ResolutionTarget::Auto => {
            // Cap native presentation height at the hardware-recommended ceiling
            // (e.g. 720p on legacy Intel/AMD iGPU, 1080p on mainstream iGPU,
            // 1440p on high iGPU/entry dGPU, 2160p on mid/flagship dGPU).
            let auto_cap_h = resolved_auto_res.target_height().unwrap_or(1_080);
            let mut h = out_h.min(auto_cap_h);
            if matches!(preset, PerformancePreset::Potato) && h > 760 {
                h = ((h as f32) * preset.recommended_render_scale()).round() as u32;
                h = h.max(560.min(out_h));
            }
            if drs < 0.999 && h > 560 {
                h = ((h as f32) * drs).round() as u32;
                h = h.max(560.min(out_h));
            }
            if h == out_h {
                clamp_aspect_preserving(out_w, out_h, max_dim)
            } else {
                let w = ((f64::from(h) * aspect).round() as u32).max(1);
                clamp_aspect_preserving(w, h, max_dim)
            }
        }
        ResolutionTarget::P720 => {
            // 720P mode caps internal height at 720px on large displays while leaving
            // small windows (<=720px tall) at native 1:1 pixels.
            let base_h = out_h.min(720);
            let h = if drs < 0.999 && base_h > 540 {
                (((base_h as f32) * drs).round() as u32).max(540.min(out_h))
            } else {
                base_h
            };
            if h == out_h {
                clamp_aspect_preserving(out_w, out_h, max_dim)
            } else {
                let w = ((f64::from(h) * aspect).round() as u32).max(1);
                clamp_aspect_preserving(w, h, max_dim)
            }
        }
        ResolutionTarget::P1080 | ResolutionTarget::P1440 | ResolutionTarget::P2160 => {
            // Explicit HD / 2K / 4K target: renders Flash vectors at the chosen target
            // resolution (native 1:1 on matching monitors, or crisp SSAA supersampling on
            // smaller windows!), still protected by `drs` when `auto_adapt` is enabled.
            let target_h = resolution_target.target_height().unwrap_or(1_080);
            let h = if drs < 0.999 {
                (((target_h as f32) * drs).round() as u32).max(720.min(target_h))
            } else {
                target_h
            };
            let w = ((f64::from(h) * aspect).round() as u32).max(1);
            clamp_aspect_preserving(w, h, max_dim)
        }
    }
}

/// Clamps MSAA stage quality automatically at 2K / 4K and on entry/mainstream iGPUs
/// so unified-RAM laptops never allocate 128–256 MB 4× MSAA 4K render targets.
pub(crate) fn effective_stage_quality(
    requested: StageQualityPref,
    gpu_tier: GpuTier,
    internal_h: u32,
) -> StageQualityPref {
    if internal_h >= 1_800 {
        // 4K (2160P): high pixel density naturally anti-aliases vectors.
        match gpu_tier {
            GpuTier::Software | GpuTier::EntryIgpu | GpuTier::MainstreamIgpu => {
                StageQualityPref::Low
            }
            GpuTier::HighIgpuOrEntryDgpu | GpuTier::MidHighDgpu => match requested {
                StageQualityPref::Low => StageQualityPref::Low,
                _ => StageQualityPref::Medium,
            },
            GpuTier::FlagshipDgpu => requested,
        }
    } else if internal_h >= 1_300 {
        // 2K (1440P)
        match gpu_tier {
            GpuTier::Software | GpuTier::EntryIgpu => StageQualityPref::Low,
            GpuTier::MainstreamIgpu => match requested {
                StageQualityPref::Low => StageQualityPref::Low,
                _ => StageQualityPref::Medium,
            },
            _ => requested,
        }
    } else {
        // 720P / 1080P
        match gpu_tier {
            GpuTier::Software | GpuTier::EntryIgpu => StageQualityPref::Low,
            _ => requested,
        }
    }
}

/// Computes maximum uploaded bitmap texture dimension balancing sharpness and RAM/VRAM.
pub(crate) fn effective_max_bitmap_dim(
    preset: PerformancePreset,
    effective_res: ResolutionTarget,
    gpu_tier: GpuTier,
) -> u32 {
    let is_igpu = gpu_tier.is_integrated_or_software();
    if matches!(preset, PerformancePreset::HeadlessGrind) {
        return 1_024;
    }
    if matches!(preset, PerformancePreset::Potato) && effective_res <= ResolutionTarget::P720 {
        return 1_024;
    }
    match effective_res {
        ResolutionTarget::P720 => 1_024,
        ResolutionTarget::P1080 => {
            if !is_igpu && matches!(preset, PerformancePreset::HighQuality) {
                4_096
            } else {
                2_048
            }
        }
        ResolutionTarget::P1440 | ResolutionTarget::P2160 => {
            if is_igpu {
                2_048
            } else {
                4_096
            }
        }
        ResolutionTarget::Auto => {
            if is_igpu {
                2_048
            } else {
                preset.recommended_max_bitmap_dim()
            }
        }
    }
}

fn parse_base_url(base_url: &str, swf_url: &str) -> anyhow::Result<Url> {
    if let Ok(url) = Url::parse(base_url) {
        return Ok(url);
    }
    if let Ok(url) = Url::parse(swf_url) {
        return Ok(url);
    }
    Url::parse(DEFAULT_BASE_URL).context("default base URL must be valid")
}

fn load_default_patch_manifest(cfg: &EngineLaunchConfig) -> PatchManifest {
    if let Some(parent) = cfg.save_dir.parent() {
        let candidate = parent.join("patches").join("manifest.json");
        if let Ok(manifest) = PatchManifest::load_or_empty(&candidate) {
            if !manifest.entries().is_empty() {
                return manifest;
            }
        }
    }
    PatchManifest::empty()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use ruffle_core::events::{MouseButton, PlayerEvent};

    use super::*;

    struct TempEngineDir(PathBuf);

    impl TempEngineDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aoqi_engine_ctrl_{tag}_{}_{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp engine dir");
            Self(path)
        }
    }

    impl Drop for TempEngineDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Generates a valid minimal uncompressed SWF (version 10, 960x560, 24 FPS, 1 frame).
    fn minimal_valid_swf_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        let header = ruffle_core::swf::Header {
            compression: ruffle_core::swf::Compression::None,
            version: 10,
            stage_size: ruffle_core::swf::Rectangle {
                x_min: ruffle_core::swf::Twips::ZERO,
                x_max: ruffle_core::swf::Twips::from_pixels(960.0),
                y_min: ruffle_core::swf::Twips::ZERO,
                y_max: ruffle_core::swf::Twips::from_pixels(560.0),
            },
            frame_rate: ruffle_core::swf::Fixed8::from_f32(24.0),
            num_frames: 1,
        };
        let tags = [ruffle_core::swf::Tag::ShowFrame];
        ruffle_core::swf::write_swf(&header, &tags, &mut out).expect("write minimal SWF");
        out
    }

    #[test]
    fn low_spec_state_presets_and_render_gate_behave_accurately() {
        let mut state = LowSpecState::from_performance(&PerformanceSettings::default());
        assert_eq!(state.preset, PerformancePreset::Balanced);
        assert_eq!(state.target_fps, 60);
        assert_eq!(state.quality, StageQualityPref::Medium);

        // Potato preset: 60 FPS compositor foreground, 1 FPS minimized.
        state.apply_preset(PerformancePreset::Potato);
        assert_eq!(state.target_fps, 60);
        assert_eq!(state.quality, StageQualityPref::Low);
        assert_eq!(state.effective_render_fps(false), 60);
        assert_eq!(state.effective_render_fps(true), 1);

        // Render gate pacing at 20 FPS (50 ms interval): 25ms skips, next 25ms renders.
        state.target_fps = 20;
        let mut accum = 0.0;
        assert!(!state.evaluate_render_gate(25.0, false, &mut accum));
        assert!(state.evaluate_render_gate(25.0, false, &mut accum));

        // The host and renderer each run a cadence gate. Carry sub-millisecond
        // jitter between early and late host ticks instead of skipping one.
        accum = 0.0;
        assert!(state.evaluate_render_gate(49.6, false, &mut accum));
        assert!(accum < 0.0);
        assert!(state.evaluate_render_gate(50.4, false, &mut accum));
        assert!(accum.abs() < 0.0001);

        // Background sleep at 1 FPS (1000 ms interval): 500ms skips, next 500ms renders.
        accum = 0.0;
        assert!(!state.evaluate_render_gate(500.0, true, &mut accum));
        assert!(state.evaluate_render_gate(500.0, true, &mut accum));

        // HeadlessGrind preset: 0 FPS both foreground and minimized.
        state.apply_preset(PerformancePreset::HeadlessGrind);
        assert!(state.headless_render_paused);
        assert_eq!(state.effective_render_fps(false), 0);
        assert_eq!(state.effective_render_fps(true), 0);
        assert!(!state.evaluate_render_gate(1000.0, false, &mut accum));

        // HighQuality preset: 60 FPS foreground, background sleep off.
        state.apply_preset(PerformancePreset::HighQuality);
        assert!(!state.background_sleep);
        assert_eq!(state.effective_render_fps(false), 60);
        assert_eq!(state.effective_render_fps(true), 60);
    }

    #[test]
    fn headless_probe_boots_local_file_swf_and_ticks_cleanly() {
        let dir = TempEngineDir::new("headless_file");
        let swf_path = dir.0.join("dummy.swf");
        std::fs::write(&swf_path, minimal_valid_swf_bytes()).unwrap();
        let swf_url = Url::from_file_path(&swf_path).unwrap().to_string();

        let cache = AssetCache::open(dir.0.join("cache"), 8 * 1024 * 1024).unwrap();
        let logger = Logger::in_memory();
        let bridge = AoqiHostBridge::new(cache.clone(), logger.clone());
        let tap = PacketTap::new();

        let cfg = EngineLaunchConfig {
            swf_url: swf_url.clone(),
            base_url: Url::from_directory_path(&dir.0).unwrap().to_string(),
            save_dir: dir.0.join("save"),
            cache_dir: dir.0.join("cache"),
            performance: PerformanceSettings {
                target_fps: 25,
                speed: 2,
                gc_interval_secs: 5,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut engine =
            AoqiFlashEngine::new_headless_probe(cfg, bridge, tap, cache, logger).unwrap();

        assert!(engine.is_playing());
        assert_eq!(engine.swf_url(), swf_url);
        assert!(engine.stage_texture_view().is_none());
        assert_eq!(engine.cursor(), MouseCursor::Arrow);

        // Tick a few frames until the local SWF finishes async loading and advances.
        let mut rendered_any = false;
        for _ in 0..10 {
            let report = engine.tick_and_render(50.0, false);
            assert!(report.avm_ticked);
            assert_eq!(report.effective_dt_ms, 100.0);
            if report.rendered {
                rendered_any = true;
            }
        }
        assert!(rendered_any, "headless probe should render when not paused");
        assert!(engine.last_download_error().is_none());

        // Test live controls: speed clamp, quality, headless pause, resize, audio, GC, events.
        engine.set_speed(99);
        assert_eq!(engine.low_spec_state().speed_multiplier, 10);
        engine.set_speed(0);
        assert_eq!(engine.low_spec_state().speed_multiplier, 1);

        engine.set_quality(StageQualityPref::Low);
        assert_eq!(engine.low_spec_state().quality, StageQualityPref::Low);

        engine.set_headless_render_paused(true);
        let paused_report = engine.tick_and_render(100.0, false);
        assert!(!paused_report.rendered);
        assert!(paused_report.skipped_render);

        engine.set_headless_render_paused(false);
        engine.set_background_sleep(true, 0);
        let minimized_report = engine.tick_and_render(200.0, true);
        assert!(!minimized_report.rendered);
        assert!(minimized_report.skipped_render);

        engine.resize_stage(1280, 720, 1.5);
        engine.set_muted(true);
        engine.set_volume(0.5);
        engine.set_muted(false);
        let _ = engine.handle_event(PlayerEvent::MouseDown {
            x: 100.0,
            y: 100.0,
            button: MouseButton::Left,
            index: Some(1),
        });

        let gc_before = engine.low_spec_state().gc_cycles;
        engine.trigger_gc();
        assert_eq!(engine.low_spec_state().gc_cycles, gc_before + 1);

        // Screenshot capture in headless mode returns an informative error instead of panicking.
        assert!(engine.capture_screenshot_png(None).is_err());

        // Cookie injection queues callASFromJS(QQLogin#...) and drains on next tick.
        engine.inject_cookies(
            &[LoginSessionCookie {
                name: "aq_qq_login_sid".to_owned(),
                value: "test_sid_123".to_owned(),
                domain: ".100bt.com".to_owned(),
                path: "/".to_owned(),
            }],
            false,
        );
        let cb_report = engine.tick_and_render(16.0, false);
        assert!(cb_report
            .invoked_callbacks
            .iter()
            .any(|name| name == "callASFromJS"));
    }

    #[test]
    fn headless_inline_swf_drains_ui_actions_and_reloads_cleanly() {
        let dir = TempEngineDir::new("headless_inline");
        let swf_path = dir.0.join("reload.swf");
        let swf_bytes = minimal_valid_swf_bytes();
        std::fs::write(&swf_path, &swf_bytes).unwrap();
        let swf_url = Url::from_file_path(&swf_path).unwrap().to_string();

        let cache = AssetCache::open(dir.0.join("cache"), 8 * 1024 * 1024).unwrap();
        let logger = Logger::in_memory();
        let bridge = AoqiHostBridge::new(cache.clone(), logger.clone());
        let tap = PacketTap::new();

        let cfg = EngineLaunchConfig {
            swf_url: swf_url.clone(),
            base_url: Url::from_directory_path(&dir.0).unwrap().to_string(),
            save_dir: dir.0.join("save"),
            cache_dir: dir.0.join("cache"),
            ..Default::default()
        };

        let mut engine = AoqiFlashEngine::new_headless_with_swf_bytes(
            cfg,
            &swf_bytes,
            bridge.clone(),
            tap,
            cache,
            logger,
        )
        .unwrap();

        // Queue a UI action via bridge and verify TickReport returns it without swallowing.
        bridge.call(
            "showWebLogin",
            &[HostValue::String("http://aoqi.100bt.com/login".to_owned())],
        );
        let report = engine.tick_and_render(40.0, false);
        assert_eq!(report.ui_actions.len(), 1);
        assert!(matches!(
            &report.ui_actions[0],
            HostAction::OpenWebLogin { kind, .. } if kind == "web"
        ));

        // A failed load must not inherit the previous movie's ready state, and
        // retrying with a valid local SWF must clear the previous load error.
        assert!(engine.root_movie_loaded());
        let invalid = dir.0.join("invalid.swf");
        std::fs::write(&invalid, b"not a Flash movie").unwrap();
        let invalid_url = Url::from_file_path(&invalid).unwrap().to_string();
        let mut load = |url| {
            engine.try_reload_movie(Some(url)).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !engine.root_movie_loaded() && engine.last_download_error().is_none() {
                assert!(std::time::Instant::now() < deadline, "root movie load timed out");
                assert!(engine.tick_and_render(50.0, false).avm_ticked);
                std::thread::sleep(Duration::from_millis(2));
            }
            (engine.root_movie_loaded(), engine.last_download_error().is_some())
        };
        assert_eq!(load(invalid_url), (false, true));
        assert_eq!(load(swf_url), (true, false));
        assert!(engine.last_download_error().is_none());
    }

    #[test]
    fn wgpu_engine_renders_stage_bumps_generation_on_resize_and_saves_png() {
        let dir = TempEngineDir::new("wgpu_engine");
        let swf_path = dir.0.join("stage.swf");
        std::fs::write(&swf_path, minimal_valid_swf_bytes()).unwrap();
        let swf_url = Url::from_file_path(&swf_path).unwrap().to_string();

        let (descriptors, _surface, _adapter, _backend) =
            crate::renderer::select_wgpu_descriptors(
                aoqi_protocol::GraphicsBackendPref::Software,
                true,
                None,
            )
            .expect("wgpu descriptors should initialize");

        let cache = AssetCache::open(dir.0.join("cache"), 8 * 1024 * 1024).unwrap();
        let logger = Logger::in_memory();
        let bridge = AoqiHostBridge::new(cache.clone(), logger.clone());
        let tap = PacketTap::new();

        let cfg = EngineLaunchConfig {
            swf_url,
            base_url: Url::from_directory_path(&dir.0).unwrap().to_string(),
            save_dir: dir.0.join("save"),
            cache_dir: dir.0.join("cache"),
            width: 320,
            height: 200,
            muted: true,
            ..Default::default()
        };

        let mut engine = AoqiFlashEngine::new_with_wgpu(
            cfg,
            descriptors,
            bridge,
            tap,
            cache,
            logger,
        )
        .unwrap();

        let (_view1, gen1) = engine
            .stage_texture_view()
            .expect("wgpu engine must expose stage texture view");
        assert!(gen1 >= 1);

        // Resize bumps stage texture generation counter for egui re-registration.
        engine.resize_stage(400, 240, 1.0);
        let (_view2, gen2) = engine.stage_texture_view().unwrap();
        assert_eq!(gen2, gen1 + 1);

        // Tick & render a frame, then capture PNG to disk.
        let mut rendered = false;
        for _ in 0..5 {
            if engine.tick_and_render(50.0, false).rendered {
                rendered = true;
            }
        }
        assert!(rendered);

        let shot_path = dir.0.join("shots").join("stage.png");
        let (w, h, png) = engine.capture_screenshot_png(Some(&shot_path)).unwrap();
        assert_eq!((w, h), (400, 240));
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(shot_path.is_file());
        assert_eq!(std::fs::read(&shot_path).unwrap(), png);
    }

    #[test]
    fn resolution_scaler_supports_720p_1080p_1440p_4k_and_msaa_safety_caps() {
        // 12:7 presentation on 1080p monitor (1852x1080)
        assert_eq!(
            compute_internal_stage_size(
                1852,
                1080,
                ResolutionTarget::P720,
                ResolutionTarget::P1080,
                PerformancePreset::Potato,
                1.0,
                4096,
            ),
            (1235, 720)
        );
        assert_eq!(
            compute_internal_stage_size(
                1852,
                1080,
                ResolutionTarget::P1080,
                ResolutionTarget::P1080,
                PerformancePreset::Balanced,
                1.0,
                4096,
            ),
            (1852, 1080)
        );
        assert_eq!(
            compute_internal_stage_size(
                1852,
                1080,
                ResolutionTarget::P1440,
                ResolutionTarget::P1080,
                PerformancePreset::HighQuality,
                1.0,
                4096,
            ),
            (2469, 1440)
        );
        assert_eq!(
            compute_internal_stage_size(
                1852,
                1080,
                ResolutionTarget::P2160,
                ResolutionTarget::P1080,
                PerformancePreset::HighQuality,
                1.0,
                4096,
            ),
            (3704, 2160)
        );

        // Auto mode on 4K screen caps AMD 610M/Iris Xe (resolved=1080P) to 1080P,
        // while letting RTX 5070 (resolved=4K) run full native 4K!
        assert_eq!(
            compute_internal_stage_size(
                3704,
                2160,
                ResolutionTarget::Auto,
                ResolutionTarget::P1080,
                PerformancePreset::Balanced,
                1.0,
                4096,
            ),
            (1852, 1080)
        );
        assert_eq!(
            compute_internal_stage_size(
                3704,
                2160,
                ResolutionTarget::Auto,
                ResolutionTarget::P2160,
                PerformancePreset::HighQuality,
                1.0,
                4096,
            ),
            (3704, 2160)
        );

        // 4K MSAA VRAM protection: iGPU -> Low (0x), MidHigh dGPU -> Medium (2x), Flagship -> High (4x)
        assert_eq!(
            effective_stage_quality(StageQualityPref::High, GpuTier::MainstreamIgpu, 2160),
            StageQualityPref::Low
        );
        assert_eq!(
            effective_stage_quality(StageQualityPref::High, GpuTier::MidHighDgpu, 2160),
            StageQualityPref::Medium
        );
        assert_eq!(
            effective_stage_quality(StageQualityPref::High, GpuTier::FlagshipDgpu, 2160),
            StageQualityPref::High
        );

        // Automation eco FPS cap throttles cleanly without erasing configured 120 FPS target.
        let mut st = LowSpecState::from_performance(&PerformanceSettings::default());
        st.target_fps = 120;
        assert_eq!(st.effective_render_fps(false), 120);
        st.automation_fps_cap = Some(15);
        assert_eq!(st.effective_render_fps(false), 15);
        st.automation_fps_cap = None;
        assert_eq!(st.effective_render_fps(false), 120);
    }
}
