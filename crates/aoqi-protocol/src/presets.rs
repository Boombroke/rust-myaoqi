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
    Daily,
    Queue,
    Battle,
    Accounts,
    Diagnostics,
}

impl PanelTab {
    pub const ALL: [Self; 6] = [
        Self::Dashboard,
        Self::Daily,
        Self::Queue,
        Self::Battle,
        Self::Accounts,
        Self::Diagnostics,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Dashboard => "性能与引擎",
            Self::Daily => "一键日常",
            Self::Queue => "刷关队列",
            Self::Battle => "战斗与策略",
            Self::Accounts => "账号与外观",
            Self::Diagnostics => "协议与诊断",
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
