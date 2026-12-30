use serde::{Deserialize, Serialize};

/// All 19 authentic MyPura 2.0.1 `daily_preset.items` keys, preserved with exact
/// serde key names and official Chinese descriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DailyItemId {
    // --- 日常资源与福利 (10 项) ---
    Rewards,
    Tree,
    Hunt,
    FossilGet,
    FossilSell,
    StarGift,
    Beast,
    Wheel,
    Treasure,
    Duel,
    // --- 联盟日常 (9 项) ---
    Sign,
    Lucky,
    Sweep,
    Diamonds,
    Beans,
    Withdraw,
    Donate,
    Fruit,
    Assist,
}

impl DailyItemId {
    pub const ALL: [Self; 19] = [
        Self::Rewards,
        Self::Tree,
        Self::Hunt,
        Self::FossilGet,
        Self::FossilSell,
        Self::StarGift,
        Self::Beast,
        Self::Wheel,
        Self::Treasure,
        Self::Duel,
        Self::Sign,
        Self::Lucky,
        Self::Sweep,
        Self::Diamonds,
        Self::Beans,
        Self::Withdraw,
        Self::Donate,
        Self::Fruit,
        Self::Assist,
    ];

    /// The classic 12 core daily items enabled by default in MyPura presets.
    pub const DEFAULT_CORE_12: [Self; 12] = [
        Self::Rewards,
        Self::Tree,
        Self::Hunt,
        Self::FossilGet,
        Self::FossilSell,
        Self::Beast,
        Self::Wheel,
        Self::Sign,
        Self::Lucky,
        Self::Sweep,
        Self::Treasure,
        Self::Duel,
    ];

    pub const GENERAL_ITEMS: [Self; 10] = [
        Self::Rewards,
        Self::Tree,
        Self::Hunt,
        Self::FossilGet,
        Self::FossilSell,
        Self::StarGift,
        Self::Beast,
        Self::Wheel,
        Self::Treasure,
        Self::Duel,
    ];

    pub const ALLIANCE_ITEMS: [Self; 9] = [
        Self::Sign,
        Self::Lucky,
        Self::Sweep,
        Self::Diamonds,
        Self::Beans,
        Self::Withdraw,
        Self::Donate,
        Self::Fruit,
        Self::Assist,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Rewards => "rewards",
            Self::Tree => "tree",
            Self::Hunt => "hunt",
            Self::FossilGet => "fossilGet",
            Self::FossilSell => "fossilSell",
            Self::StarGift => "starGift",
            Self::Beast => "beast",
            Self::Wheel => "wheel",
            Self::Treasure => "treasure",
            Self::Duel => "duel",
            Self::Sign => "sign",
            Self::Lucky => "lucky",
            Self::Sweep => "sweep",
            Self::Diamonds => "diamonds",
            Self::Beans => "beans",
            Self::Withdraw => "withdraw",
            Self::Donate => "donate",
            Self::Fruit => "fruit",
            Self::Assist => "assist",
        }
    }

    /// Exact MyPura 2.0.1 official Chinese labels.
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Rewards => "领取每日奖励",
            Self::Tree => "缤纷金豆树",
            Self::Hunt => "星神猎取",
            Self::FossilGet => "化石场-获取化石",
            Self::FossilSell => "化石场-出售化石",
            Self::StarGift => "购买大星元礼包",
            Self::Beast => "源兽之门",
            Self::Wheel => "星轮探险",
            Self::Treasure => "红钻-夺宝五连",
            Self::Duel => "全民斗技-随机积分",
            Self::Sign => "联盟-签到",
            Self::Lucky => "联盟-吉星高照",
            Self::Sweep => "联盟-万兽堂扫荡",
            Self::Diamonds => "联盟-购买5钻石",
            Self::Beans => "联盟-购买金豆",
            Self::Withdraw => "联盟-提取无敌",
            Self::Donate => "联盟-捐赠无敌",
            Self::Fruit => "联盟-捐赠10W经验果",
            Self::Assist => "联盟-训练营助力",
        }
    }

    pub fn category_zh(self) -> &'static str {
        match self {
            Self::Rewards
            | Self::Tree
            | Self::Hunt
            | Self::FossilGet
            | Self::FossilSell
            | Self::StarGift
            | Self::Beast
            | Self::Wheel
            | Self::Treasure
            | Self::Duel => "日常资源与福利",
            Self::Sign
            | Self::Lucky
            | Self::Sweep
            | Self::Diamonds
            | Self::Beans
            | Self::Withdraw
            | Self::Donate
            | Self::Fruit
            | Self::Assist => "联盟日常",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|i| i.key().eq_ignore_ascii_case(k))
    }
}

/// MyPura 2.0.1 `farm` minimum expected farm tier labels.
pub const FARM_TIER_LABELS: [&str; 5] = [
    "普通农场",
    "青翠农场",
    "肥沃农场",
    "金穗农场",
    "至臻农场",
];

