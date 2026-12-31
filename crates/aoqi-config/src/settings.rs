//! Persistent application settings (`settings.toml`) with full MyPura 2.0.1
//! parity, low-spec presets, atomic persistence, and H5 fallback arguments.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use aoqi_protocol::{
    AccountProfileSummary, BagCodePreset, BattleMode, DailyPresetConfig, EngineBackendKind,
    FrameRateTarget, GraphicsBackendPref, ModelTransmogRule, PanelTab, PerformancePreset,
    QueueConfig, ResolutionTarget, StageQualityPref, StrategyConfig, ThemeKind,
};
use serde::{Deserialize, Serialize};

use crate::hardware::HardwareProfile;
use crate::legacy_ini;
use crate::mypura_import;
use crate::paths::{sanitize_account_id, RuntimePaths};

const MB: u64 = 1024 * 1024;

pub const DEFAULT_SWF_URL: &str = "http://aoqi.100bt.com/play/start~20260618.swf";
pub const DEFAULT_H5_URL: &str = "https://aoqi.100bt.com/h5/";
pub const DEFAULT_BASE_URL: &str = "http://aoqi.100bt.com/play/";
pub const DEFAULT_REFERER: &str = "http://aoqi.100bt.com/play/play.html";
pub const DEFAULT_CHROME_PATH: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
pub const DEFAULT_EDGE_PATH: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";

/// Detect a default Chromium-based browser path for the optional H5 fallback.
pub fn detect_default_browser_path() -> String {
    let candidates = [
        DEFAULT_CHROME_PATH,
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        DEFAULT_EDGE_PATH,
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    for candidate in candidates {
        if Path::new(candidate).exists() {
            return candidate.to_owned();
        }
    }
    DEFAULT_EDGE_PATH.to_owned()
}

/// Engine backend, URLs, viewport dimensions, and H5 fallback parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineSettings {
    pub backend: EngineBackendKind,
    pub swf_url: String,
    pub h5_url: String,
    pub base_url: String,
    pub referer: String,
    pub browser_path: String,
    pub width: u32,
    pub height: u32,
    pub h5_js_heap_mb: u32,
    pub h5_debug_port: u16,
    pub extra_args: String,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            backend: EngineBackendKind::RustFlash,
            swf_url: DEFAULT_SWF_URL.to_owned(),
            h5_url: DEFAULT_H5_URL.to_owned(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            referer: DEFAULT_REFERER.to_owned(),
            browser_path: detect_default_browser_path(),
            width: 960,
            height: 560,
            h5_js_heap_mb: 1_536,
            h5_debug_port: 9_333,
            extra_args: String::new(),
        }
    }
}

/// Performance tuning, hardware auto-tuning, resolution & frame-rate targets, and GPU options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceSettings {
    pub preset: PerformancePreset,
    pub hardware_auto_tuned: bool,
    pub graphics_backend: GraphicsBackendPref,
    pub quality: StageQualityPref,
    /// Target display/internal resolution tier (`Auto` / `720P` / `1080P` / `1440P` / `4K`).
    pub resolution: ResolutionTarget,
    /// Target presentation FPS tier (`Auto` / `30` / `60` / `90` / `120`).
    pub fps_target: FrameRateTarget,
    /// Effective numeric target FPS (0 = paused/headless, 10..=120).
    pub target_fps: u32,
    pub speed: u8,
    pub slim_effects: bool,
    /// Runtime dynamic resolution & load protection when frames approach budget.
    pub auto_adapt: bool,
    /// Automatically lowers background/low-spec render overhead while Daily/Queue automation runs.
    pub automation_eco_throttle: bool,
    pub background_sleep: bool,
    pub background_fps: u32,
    pub headless_grind_0fps: bool,
    pub low_power_gpu: bool,
    pub gc_interval_secs: u64,
}

