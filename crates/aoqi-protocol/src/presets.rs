use serde::{Deserialize, Serialize};

/// Four hardware-adaptive performance profiles designed so even very low-spec
/// PCs (4 GB RAM, legacy Intel HD iGPU, dual-core laptops) stay silky smooth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerformancePreset {
    /// Extreme low-spec ("土豆机省电"): Low 0x MSAA, 20 FPS, slim effects,
    /// background auto-sleep, low-power adapter preference.
    Potato,
    /// Balanced ultrabook ("轻薄本流畅"): Medium 2x MSAA, 25 FPS, slim effects,
    /// background throttle.
    Balanced,
    /// High fidelity ("标准高清"): High 4x MSAA, 30-60 FPS, full effects.
    HighQuality,
    /// Zero-GPU grind ("熄屏挂机"): Skips GPU stage rendering (0 FPS) while
    /// keeping AVM2/sockets/automation active at full speed.
    HeadlessGrind,
}

impl Default for PerformancePreset {
    fn default() -> Self {
        Self::Balanced
    }
}

impl PerformancePreset {
    pub const ALL: [Self; 4] = [
        Self::Potato,
        Self::Balanced,
        Self::HighQuality,
        Self::HeadlessGrind,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Potato => "土豆机省电",
            Self::Balanced => "轻薄本流畅",
            Self::HighQuality => "高清画质",
            Self::HeadlessGrind => "熄屏挂机",
        }
    }

    pub fn description_zh(self) -> &'static str {
        match self {
            Self::Potato => "1080P60 丝滑流畅 · 0x 抗锯齿 · 2048px 清晰纹理 + 双三次 CAS 锐化 · 低功耗核显",
            Self::Balanced => "1080P60 1:1 原生像素 · 2x 抗锯齿 · 2048px 纹理 · CAS 超清锐化 · 后台降帧",
            Self::HighQuality => "1080P/2K/4K 1:1 原生超清 · 4x 抗锯齿 · 4096px 完整纹理 · CAS 锐化 + 完整特效",
            Self::HeadlessGrind => "0 FPS 跳过游戏画面渲染 · 0% GPU 占用 · Win11 能效模式全速挂机",
        }
    }

    pub fn recommended_fps(self) -> u32 {
        match self {
            Self::Potato => 60,
            Self::Balanced => 60,
            Self::HighQuality => 60,
            Self::HeadlessGrind => 0,
        }
    }

    /// Maximum GPU bitmap texture side length (in pixels) for low-spec VRAM & RAM control.
    pub fn recommended_max_bitmap_dim(self) -> u32 {
        match self {
            Self::Potato => 1024,
            Self::Balanced => 2048,
            Self::HighQuality => 4096,
            Self::HeadlessGrind => 1024,
        }
    }

    /// Internal Flash stage render scale factor relative to the presented viewport.
    /// - `Potato`: 0.75x internal at 1080p+ (and 1.0x native below 1280px) + fast CAS sharpening for locked 60 FPS on 2-CU iGPUs.
    /// - `Balanced` / `HighQuality`: 1.0x true native physical pixels (1080p / 2K / 4K).
    pub fn recommended_render_scale(self) -> f32 {
        match self {
            Self::Potato => 0.75,
            Self::Balanced => 1.0,
            Self::HighQuality => 1.0,
            Self::HeadlessGrind => 0.50,
        }
    }

    pub fn recommended_quality(self) -> StageQualityPref {
        match self {
            Self::Potato | Self::HeadlessGrind => StageQualityPref::Low,
            Self::Balanced => StageQualityPref::Medium,
            Self::HighQuality => StageQualityPref::High,
        }
    }

    pub fn recommended_slim_effects(self) -> bool {
        !matches!(self, Self::HighQuality)
    }

    pub fn recommended_low_power_gpu(self) -> bool {
        matches!(self, Self::Potato | Self::Balanced | Self::HeadlessGrind)
    }
}