/// MyPura 2.0.1 `training` alliance training camp resource labels.
pub const TRAINING_TYPE_LABELS: [&str; 5] = [
    "灵骑破封",
    "经验",
    "金豆",
    "微灵星元",
    "神觉源灵",
];

/// MyPura 2.0.1 `beast` door target choices.
pub const BEAST_DOOR_LABELS: [&str; 4] = [
    "猪神/穷奇",
    "玉兔/毕方",
    "鲲/夫诸",
    "灵狐",
];

/// MyPura 2.0.1 4-color `ratio` labels (红 : 绿 : 黄 : 紫).
pub const RATIO_COLOR_LABELS: [&str; 4] = ["红", "绿", "黄", "紫"];

/// Complete MyPura 2.0.1 `daily_preset` configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DailyPresetConfig {
    pub items: Vec<DailyItemId>,
    /// 执行次数
    pub count: u32,
    /// 农场最低期望等级 (0=普通 .. 4=至臻)
    pub farm: u32,
    /// 灵骑充能次数
    pub ride: u32,
    /// 联盟-训练营项目 (0=灵骑破封 .. 4=神觉源灵)
    pub training: u32,
    /// 竞技场次数
    pub arena: u32,
    /// 经典次数
    pub classic: u32,
    /// 传奇次数
    pub legend: u32,
    /// 传说宝矿开关
    pub mine: bool,
    /// 四色分配比例 [红, 绿, 黄, 紫]
    pub ratio: [u32; 4],
    /// 源兽之门选择 (0=猪神/穷奇, 1=玉兔/毕方, 2=鲲/夫诸, 3=灵狐)
    pub beast_choice: u8,
    /// 进服首次收到有效任务列表后执行已选的联盟签到，不执行消费项目。
    pub auto_run_on_login: bool,
    /// 预选方案备份（点击「设为预选」时保存，「预选」时恢复）
    pub saved_preset_items: Vec<DailyItemId>,
    /// 超能宝库模式索引 (0=经典, 1..=12=百变1..12, 13=传奇)
    pub vault_mode: u8,
    /// 传说石熔炉 3 个原料槽 (索引对应 LEGEND_STONE_NAMES, 255 = 未选)
    pub furnace_sources: [u8; 3],
    /// 传说石熔炉目标传说石索引
    pub furnace_target: u8,
    /// 传说石熔炉炼化次数
    pub furnace_repeat: u32,
}

impl DailyPresetConfig {
    /// Check imported values too. Widget ranges alone cannot protect a run
    /// started from a migrated or hand-edited preset.
    pub fn validate_run(&self) -> Result<(), &'static str> {
        if self.items.is_empty() {
            return Err("请至少勾选一项日常。");
        }
        if !(1..=99).contains(&self.count) || self.ride > 500 || self.arena > 99
            || self.classic > 99 || self.legend > 99
        {
            return Err("日常次数超出范围，请检查参数。");
        }
        if self.ratio.iter().copied().map(u64::from).sum::<u64>() != 100 {
            return Err("四色比例之和必须为 100%。");
        }
        if self.farm as usize >= FARM_TIER_LABELS.len()
            || self.training as usize >= TRAINING_TYPE_LABELS.len()
            || self.beast_choice as usize >= BEAST_DOOR_LABELS.len()
        {
            return Err("农场、训练营或源兽之门选项无效，请重新选择。");
        }
        Ok(())
    }
}

impl Default for DailyPresetConfig {
    fn default() -> Self {
        Self {
            items: DailyItemId::DEFAULT_CORE_12.to_vec(),
            count: 3,
            farm: 1,
            ride: 1,
            training: 0,
            arena: 5,
            classic: 1,
            legend: 1,
            mine: true,
            ratio: [25, 25, 25, 25],
            beast_choice: 0,
            auto_run_on_login: false,
            saved_preset_items: DailyItemId::DEFAULT_CORE_12.to_vec(),
            vault_mode: 0,
            furnace_sources: [0, 1, 2],
            furnace_target: 7,
            furnace_repeat: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRunStatus {
    Pending,
    Running,
    Succeeded,
    Skipped,
    Failed,
    Cancelled,
}

impl TaskRunStatus {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Pending => "等待",
            Self::Running => "执行中",
            Self::Succeeded => "已完成",
            Self::Skipped => "已跳过",
            Self::Failed => "失败",
            Self::Cancelled => "已取消",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyItemProgress {
    pub item: DailyItemId,
    pub status: TaskRunStatus,
    pub done_steps: u32,
    pub total_steps: u32,
    pub message: String,
    pub attempts: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DailyRunSnapshot {
    pub active: bool,
    pub paused: bool,
    pub run_id: Option<String>,
    pub items: Vec<DailyItemProgress>,
    pub completed: u32,
    pub failed: u32,
    pub total: u32,
}