impl Default for PerformanceSettings {
    fn default() -> Self {
        let preset = PerformancePreset::Balanced;
        Self {
            preset,
            hardware_auto_tuned: false,
            graphics_backend: GraphicsBackendPref::Auto,
            quality: preset.recommended_quality(),
            resolution: ResolutionTarget::Auto,
            fps_target: FrameRateTarget::Auto,
            target_fps: preset.recommended_fps(),
            speed: 1,
            slim_effects: preset.recommended_slim_effects(),
            auto_adapt: true,
            automation_eco_throttle: true,
            background_sleep: true,
            background_fps: 5,
            headless_grind_0fps: false,
            low_power_gpu: preset.recommended_low_power_gpu(),
            gc_interval_secs: 45,
        }
    }
}

/// Gameplay and window behavior settings with full MyPura 2.0.1 parity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    pub battle_mode: BattleMode,
    pub auto_recovery: bool,
    pub restore: bool,
    pub auto_elite: bool,
    pub sync_evolved_packages: bool,
    pub rare_reminder: bool,
    pub rare_beast_keywords: String,
    pub window_scale: u32,
    pub topmost: bool,
    pub confirm_close: bool,
    pub model_battle: bool,
    pub model_bag: bool,
    pub backpack_hd: bool,
    /// A separate, opt-in file. Imported launcher card artwork never enables this.
    pub battle_scene_path: String,
    pub ranking: i32,
    pub card_surface: i32,
    pub user_skin: i32,
    pub show_queue_card: bool,
    pub poster_path: String,
    pub background_path: String,
    pub full_battle_effects: bool,
    pub wheel_adjust_controls: bool,
    pub function_window_scale: u32,
    pub model_rules: Vec<ModelTransmogRule>,
    pub bag_transmog_rules: Vec<ModelTransmogRule>,
    /// Explicit per-category source/target choices. Zero disables replacement.
    pub local_visual_pairs: [[u32; 2]; 3],
    /// 同步改模通灵兽
    pub sync_transmog_spirit: bool,
    /// 本地保存的背包码方案列表
    pub bag_presets: Vec<BagCodePreset>,
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            battle_mode: BattleMode::Simplified,
            auto_recovery: false,
            restore: false,
            auto_elite: false,
            sync_evolved_packages: true,
            rare_reminder: true,
            rare_beast_keywords: String::new(),
            window_scale: 100,
            topmost: false,
            confirm_close: true,
            model_battle: false,
            model_bag: false,
            backpack_hd: false,
            battle_scene_path: String::new(),
            ranking: 0,
            card_surface: 0,
            user_skin: 0,
            show_queue_card: false,
            poster_path: String::new(),
            background_path: String::new(),
            full_battle_effects: false,
            wheel_adjust_controls: true,
            function_window_scale: 100,
            model_rules: Vec::new(),
            bag_transmog_rules: Vec::new(),
            local_visual_pairs: [[0; 2]; 3],
            sync_transmog_spirit: false,
            bag_presets: Vec::new(),
        }
    }
}

/// Theme, audio, sidebar, capture, and desktop pet presentation settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaySettings {
    pub theme: ThemeKind,
    pub muted: bool,
    pub volume: f32,
    pub enhance: bool,
    pub frame_interp: i32,
    pub panel_tab: PanelTab,
    pub sidebar_collapsed: bool,
    pub hide_launcher_windows_on_capture: bool,
    pub pet_enabled: bool,
    pub pet_scale_percent: u32,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            theme: ThemeKind::ObsidianDark,
            muted: false,
            volume: 0.8,
            enhance: true,
            frame_interp: 0,
            panel_tab: PanelTab::Dashboard,
            sidebar_collapsed: true,
            hide_launcher_windows_on_capture: false,
            pet_enabled: false,
            pet_scale_percent: 100,
        }
    }
}