/// Target internal/display resolution tier (`Auto` / `720P` / `1080P` / `1440P` / `4K`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionTarget {
    /// Automatically chooses 720P / 1080P / 2K / 4K based on GPU tier and monitor.
    #[default]
    Auto,
    /// 720P HD (`1234×720` at Aoqi's 12:7 aspect) — ideal for entry Intel/AMD iGPUs & laptops.
    P720,
    /// 1080P Full HD (`1852×1080` at 12:7) — crisp sweet spot for mainstream iGPUs & dGPUs.
    P1080,
    /// 1440P QHD / 2K (`2468×1440` at 12:7) — razor-sharp vectors for high-end iGPUs & dGPUs.
    P1440,
    /// 2160P UHD / 4K (`3703×2160` at 12:7) — ultra-crisp 4K vectors for mid/high dGPUs.
    P2160,
}

impl ResolutionTarget {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::P720,
        Self::P1080,
        Self::P1440,
        Self::P2160,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Auto => "自动适配",
            Self::P720 => "720P 流畅",
            Self::P1080 => "1080P 高清",
            Self::P1440 => "1440P 2K超清",
            Self::P2160 => "4K 极致超清",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::P720 => "720P",
            Self::P1080 => "1080P",
            Self::P1440 => "2K",
            Self::P2160 => "4K",
        }
    }

    /// Target vertical pixel height, or `None` when [`Self::Auto`].
    pub fn target_height(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::P720 => Some(720),
            Self::P1080 => Some(1_080),
            Self::P1440 => Some(1_440),
            Self::P2160 => Some(2_160),
        }
    }

    /// Canonical Aoqi `960:560` (`12:7`) Flash stage pixel dimensions for this tier.
    pub fn stage_dimensions_12_7(self) -> Option<(u32, u32)> {
        let h = self.target_height()?;
        let w = ((f64::from(h) * 960.0 / 560.0).round() as u32).max(64);
        Some((w, h))
    }

    /// Recommended maximum uploaded bitmap side length for VRAM efficiency.
    pub fn recommended_max_bitmap_dim(self, is_igpu: bool) -> u32 {
        match self {
            Self::P720 => 1_024,
            Self::P1080 => {
                if is_igpu {
                    2_048
                } else {
                    2_048
                }
            }
            Self::P1440 | Self::P2160 => {
                if is_igpu {
                    2_048
                } else {
                    4_096
                }
            }
            Self::Auto => {
                if is_igpu {
                    2_048
                } else {
                    4_096
                }
            }
        }
    }

    pub fn from_cli_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "0" => Some(Self::Auto),
            "720" | "720p" | "hd" => Some(Self::P720),
            "1080" | "1080p" | "fhd" => Some(Self::P1080),
            "1440" | "1440p" | "2k" | "qhd" => Some(Self::P1440),
            "2160" | "2160p" | "4k" | "uhd" => Some(Self::P2160),
            _ => None,
        }
    }
}

/// Target presentation frame rate (`Auto` / `30` / `60` / `90` / `120` FPS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrameRateTarget {
    /// Automatically matches GPU capability and monitor refresh rate.
    #[default]
    Auto,
    /// 30 FPS — ultra-low power / legacy Intel & AMD iGPU smooth floor.
    Fps30,
    /// 60 FPS — silky standard gameplay across laptops and desktops.
    Fps60,
    /// 90 FPS — high-refresh smooth motion for 90Hz+ displays / fast battle speedup.
    Fps90,
    /// 120 FPS — flagship ultra-fluid rendering for 120Hz–240Hz displays & dGPUs.
    Fps120,
}

impl FrameRateTarget {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Fps30,
        Self::Fps60,
        Self::Fps90,
        Self::Fps120,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Auto => "自动帧率",
            Self::Fps30 => "30 帧 (省电)",
            Self::Fps60 => "60 帧 (流畅)",
            Self::Fps90 => "90 帧 (高刷)",
            Self::Fps120 => "120 帧 (极速)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Fps30 => "30",
            Self::Fps60 => "60",
            Self::Fps90 => "90",
            Self::Fps120 => "120",
        }
    }

    pub fn as_fps(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Fps30 => Some(30),
            Self::Fps60 => Some(60),
            Self::Fps90 => Some(90),
            Self::Fps120 => Some(120),
        }
    }

    pub fn from_fps_nearest(fps: u32) -> Self {
        if fps == 0 {
            Self::Auto
        } else if fps <= 45 {
            Self::Fps30
        } else if fps <= 75 {
            Self::Fps60
        } else if fps <= 105 {
            Self::Fps90
        } else {
            Self::Fps120
        }
    }

    pub fn from_cli_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "0" => Some(Self::Auto),
            "30" | "30fps" => Some(Self::Fps30),
            "60" | "60fps" => Some(Self::Fps60),
            "90" | "90fps" => Some(Self::Fps90),
            "120" | "120fps" => Some(Self::Fps120),
            _ => None,
        }
    }
}