/// Memory supervisor thresholds, trimming cadence, and restart circuit-breaker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySettings {
    pub poll_ms: u64,
    pub soft_limit_mb: u64,
    pub hard_limit_mb: u64,
    pub job_headroom_mb: u64,
    pub enable_job_limit: bool,
    pub sustain_samples: u32,
    pub grace_ms: u64,
    pub trim_interval_ms: u64,
    pub trim_on_soft: bool,
    pub auto_restart: bool,
    pub restart_cooldown_ms: u64,
    pub max_restarts: u32,
    pub restart_window_ms: u64,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            poll_ms: 1_500,
            soft_limit_mb: 1_024,
            hard_limit_mb: 1_792,
            job_headroom_mb: 512,
            enable_job_limit: true,
            sustain_samples: 3,
            grace_ms: 20_000,
            trim_interval_ms: 30_000,
            trim_on_soft: true,
            auto_restart: true,
            restart_cooldown_ms: 3_000,
            max_restarts: 5,
            restart_window_ms: 600_000,
        }
    }
}

fn default_account_summary(preset: PerformancePreset) -> AccountProfileSummary {
    AccountProfileSummary {
        id: "default".to_owned(),
        display_name: "默认账号".to_owned(),
        notes: String::new(),
        has_saved_session: false,
        last_used_ms: 0,
        preferred_preset: preset,
    }
}

/// Root configuration document stored in `settings.toml`.
///
/// Top-level scalar keys precede table sections so generated TOML remains
/// strictly valid and clean to edit by hand.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub active_account_id: String,
    pub cache_max_mb: u64,
    pub log_max_mb: u64,
    pub memory_csv: bool,

    pub engine: EngineSettings,
    pub performance: PerformanceSettings,
    pub game: GameSettings,
    pub display: DisplaySettings,
    pub memory: MemorySettings,
    pub daily_preset: DailyPresetConfig,
    pub queue: QueueConfig,
    pub strategy: StrategyConfig,
    pub accounts: Vec<AccountProfileSummary>,

    #[serde(skip)]
    pub warnings: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        let performance = PerformanceSettings::default();
        Self {
            active_account_id: "default".to_owned(),
            cache_max_mb: 512,
            log_max_mb: 8,
            memory_csv: true,
            engine: EngineSettings::default(),
            performance,
            game: GameSettings::default(),
            display: DisplaySettings::default(),
            memory: MemorySettings::default(),
            daily_preset: DailyPresetConfig::default(),
            queue: QueueConfig::default(),
            strategy: StrategyConfig::default(),
            accounts: vec![default_account_summary(PerformancePreset::Balanced)],
            warnings: Vec::new(),
        }
    }
}

impl AppSettings {
    /// Apply one of the four hardware-adaptive performance presets.
    pub fn apply_preset(&mut self, preset: PerformancePreset) {
        self.performance.preset = preset;
        self.performance.quality = preset.recommended_quality();
        self.performance.target_fps = if matches!(preset, PerformancePreset::HeadlessGrind) {
            0
        } else {
            self.performance
                .fps_target
                .as_fps()
                .unwrap_or_else(|| preset.recommended_fps())
        };
        self.performance.slim_effects = preset.recommended_slim_effects();
        self.performance.low_power_gpu = preset.recommended_low_power_gpu();

        match preset {
            PerformancePreset::Potato => {
                self.performance.background_sleep = true;
                self.performance.background_fps = 1;
                self.performance.headless_grind_0fps = false;
                self.performance.gc_interval_secs = 25;
                self.performance.auto_adapt = true;
                self.display.enhance = true;
                self.display.frame_interp = 0;
                self.game.full_battle_effects = false;
                self.memory.soft_limit_mb = 2_560;
                self.memory.hard_limit_mb = 4_608;
                self.memory.trim_interval_ms = 25_000;
                self.memory.trim_on_soft = true;
            }
            PerformancePreset::Balanced => {
                self.performance.background_sleep = true;
                self.performance.background_fps = 5;
                self.performance.headless_grind_0fps = false;
                self.performance.gc_interval_secs = 45;
                self.performance.auto_adapt = true;
                self.display.enhance = true;
                self.display.frame_interp = 0;
                self.game.full_battle_effects = false;
                self.memory.soft_limit_mb = 3_584;
                self.memory.hard_limit_mb = 6_144;
                self.memory.trim_interval_ms = 35_000;
                self.memory.trim_on_soft = true;
            }
            PerformancePreset::HighQuality => {
                self.performance.background_sleep = false;
                self.performance.background_fps = 15;
                self.performance.headless_grind_0fps = false;
                self.performance.gc_interval_secs = 60;
                self.display.enhance = true;
                self.display.frame_interp = if self.performance.target_fps >= 90 { 1 } else { 0 };
                self.game.full_battle_effects = true;
                self.memory.soft_limit_mb = 4_608;
                self.memory.hard_limit_mb = 7_680;
                self.memory.trim_interval_ms = 45_000;
                self.memory.trim_on_soft = true;
            }
            PerformancePreset::HeadlessGrind => {
                self.performance.background_sleep = true;
                self.performance.background_fps = 0;
                self.performance.headless_grind_0fps = true;
                self.performance.gc_interval_secs = 20;
                self.game.full_battle_effects = false;
                self.memory.soft_limit_mb = 1_536;
                self.memory.hard_limit_mb = 3_072;
                self.memory.trim_interval_ms = 20_000;
                self.memory.trim_on_soft = true;
            }
        }

        self.normalize();
    }

    /// Auto-tune performance settings (preset, resolution, FPS, quality, interp)
    /// from a detected [`HardwareProfile`] (CPU/RAM + live Intel/AMD/NVIDIA GPU + monitor).
    pub fn apply_hardware_profile(&mut self, hw: &HardwareProfile) {
        self.performance.resolution = ResolutionTarget::Auto;
        self.performance.fps_target = FrameRateTarget::Auto;
        self.apply_preset(hw.recommended_preset);
        self.performance.quality = hw.recommended_quality;
        self.performance.target_fps = hw.resolve_fps(FrameRateTarget::Auto, hw.recommended_preset);
        self.performance.auto_adapt = true;
        self.performance.automation_eco_throttle = true;
        self.display.frame_interp = hw.recommended_frame_interp;
        // Never force LowPower if the detected adapter is already a high/mid discrete GPU.
        if let Some(ref gpu) = hw.gpu {
            self.performance.low_power_gpu = gpu.tier.is_integrated_or_software();
        }
        self.performance.hardware_auto_tuned = true;
        if let Some(acc) = self
            .accounts
            .iter_mut()
            .find(|a| a.id == self.active_account_id)
        {
            acc.preferred_preset = hw.recommended_preset;
        }
        self.normalize();
    }

    /// Clamp out-of-range fields and repair invariants (limits, URLs, accounts).
    pub fn normalize(&mut self) {
        self.engine.width = self.engine.width.clamp(320, 7_680);
        self.engine.height = self.engine.height.clamp(240, 4_320);
        self.engine.h5_js_heap_mb = self.engine.h5_js_heap_mb.clamp(256, 8_192);
        self.engine.h5_debug_port = self.engine.h5_debug_port.clamp(1_024, 65_535);

        if self.engine.swf_url.trim().is_empty() {
            self.warnings.push("swf_url 为空，已恢复默认地址".to_owned());
            self.engine.swf_url = DEFAULT_SWF_URL.to_owned();
        }
        if self.engine.h5_url.trim().is_empty() {
            self.warnings.push("h5_url 为空，已恢复默认地址".to_owned());
            self.engine.h5_url = DEFAULT_H5_URL.to_owned();
        }
        if self.engine.base_url.trim().is_empty() {
            self.engine.base_url = DEFAULT_BASE_URL.to_owned();
        }
        if self.engine.referer.trim().is_empty() {
            self.engine.referer = DEFAULT_REFERER.to_owned();
        }

        self.performance.speed = self.performance.speed.clamp(1, 10);
        self.performance.target_fps = self.performance.target_fps.clamp(0, 120);
        self.performance.background_fps = self.performance.background_fps.clamp(0, 60);
        self.performance.gc_interval_secs = self.performance.gc_interval_secs.clamp(5, 3_600);

        self.game.window_scale = self.game.window_scale.clamp(50, 300);
        self.game.function_window_scale = self.game.function_window_scale.clamp(50, 300);

        self.display.volume = if self.display.volume.is_finite() {
            self.display.volume.clamp(0.0, 1.0)
        } else {
            0.8
        };
        self.display.frame_interp = self.display.frame_interp.clamp(0, 2);
        self.display.pet_scale_percent = self.display.pet_scale_percent.clamp(25, 300);

        self.memory.poll_ms = self.memory.poll_ms.clamp(250, 60_000);
        self.memory.soft_limit_mb = self.memory.soft_limit_mb.clamp(128, 1_048_576);
        self.memory.hard_limit_mb = self.memory.hard_limit_mb.clamp(256, 1_048_576);
        self.memory.job_headroom_mb = self.memory.job_headroom_mb.clamp(64, 65_536);
        self.memory.sustain_samples = self.memory.sustain_samples.clamp(1, 60);
        self.memory.grace_ms = self.memory.grace_ms.clamp(0, 3_600_000);
        self.memory.trim_interval_ms = self.memory.trim_interval_ms.clamp(1_000, 3_600_000);
        self.memory.restart_cooldown_ms = self.memory.restart_cooldown_ms.clamp(0, 600_000);
        self.memory.max_restarts = self.memory.max_restarts.clamp(0, 1_000);
        self.memory.restart_window_ms = self.memory.restart_window_ms.clamp(1_000, 86_400_000);

        if self.memory.hard_limit_mb <= self.memory.soft_limit_mb {
            let fixed = self.memory.soft_limit_mb.saturating_add(256);
            self.warnings.push(format!(
                "hard_limit_mb 必须大于 soft_limit_mb，已调整为 {fixed}"
            ));
            self.memory.hard_limit_mb = fixed;
        }

        self.cache_max_mb = self.cache_max_mb.clamp(32, 32_768);
        self.log_max_mb = self.log_max_mb.clamp(1, 512);

        // Deduplicate daily preset items while keeping user order.
        let mut seen_daily = HashSet::new();
        self.daily_preset.items.retain(|item| seen_daily.insert(*item));

        // Sanitize & deduplicate accounts and guarantee that "default" exists.
        let mut seen_accounts = HashSet::new();
        let mut normalized_accounts = Vec::with_capacity(self.accounts.len().max(1));
        for mut acc in self.accounts.drain(..) {
            acc.id = sanitize_account_id(&acc.id);
            if acc.display_name.trim().is_empty() {
                acc.display_name = if acc.id == "default" {
                    "默认账号".to_owned()
                } else {
                    acc.id.clone()
                };
            }
            if seen_accounts.insert(acc.id.clone()) {
                normalized_accounts.push(acc);
            }
        }
        if !seen_accounts.contains("default") {
            normalized_accounts.insert(0, default_account_summary(self.performance.preset));
        }
        self.accounts = normalized_accounts;

        let active = sanitize_account_id(&self.active_account_id);
        if self.accounts.iter().any(|a| a.id == active) {
            self.active_account_id = active;
        } else {
            self.active_account_id = "default".to_owned();
        }
    }