/// GPU hardware vendor identified from PCI vendor ID / adapter name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Software,
    #[default]
    Other,
}

impl GpuVendor {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA",
            Self::Amd => "AMD",
            Self::Intel => "Intel",
            Self::Software => "软件渲染",
            Self::Other => "通用显卡",
        }
    }
}

/// Physical GPU architecture class reported by `wgpu::DeviceType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GpuClass {
    Discrete,
    #[default]
    Integrated,
    Virtual,
    Cpu,
}

impl GpuClass {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Discrete => "独显",
            Self::Integrated => "核显",
            Self::Virtual => "虚拟显卡",
            Self::Cpu => "CPU 渲染",
        }
    }

    pub fn uses_unified_memory(self) -> bool {
        !matches!(self, Self::Discrete)
    }
}

/// Performance tier across Intel/AMD iGPUs, entry/mid/flagship dGPUs, and software fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GpuTier {
    /// Microsoft Basic Render Driver / llvmpipe / SwiftShader CPU fallback.
    Software,
    /// Legacy or ultra-low-power iGPU (Intel HD/UHD 600–630/710, AMD Vega 2–3/R2–R7).
    EntryIgpu,
    /// Mainstream laptop/desktop iGPU (Intel UHD 730–770/Iris Xe, AMD 610M/660M/740M/Vega 6–8).
    #[default]
    MainstreamIgpu,
    /// High-end iGPU or entry dGPU (AMD 680M/780M/890M, Intel Arc iGPU/A380, GTX 1050–1660, RTX 2050–3050).
    HighIgpuOrEntryDgpu,
    /// Mid-to-high dGPU (RTX 3060–4070/5060–5070, RX 6600–7800 XT/9060–9070, Arc A750–B580).
    MidHighDgpu,
    /// Flagship dGPU (RTX 3080–3090/4070 Ti–4090/5070 Ti–5090, RX 6800 XT–7900/9070 XT).
    FlagshipDgpu,
}

impl GpuTier {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Software => "软件兜底",
            Self::EntryIgpu => "入门核显",
            Self::MainstreamIgpu => "主流核显",
            Self::HighIgpuOrEntryDgpu => "高性能核显/入门独显",
            Self::MidHighDgpu => "中高配独显",
            Self::FlagshipDgpu => "旗舰独显",
        }
    }

    pub fn is_low_spec_tier(self) -> bool {
        matches!(self, Self::Software | Self::EntryIgpu)
    }

    pub fn is_integrated_or_software(self) -> bool {
        matches!(self, Self::Software | Self::EntryIgpu | Self::MainstreamIgpu)
    }
}

/// Detected live GPU metadata shared between `aoqi-engine`, `aoqi-config`, and `aoqi-ui`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GpuInfoSummary {
    pub vendor: GpuVendor,
    pub class: GpuClass,
    pub tier: GpuTier,
    pub vendor_id: u32,
    pub name: String,
    pub backend: String,
}

/// Detected primary monitor resolution and refresh rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySpec {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

impl Default for DisplaySpec {
    fn default() -> Self {
        Self {
            width: 1_920,
            height: 1_080,
            refresh_hz: 60,
        }
    }
}

impl DisplaySpec {
    /// Highest standard resolution tier that fits the monitor natively.
    pub fn native_resolution_tier(self) -> ResolutionTarget {
        if self.height <= 800 {
            ResolutionTarget::P720
        } else if self.height <= 1_200 {
            ResolutionTarget::P1080
        } else if self.height <= 1_650 {
            ResolutionTarget::P1440
        } else {
            ResolutionTarget::P2160
        }
    }

    /// Highest standard FPS target supported by the monitor's refresh rate.
    pub fn native_fps_tier(self) -> FrameRateTarget {
        if self.refresh_hz < 50 {
            FrameRateTarget::Fps30
        } else if self.refresh_hz < 80 {
            FrameRateTarget::Fps60
        } else if self.refresh_hz < 110 {
            FrameRateTarget::Fps90
        } else {
            FrameRateTarget::Fps120
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GraphicsBackendPref {
    #[default]
    Auto,
    Dx12,
    Vulkan,
    OpenGl,
    Software,
}

impl GraphicsBackendPref {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Dx12,
        Self::Vulkan,
        Self::OpenGl,
        Self::Software,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Auto => "自动优选",
            Self::Dx12 => "DirectX 12",
            Self::Vulkan => "Vulkan",
            Self::OpenGl => "OpenGL (老显卡兼容)",
            Self::Software => "软件回退 (无显卡兜底)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StageQualityPref {
    Low,
    #[default]
    Medium,
    High,
    Best,
}

impl StageQualityPref {
    pub const ALL: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Best];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Low => "低 (0x MSAA · 最省)",
            Self::Medium => "中 (2x MSAA · 均衡)",
            Self::High => "高 (4x MSAA · 清晰)",
            Self::Best => "极高 (高采样)",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Best => "best",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EngineBackendKind {
    /// Custom pure-Rust Flash engine built on Ruffle (primary default).
    #[default]
    RustFlash,
    /// Official HTML5/Laya client via isolated Chromium App + CDP bridge (backup).
    H5Fallback,
    /// Deterministic mock memory-growth process for automated QA.
    Mock,
}

impl EngineBackendKind {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RustFlash => "纯 Rust Flash 引擎 (推荐)",
            Self::H5Fallback => "官方 H5 备用后端",
            Self::Mock => "测试模拟器",
        }
    }
}

/// MyPura parity battle rendering/skip mode (0 / 1 / 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BattleMode {
    /// 0: Full battle animations.
    Full = 0,
    /// 1: Simplified resources / reduced particle effects.
    #[default]
    Simplified = 1,
    /// 2: Ultra-fast skip / no-loading battle mode.
    UltraFast = 2,
}

impl BattleMode {
    pub const ALL: [Self; 3] = [Self::Full, Self::Simplified, Self::UltraFast];

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Full,
            2 => Self::UltraFast,
            _ => Self::Simplified,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Full => "0 · 完整战斗动画",
            Self::Simplified => "1 · 简化资源特效",
            Self::UltraFast => "2 · 极速跳动画",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeKind {
    #[default]
    ObsidianDark,
    DaylightSilk,
    MidnightNeon,
}

impl ThemeKind {
    pub const ALL: [Self; 3] = [Self::ObsidianDark, Self::DaylightSilk, Self::MidnightNeon];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::ObsidianDark => "星蓝鎏金",
            Self::DaylightSilk => "晴空琉璃",
            Self::MidnightNeon => "深海星夜",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PanelTab {
    #[default]
    Dashboard,
    /// Tab 1 in MyPura 8-tab consumer bar: 「设置」 (also legacy `accounts`)
    #[serde(alias = "settings", alias = "basic")]
    Accounts,
    /// Tab 2 in MyPura 8-tab consumer bar: 「资源」
    Resources,
    /// Tab 3 in MyPura 8-tab consumer bar: 「日常」
    Daily,
    /// Tab 4 in MyPura 8-tab consumer bar: 「刷关」
    #[serde(alias = "grind")]
    Queue,
    /// Tab 5 in MyPura 8-tab consumer bar: 「活动」
    Activity,
    /// Tab 6 in MyPura 8-tab consumer bar: 「阵容」
    #[serde(alias = "lineup")]
    Battle,
    /// Tab 7 in MyPura 8-tab consumer bar: 「剧情」
    #[serde(alias = "task")]
    Story,
    /// Tab 8 in MyPura 8-tab consumer bar: 「其它」
    #[serde(alias = "others")]
    Other,
    /// Optional developer diagnostics panel
    Diagnostics,
}

impl PanelTab {
    /// Exact 8-tab MyPura 2.0.1 consumer order:
    /// 设置、资源、日常、刷关、活动、阵容、剧情、其它.
    pub const CONSUMER_EIGHT: [Self; 8] = [
        Self::Accounts,
        Self::Resources,
        Self::Daily,
        Self::Queue,
        Self::Activity,
        Self::Battle,
        Self::Story,
        Self::Other,
    ];