    /// Soft memory warning/trim threshold in bytes.
    pub fn soft_bytes(&self) -> u64 {
        self.memory.soft_limit_mb.saturating_mul(MB)
    }

    /// Hard memory restart threshold in bytes.
    pub fn hard_bytes(&self) -> u64 {
        self.memory.hard_limit_mb.saturating_mul(MB)
    }

    /// OS Job Object memory ceiling in bytes, or `None` when disabled.
    pub fn job_limit_bytes(&self) -> Option<u64> {
        if self.memory.enable_job_limit {
            Some(
                self.memory
                    .hard_limit_mb
                    .saturating_add(self.memory.job_headroom_mb)
                    .saturating_mul(MB),
            )
        } else {
            None
        }
    }

    /// Load `settings.toml` from `paths.settings_file`, or create it on first run.
    ///
    /// When `settings.toml` does not exist:
    /// 1. Detects the host [`HardwareProfile`] and applies its recommended preset.
    /// 2. If a legacy `config.ini` exists at `paths.legacy_ini_file`, imports it
    ///    on top of the hardware-tuned defaults.
    /// 3. Normalizes and atomically writes `settings.toml`.
    ///
    /// Returns `(settings, created)`.
    pub fn load_or_create(paths: &RuntimePaths) -> io::Result<(Self, bool)> {
        if paths.settings_file.exists() {
            let text = fs::read_to_string(&paths.settings_file)?;
            let cleaned = text.trim_start_matches('\u{feff}');
            let mut settings: Self = toml::from_str(cleaned)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("settings.toml 解析失败: {e}")))?;
            settings.normalize();
            return Ok((settings, false));
        }

        let mut settings = Self::default();
        let hw = HardwareProfile::detect();
        settings.apply_hardware_profile(&hw);

        if paths.legacy_ini_file.exists() {
            let ini_text = fs::read_to_string(&paths.legacy_ini_file)?;
            settings.import_legacy_ini(&ini_text);
        }

        settings.normalize();
        settings.save(&paths.settings_file)?;
        Ok((settings, true))
    }

    /// Atomically serialize and save `settings.toml` via a sibling `.tmp` file
    /// followed by rename.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let body = toml::to_string_pretty(self).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("settings.toml 序列化失败: {e}"),
            )
        })?;
        let full = format!("# 奥奇传说纯 Rust 套件配置文件 (UTF-8)\n{body}");

        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);

        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(full.as_bytes())?;
            file.sync_all()?;
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }

    /// Import fields from a legacy v1 `config.ini` text document.
    pub fn import_legacy_ini(&mut self, text: &str) {
        legacy_ini::import_legacy_ini(self, text);
    }

    /// Import non-secret gameplay/display/daily/queue/strategy keys from a
    /// MyPura 2.0.1 `settings.json` document.
    pub fn import_mypura_json(&mut self, json_text: &str) -> Result<usize, String> {
        mypura_import::import_mypura_json(self, json_text)
    }

    /// Build command-line arguments for launching the isolated Chromium/Edge
    /// H5 fallback client.
    pub fn h5_browser_args(&self, paths: &RuntimePaths) -> Vec<String> {
        let e = &self.engine;
        let url = if (e.h5_url.starts_with("http://") || e.h5_url.starts_with("https://"))
            && !e.h5_url.to_ascii_lowercase().contains(".swf")
        {
            e.h5_url.as_str()
        } else {
            DEFAULT_H5_URL
        };
        let profile = paths.h5_profile_dir();
        let mut args = vec![
            format!("--app={url}"),
            format!("--user-data-dir={}", profile.display()),
            format!("--window-size={},{}", e.width.max(960), e.height.max(640)),
            "--no-first-run".to_owned(),
            "--no-default-browser-check".to_owned(),
            "--disable-background-mode".to_owned(),
            "--disable-background-timer-throttling".to_owned(),
            "--disable-renderer-backgrounding".to_owned(),
            "--disable-backgrounding-occluded-windows".to_owned(),
            "--disable-features=CalculateNativeWinOcclusion".to_owned(),
            "--disable-extensions".to_owned(),
            "--disable-sync".to_owned(),
            "--disable-default-apps".to_owned(),
            "--no-service-autorun".to_owned(),
            "--autoplay-policy=no-user-gesture-required".to_owned(),
            format!("--js-flags=--max-old-space-size={}", e.h5_js_heap_mb),
            format!("--remote-debugging-port={}", e.h5_debug_port),
            "--remote-allow-origins=*".to_owned(),
        ];
        args.extend(split_args(&e.extra_args));
        args
    }

    /// Split a shell-like `extra_args` string into discrete arguments,
    /// supporting single/double quotes and `\"`/`\\` escapes inside double quotes.
    pub fn split_args(s: &str) -> Vec<String> {
        split_args(s)
    }
}

/// Windows-friendly command-line argument splitter for `extra_args`.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(&next) = chars.peek() {
                    if next == '"' || next == '\\' {
                        if let Some(escaped) = chars.next() {
                            cur.push(escaped);
                        }
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else {
                cur.push(c);
            }
            has = true;
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            has = true;
        } else if c.is_whitespace() {
            if has {
                out.push(std::mem::take(&mut cur));
                has = false;
            }
        } else {
            cur.push(c);
            has = true;
        }
    }

    if has {
        out.push(cur);
    }
    out
}