    pub const ALL: [Self; 10] = [
        Self::Dashboard,
        Self::Accounts,
        Self::Resources,
        Self::Daily,
        Self::Queue,
        Self::Activity,
        Self::Battle,
        Self::Story,
        Self::Other,
        Self::Diagnostics,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Dashboard => "性能与引擎",
            Self::Accounts => "设置",
            Self::Resources => "资源",
            Self::Daily => "日常",
            Self::Queue => "刷关",
            Self::Activity => "活动",
            Self::Battle => "阵容",
            Self::Story => "剧情",
            Self::Other => "其它",
            Self::Diagnostics => "诊断",
        }
    }
}

/// Official MyPura 2.0.1 custom honor card face presets (`自定义荣誉卡面`).
pub const CARD_SURFACE_PRESETS: &[(i32, &str)] = &[
    (0, "维持原样"),
    (1, "投掷迷局"),
    (2, "88男神节"),
    (3, "中秋节"),
    (4, "新域探险"),
    (5, "无命客"),
    (6, "新春纪念"),
    (7, "超神10周年"),
    (8, "枕边蜜语"),
    (9, "绝命准星"),
];

/// Official MyPura 2.0.1 custom profile skin presets (`自定义形象卡`).
pub const USER_SKIN_PRESETS: &[(i32, &str)] = &[
    (0, "维持原样"),
    (1, "星之时"),
    (2, "玄澜幽意"),
    (3, "美食萌主"),
    (4, "夏浪星砂"),
    (5, "勇士传奇"),
    (6, "果宝特攻"),
];

/// Official Aoqi Legend 11 formation types and their exact tactical buff descriptions.
pub const FORMATION_TYPE_PRESETS: &[(u32, &str, &str)] = &[
    (1, "格挡阵", "格挡率+20%"),
    (2, "物攻阵", "超物攻+5%"),
    (3, "物防阵", "超物防、超魔防+10%"),
    (4, "超攻阵", "超物攻+5% / 超魔攻+5%"),
    (5, "暴击阵", "暴击率+15%"),
    (6, "闪避阵", "闪避率+20%，强化之力+50"),
    (7, "命中阵", "命中率+20%，抵抗之力+20"),
    (8, "魔攻阵", "超魔攻+5%"),
    (9, "超级阵", "防爆率+20%"),
    (10, "智慧阵", "破击率+20%"),
    (11, "奇迹阵", "无属性加成"),
];

/// Local model transmog mapping rule (`原型编号 -> 目标编号`), compatible with
/// MyPura 2.0.1 `model_rules` / `bag_transmog_rules` and shareable transmog codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTransmogRule {
    pub source_id: u32,
    pub target_id: u32,
}

/// Encodes a slice of [`ModelTransmogRule`] into a compact shareable MyPura-style
/// transmog code (`source>target;source>target`).
pub fn encode_model_rules_code(rules: &[ModelTransmogRule]) -> String {
    rules
        .iter()
        .map(|r| format!("{}>{}", r.source_id, r.target_id))
        .collect::<Vec<_>>()
        .join(";")
}

/// Decodes a compact transmog code (`1001>2523;3002:4100`) into validated rules,
/// rejecting rules where `source_id == target_id` or `0`.
pub fn decode_model_rules_code(code: &str) -> Result<Vec<ModelTransmogRule>, String> {
    let mut out = Vec::new();
    for raw in code.split([';', ',', '\n', '\r']) {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        let pair = part
            .split_once('>')
            .or_else(|| part.split_once(':'))
            .or_else(|| part.split_once('='))
            .ok_or_else(|| format!("改模码格式无效：{part}（应为 原型ID>目标ID）"))?;
        let src: u32 = pair
            .0
            .trim()
            .parse()
            .map_err(|_| format!("无效原型编号：{}", pair.0.trim()))?;
        let dst: u32 = pair
            .1
            .trim()
            .parse()
            .map_err(|_| format!("无效目标编号：{}", pair.1.trim()))?;
        if src == 0 || dst == 0 {
            return Err("精灵编号必须大于 0".to_owned());
        }
        if src == dst {
            return Err(format!("原型编号和目标编号不允许相同 ({src})"));
        }
        if let Some(existing) = out.iter_mut().find(|r: &&mut ModelTransmogRule| r.source_id == src) {
            existing.target_id = dst;
        } else {
            out.push(ModelTransmogRule {
                source_id: src,
                target_id: dst,
            });
        }
    }
    Ok(out)
}
