//! Authentic MyPura 2.0.1 catalogs, dictionaries, shop items, activity directories,
//! legend stone furnace recipes, and formation/bag code codecs.

use serde::{Deserialize, Serialize};

use crate::battle::{FormationSlot, FormationSpec};

/// Six exact MyPura 2.0.1 resource filter categories (`资源` tab).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResourceCategory {
    #[default]
    All,
    Currency,
    Material,
    Soul,
    StarWheel,
    StarGod,
    SourceBeast,
}

impl ResourceCategory {
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Currency,
        Self::Material,
        Self::Soul,
        Self::StarWheel,
        Self::StarGod,
        Self::SourceBeast,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Currency => "货币资源",
            Self::Material => "材料资源",
            Self::Soul => "元魂资源",
            Self::StarWheel => "星轮资源",
            Self::StarGod => "星神资源",
            Self::SourceBeast => "源兽资源",
        }
    }
}

/// A single resource delta record for `资源 -> 变动日志` (`时间,资源名称,变动数量`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceChangeEntry {
    pub timestamp_ms: u64,
    pub time_label: String,
    pub item_name: String,
    pub category: ResourceCategory,
    pub delta: i64,
    pub balance: u64,
}

/// Eleven exact MyPura 2.0.1 Exchange Center shops (`资源 -> 兑换中心`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExchangeShopId {
    #[default]
    Alliance,
    Master,
    Converter,
    Cultivation,
    StarGodCraft,
    GoldMine,
    EternalBattle,
    AoqiStar,
    Ranked,
    Arena,
    MonthlyWelfare,
}

impl ExchangeShopId {
    pub const ALL: [Self; 11] = [
        Self::Alliance,
        Self::Master,
        Self::Converter,
        Self::Cultivation,
        Self::StarGodCraft,
        Self::GoldMine,
        Self::EternalBattle,
        Self::AoqiStar,
        Self::Ranked,
        Self::Arena,
        Self::MonthlyWelfare,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Alliance => "联盟商店",
            Self::Master => "师门商店",
            Self::Converter => "转换仪",
            Self::Cultivation => "养成商店",
            Self::StarGodCraft => "星神合成",
            Self::GoldMine => "淘金商店",
            Self::EternalBattle => "永恒战场",
            Self::AoqiStar => "奥奇之星",
            Self::Ranked => "排位赛",
            Self::Arena => "竞技场",
            Self::MonthlyWelfare => "月福利中心",
        }
    }

    pub fn currency_label_zh(self) -> &'static str {
        match self {
            Self::Alliance => "贡献币",
            Self::Master => "师门币",
            Self::Converter => "转化石",
            Self::Cultivation => "金币",
            Self::StarGodCraft => "星神碎片",
            Self::GoldMine => "元宝",
            Self::EternalBattle => "永恒战勋",
            Self::AoqiStar => "奇星徽章",
            Self::Ranked => "排位奖章",
            Self::Arena => "竞技金币",
            Self::MonthlyWelfare => "福利币",
        }
    }

    pub fn xt_extension_and_query(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Alliance => ("LeagueExtension", "league_shop_info", "league_shop_buy"),
            Self::Master => ("MasterExtension", "master_shop_info", "master_shop_buy"),
            Self::Converter => ("ConvertExtension", "convert_shop_info", "convert_exchange"),
            Self::Cultivation => ("ShopExtension", "cultivation_shop_info", "cultivation_shop_buy"),
            Self::StarGodCraft => ("StarGodExtension", "stargod_craft_info", "stargod_craft_do"),
            Self::GoldMine => ("GoldMineExtension", "gold_shop_info", "gold_shop_buy"),
            Self::EternalBattle => ("EternalBattleExtension", "eb_shop_info", "eb_shop_buy"),
            Self::AoqiStar => ("AoqiStarExtension", "star_shop_info", "star_shop_buy"),
            Self::Ranked => ("RankArenaExtension", "rank_shop_info", "rank_shop_buy"),
            Self::Arena => ("ArenaExtension", "16_24_A", "16_24_K"),
            Self::MonthlyWelfare => ("TimelinessActExtension", "1008_20170623_dt_0", "1008_20170623_dt_1"),
        }
    }
}

/// Static catalog item inside MyPura Exchange Center shops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShopCatalogItem {
    pub shop: ExchangeShopId,
    pub id: u32,
    pub name: &'static str,
    pub amount: u32,
    pub price: u32,
    pub limit: u32,
    pub cadence: &'static str,
}

/// Authentic MyPura 2.0.1 shop items (Alliance 13 items, Master 18 items, Converter 6 items, Cultivation 5 items).
pub const SHOP_CATALOG_ITEMS: &[ShopCatalogItem] = &[
    // 联盟商店 (13 items — exact MyPura 2.0.1 catalog)
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 7, name: "神觉水晶", amount: 50, price: 1500, limit: 2, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 13, name: "大星元", amount: 1, price: 280, limit: 40, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 12, name: "金豆", amount: 5000, price: 180, limit: 4, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 11, name: "金币", amount: 10000, price: 180, limit: 5, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 10, name: "神觉源灵", amount: 500, price: 300, limit: 2, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 9, name: "微灵星元", amount: 5000, price: 840, limit: 3, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 8, name: "聚星结晶", amount: 30, price: 1500, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 6, name: "源兽碎片", amount: 10, price: 1500, limit: 2, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 5, name: "赠送钻石", amount: 5, price: 1470, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 25, name: "灵鲲卡片", amount: 1, price: 150, limit: 20, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 27, name: "葵水紫晶", amount: 1, price: 800, limit: 3, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 28, name: "戊土精华", amount: 1, price: 1600, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Alliance, id: 4, name: "随机红色星神", amount: 1, price: 9800, limit: 1, cadence: "每月" },
    // 师门商店 (18 items — exact MyPura 2.0.1 catalog)
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 9, name: "源兽碎片", amount: 10, price: 6, limit: 2, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 10, name: "神觉水晶", amount: 50, price: 18, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 11, name: "神觉源灵", amount: 100, price: 5, limit: 10, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 13, name: "突破石", amount: 10, price: 40, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 15, name: "经验元魂", amount: 50, price: 30, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 16, name: "微灵星元", amount: 5000, price: 40, limit: 1, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 12, name: "摘星神器", amount: 40, price: 45, limit: 1, cadence: "每4周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 17, name: "超凡入圣药", amount: 1, price: 40, limit: 3, cadence: "每4周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 18, name: "金币", amount: 5000, price: 10, limit: 28, cadence: "每4周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 19, name: "金豆", amount: 2000, price: 10, limit: 30, cadence: "每4周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 20, name: "100万经验果", amount: 1, price: 15, limit: 10, cadence: "每4周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 7, name: "神圣战魂", amount: 1, price: 240, limit: 1, cadence: "每12周" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 21, name: "万变红星", amount: 1, price: 150, limit: 1, cadence: "总限量" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 22, name: "随机红色星神", amount: 1, price: 125, limit: 1, cadence: "总限量" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 23, name: "源兽碎片", amount: 99, price: 85, limit: 1, cadence: "总限量" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 24, name: "随机觉醒元魂", amount: 1, price: 85, limit: 1, cadence: "总限量" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 25, name: "全满超凡入圣药", amount: 1, price: 85, limit: 1, cadence: "总限量" },
    ShopCatalogItem { shop: ExchangeShopId::Master, id: 26, name: "召唤师精华", amount: 66, price: 75, limit: 1, cadence: "总限量" },
    // 转换仪 (6 items — exact MyPura 2.0.1 catalog)
    ShopCatalogItem { shop: ExchangeShopId::Converter, id: 2, name: "金豆", amount: 10000, price: 10000, limit: 10, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Converter, id: 3, name: "潜能果", amount: 100, price: 100, limit: 10, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Converter, id: 4, name: "神觉源灵", amount: 1000, price: 1000, limit: 10, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Converter, id: 6, name: "聚星石", amount: 180, price: 180, limit: 10, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Converter, id: 7, name: "聚星精华", amount: 90, price: 90, limit: 10, cadence: "每周" },
    ShopCatalogItem { shop: ExchangeShopId::Converter, id: 8, name: "神觉水晶", amount: 150, price: 150, limit: 10, cadence: "每周" },
    // 养成商店 (5 items)
    ShopCatalogItem { shop: ExchangeShopId::Cultivation, id: 1, name: "随机金色星神", amount: 1, price: 5000, limit: 5, cadence: "每日" },
    ShopCatalogItem { shop: ExchangeShopId::Cultivation, id: 2, name: "勇者星元", amount: 1, price: 5000, limit: 5, cadence: "每日" },
    ShopCatalogItem { shop: ExchangeShopId::Cultivation, id: 3, name: "100万经验果", amount: 1, price: 5000, limit: 5, cadence: "每日" },
    ShopCatalogItem { shop: ExchangeShopId::Cultivation, id: 4, name: "小星元", amount: 1, price: 5000, limit: 5, cadence: "每日" },
    ShopCatalogItem { shop: ExchangeShopId::Cultivation, id: 5, name: "天星果", amount: 1, price: 5000, limit: 5, cadence: "每日" },
];

/// Exact 19 official Aoqi Legend Stones for `日常 -> 熔炉` (`furnace_source_0..2` / `furnace_target`).
pub const LEGEND_STONE_NAMES: [&str; 19] = [
    "物攻传说石",
    "魔攻传说石",
    "暴伤传说石",
    "物抗传说石",
    "魔抗传说石",
    "格挡减伤传说石",
    "溅射减伤传说石",
    "生命传说石",
    "暴击传说石",
    "命中传说石",
    "破击传说石",
    "闪避传说石",
    "格挡传说石",
    "防爆传说石",
    "回血传说石",
    "治疗传说石",
    "连击传说石",
    "群攻传说石",
    "变身传说石",
];

/// Exact MyPura 2.0.1 Super Treasure Vault modes (`日常 -> 宝库`).
pub const TREASURE_VAULT_MODES: [&str; 14] = [
    "经典",
    "百变1",
    "百变2",
    "百变3",
    "百变4",
    "百变5",
    "百变6",
    "百变7",
    "百变8",
    "百变9",
    "百变10",
    "百变11",
    "百变12",
    "传奇",
];

/// Validates a 3-slot legend stone furnace recipe using exact MyPura rules.
pub fn validate_furnace_recipe(sources: [u8; 3], target: u8) -> Result<(), &'static str> {
    let valid_sources: Vec<u8> = sources
        .iter()
        .copied()
        .filter(|&s| (s as usize) < LEGEND_STONE_NAMES.len())
        .collect();
    if valid_sources.is_empty() {
        return Err("您尚未选择任何炼化原料，请检查。");
    }
    if valid_sources.contains(&target) {
        return Err("炼化原料中包含目标传说石，请检查。");
    }
    for i in 0..valid_sources.len() {
        for j in (i + 1)..valid_sources.len() {
            if valid_sources[i] == valid_sources[j] {
                return Err("检测到放入重复的传说石，请检查！");
            }
        }
    }
    Ok(())
}

/// Curated Aoqi Legend Spirit / Weekly / Past Activity catalog entry (`活动` & `其它`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityCatalogEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub ext: &'static str,
    pub cmd: &'static str,
    pub desc: &'static str,
}

pub const SPIRIT_ACTIVITY_CATALOG: &[ActivityCatalogEntry] = &[
    ActivityCatalogEntry {
        id: "miracle_shura_sy",
        name: "[神运]奇迹修尔",
        category: "精灵",
        ext: "ChallengeExtensionV2",
        cmd: "1024_1",
        desc: "打开神运奇迹修尔挑战界面或直接加入刷关队列",
    },
    ActivityCatalogEntry {
        id: "spacetime_dragon_sy",
        name: "[神运]时空龙尊",
        category: "精灵",
        ext: "ChallengeExtensionV2",
        cmd: "1024_2",
        desc: "支持重置第1/2/3组小关与自动刷关",
    },
    ActivityCatalogEntry {
        id: "viretta_xj",
        name: "[星迹]维蕾塔",
        category: "精灵",
        ext: "ChallengeExtensionV2",
        cmd: "1024_3",
        desc: "星迹维蕾塔挑战入口与队列联动",
    },
    ActivityCatalogEntry {
        id: "longyan_xj",
        name: "[星迹]龙皇龙炎",
        category: "精灵",
        ext: "ChallengeExtensionV2",
        cmd: "1024_4",
        desc: "星迹龙皇龙炎挑战入口与队列联动",
    },
    ActivityCatalogEntry {
        id: "miracle_shura_xj",
        name: "[星迹]奇迹修尔",
        category: "精灵",
        ext: "ChallengeExtensionV2",
        cmd: "1024_5",
        desc: "星迹奇迹修尔挑战与送死刷关入口",
    },
    ActivityCatalogEntry {
        id: "blackgold_tuntian",
        name: "灵初黑金吞天六阵挑战",
        category: "精灵",
        ext: "ChallengeExtensionV2",
        cmd: "1024_6",
        desc: "六阵多阶段挑战，支持连战布阵与自动刷关",
    },
];

pub const WEEKLY_ACTIVITY_CATALOG: &[ActivityCatalogEntry] = &[
    ActivityCatalogEntry {
        id: "timeliness_daily",
        name: "限时活跃与日周领奖",
        category: "周活",
        ext: "TimelinessActExtension",
        cmd: "1008_20170623_dt_0",
        desc: "查询本周活跃积分并一键领取日/周活跃奖励",
    },
    ActivityCatalogEntry {
        id: "monthly_welfare",
        name: "月福利中心",
        category: "周活",
        ext: "TimelinessActExtension",
        cmd: "1008_20200717_vtq_1",
        desc: "查询月度福利币进度并快速领取免费档位",
    },
    ActivityCatalogEntry {
        id: "arena_weekly",
        name: "竞技场与荣誉兑换",
        category: "周活",
        ext: "ArenaExtension",
        cmd: "16_24_A",
        desc: "刷新竞技场信息、扫荡与单次领奖",
    },
    ActivityCatalogEntry {
        id: "eternal_battle",
        name: "永恒战场",
        category: "周活",
        ext: "EternalBattleExtension",
        cmd: "eb_info",
        desc: "进入永恒战场并查看永恒战勋与神裁徽记",
    },
    ActivityCatalogEntry {
        id: "aoqi_star",
        name: "奥奇之星",
        category: "周活",
        ext: "AoqiStarExtension",
        cmd: "star_info",
        desc: "刷新奥奇之星奇星碎片与徽章进度",
    },
    ActivityCatalogEntry {
        id: "star_wheel",
        name: "星轮探险",
        category: "周活",
        ext: "StarWheelExtension",
        cmd: "wheel_info",
        desc: "进入星轮探险并同步剩余免费探索次数",
    },
    ActivityCatalogEntry {
        id: "source_beast_door",
        name: "源兽之门",
        category: "周活",
        ext: "SourceBeastExtension",
        cmd: "beast_info",
        desc: "进入源兽之门抓取猪神/穷奇/玉兔/毕方/鲲/灵狐",
    },
];

pub const PAST_ACTIVITY_CATALOG: &[ActivityCatalogEntry] = &[
    ActivityCatalogEntry {
        id: "buydragoncloth",
        name: "圣魔皇神龙套装活动",
        category: "往期",
        ext: "TimelinessActExtension",
        cmd: "buydragoncloth",
        desc: "快速打开往期圣魔皇神龙套装活动面板",
    },
    ActivityCatalogEntry {
        id: "buyclothes20150228",
        name: "小熊鞋活动",
        category: "往期",
        ext: "TimelinessActExtension",
        cmd: "buyclothes20150228",
        desc: "快速打开往期小熊鞋服饰活动面板",
    },
    ActivityCatalogEntry {
        id: "vipclothes2015",
        name: "次元龙服装活动",
        category: "往期",
        ext: "TimelinessActExtension",
        cmd: "vipclothes2015",
        desc: "快速打开往期次元龙服装活动面板",
    },
];

/// Exact MyPura 2.0.1 diamond-cost clothes items (`其它 -> 服饰`) with explicit diamond guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClothesCatalogItem {
    pub id: u32,
    pub name: &'static str,
    pub diamond_cost: u32,
}

pub const CLOTHES_CATALOG_ITEMS: &[ClothesCatalogItem] = &[
    ClothesCatalogItem { id: 1, name: "命运之主银发", diamond_cost: 25 },
    ClothesCatalogItem { id: 2, name: "命运之主脸妆", diamond_cost: 25 },
    ClothesCatalogItem { id: 3, name: "命运之主战袍", diamond_cost: 40 },
    ClothesCatalogItem { id: 4, name: "命运之主披风", diamond_cost: 35 },
    ClothesCatalogItem { id: 5, name: "命运之主战靴", diamond_cost: 25 },
    ClothesCatalogItem { id: 6, name: "梵天命轮", diamond_cost: 49 },
    ClothesCatalogItem { id: 7, name: "梵天御龙", diamond_cost: 288 },
    ClothesCatalogItem { id: 8, name: "梵天命运环光", diamond_cost: 238 },
    ClothesCatalogItem { id: 9, name: "梵天命运长枪", diamond_cost: 268 },
    ClothesCatalogItem { id: 10, name: "梵天命运辉光", diamond_cost: 238 },
    ClothesCatalogItem { id: 11, name: "梵天命运法阵", diamond_cost: 268 },
];

/// Alliance member combat power entry (`其它 -> 联盟成员战力`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllianceMemberPower {
    pub rank: u32,
    pub name: String,
    pub duoduo_id: String,
    pub total_power: u64,
}

/// Cultivation check status entry (`资源 -> 养成检查`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CultivationCheckEntry {
    pub pet_id: u32,
    pub pet_name: String,
    pub tier_label: String,
    pub power: u32,
    pub gap_text: String,
}

impl CultivationCheckEntry {
    pub fn compare(slot: &FormationSlot, target: u32) -> Self {
        let (status, gap_text) = match slot.power {
            0 => ("待同步", "暂无单只战力数据".to_owned()),
            p if p >= target => ("达标", format!("{p} / {target}")),
            p => ("未达标", format!("{p} / {target} · 还差 {}", target - p)),
        };
        Self {
            pet_id: slot.pet_id,
            pet_name: slot.pet_name.clone(),
            tier_label: status.to_owned(),
            power: slot.power,
            gap_text,
        }
    }
}

#[test]
fn cultivation_uses_only_reported_power_and_the_requested_target() {
    let spec = decode_formation_code("1:12:40000,2:14:0").unwrap();
    assert_eq!(CultivationCheckEntry::compare(&spec.slots[0], 40000).tier_label, "达标");
    assert!(CultivationCheckEntry::compare(&spec.slots[0], 45000).gap_text.ends_with("还差 5000"));
    assert_eq!(CultivationCheckEntry::compare(&spec.slots[1], 45000).tier_label, "待同步");
}

/// Saved local bag preset code (`阵容 -> 背包码管理`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BagCodePreset {
    pub name: String,
    pub code: String,
    pub pet_ids: Vec<u32>,
    pub updated_at_ms: u64,
}

impl BagCodePreset {
    pub fn from_pets(name: &str, pet_ids: Vec<u32>, updated_at_ms: u64) -> Option<Self> {
        let name = name.trim();
        if name.is_empty() || name.contains('|') || name.chars().any(char::is_control)
            || pet_ids.is_empty() || pet_ids.len() > 9 || pet_ids.contains(&0) {
            return None;
        }
        let ids = pet_ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        Some(Self {
            name: name.to_owned(),
            code: format!("AOQI-BAG|{name}|{ids}"),
            pet_ids,
            updated_at_ms,
        })
    }
}

/// Looks up an authentic Chinese resource name and [`ResourceCategory`] from official
/// Aoqi `(kind, id)` item identifiers (e.g. `(8, 1) -> ("金币", Currency)`).
pub fn lookup_mypura_item(kind: u32, id: u32) -> Option<(&'static str, ResourceCategory)> {
    match (kind, id) {
        (8, 1) => Some(("金币", ResourceCategory::Currency)),
        (8, 25) => Some(("充值钻石", ResourceCategory::Currency)),
        (8, 26) => Some(("赠送钻石", ResourceCategory::Currency)),
        (8, 33) => Some(("金豆", ResourceCategory::Currency)),
        (4, 676) => Some(("金色星神碎片", ResourceCategory::StarGod)),
        (4, 1098) => Some(("潜能果", ResourceCategory::Material)),
        (4, 1335) => Some(("元宝", ResourceCategory::Currency)),
        (4, 1336) => Some(("红色星神碎片", ResourceCategory::StarGod)),
        (4, 1350) => Some(("突破石", ResourceCategory::Material)),
        (4, 1356) => Some(("珍品抽卡券", ResourceCategory::Material)),
        (4, 1359) => Some(("源兽碎片", ResourceCategory::SourceBeast)),
        (4, 1384) => Some(("经验元魂", ResourceCategory::Soul)),
        (4, 1389) => Some(("元魂觉醒碎片", ResourceCategory::Soul)),
        (4, 1390..=1451) => Some(("精灵专属元魂", ResourceCategory::Soul)),
        (4, 2076) => Some(("聚星石", ResourceCategory::StarWheel)),
        (4, 2077) => Some(("聚星结晶", ResourceCategory::StarWheel)),
        (4, 2078) => Some(("聚星精华", ResourceCategory::StarWheel)),
        (4, 2079..=2143) => Some(("精灵专属精华", ResourceCategory::StarWheel)),
        (4, 3090) => Some(("摘星神器", ResourceCategory::StarGod)),
        (4, 3091) => Some(("神觉源灵", ResourceCategory::Material)),
        (4, 3092) => Some(("神觉水晶", ResourceCategory::Material)),
        (4, 3194) => Some(("拓星精华", ResourceCategory::StarWheel)),
        (24, 7) => Some(("小源兽宝宝", ResourceCategory::SourceBeast)),
        (24, 8) => Some(("中级源兽宝宝", ResourceCategory::SourceBeast)),
        (24, 9) => Some(("高级源兽宝宝", ResourceCategory::SourceBeast)),
        (24, 10) => Some(("神器源兽宝宝", ResourceCategory::SourceBeast)),
        (24, 11) => Some(("升级源兽宝宝", ResourceCategory::SourceBeast)),
        (24, 12..=120) => Some(("专属源兽", ResourceCategory::SourceBeast)),
        (138, 23) => Some(("战圣", ResourceCategory::StarGod)),
        (138, 24) => Some(("魔皇", ResourceCategory::StarGod)),
        (138, 71) => Some(("神圣战魂", ResourceCategory::StarGod)),
        (138, 79) => Some(("万变金星", ResourceCategory::StarGod)),
        (138, 80) => Some(("万变红星", ResourceCategory::StarGod)),
        (138, 90) => Some(("微灵星元", ResourceCategory::StarGod)),
        (138, 65..=95) => Some(("红色星神", ResourceCategory::StarGod)),
        _ => None,
    }
}

/// Classifies an arbitrary Chinese/English resource key into a MyPura [`ResourceCategory`].
pub fn classify_resource_name(name: &str) -> ResourceCategory {
    let lower = name.to_ascii_lowercase();
    if name.contains("金币")
        || name.contains("钻石")
        || name.contains("金豆")
        || name.contains("元宝")
        || name.contains("币")
        || name.contains("奖章")
        || name.contains("徽章")
        || lower.contains("coin")
        || lower.contains("diamond")
        || lower.contains("gold")
    {
        ResourceCategory::Currency
    } else if name.contains("元魂") || lower.contains("soul") {
        ResourceCategory::Soul
    } else if name.contains("星轮") || name.contains("聚星") || name.contains("精华") {
        ResourceCategory::StarWheel
    } else if name.contains("星神")
        || name.contains("星元")
        || name.contains("红星")
        || name.contains("金星")
        || name.contains("战圣")
        || name.contains("魔皇")
        || name.contains("战魂")
    {
        ResourceCategory::StarGod
    } else if name.contains("源兽") || name.contains("灵骑") {
        ResourceCategory::SourceBeast
    } else {
        ResourceCategory::Material
    }
}

/// Encodes a [`FormationSpec`] into a compact shareable MyPura-compatible formation code
/// (`AOQI-F1|<name>|<tag>|<slot:pet_id:power,...>`).
pub fn encode_formation_code(spec: &FormationSpec) -> String {
    let slots_part = spec
        .slots
        .iter()
        .map(|s| format!("{}:{}:{}", s.slot_index, s.pet_id, s.power))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "AOQI-F1|{}|{}|{}",
        spec.name.replace('|', " "),
        spec.tag.replace('|', " "),
        slots_part
    )
}

/// Decodes a MyPura / Aoqi formation code (`AOQI-F1|...`, `slot:pet_id,...`, or JSON)
/// into a validated [`FormationSpec`].
pub fn decode_formation_code(raw: &str) -> Result<FormationSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("阵型编码为空，请粘贴官方阵型码或 My 阵型码。".to_owned());
    }
    if trimmed.starts_with("MYMODEL") {
        return Err("这是改模码，请到「其它」页的改模区导入。".to_owned());
    }
    if trimmed.starts_with('{') {
        if let Ok(spec) = serde_json::from_str::<FormationSpec>(trimmed) {
            validate_lineup(&spec.slots)?;
            return Ok(spec);
        }
    }
    if let Some(body) = trimmed.strip_prefix("AOQI-F1|") {
        let parts: Vec<&str> = body.splitn(3, '|').collect();
        if parts.len() == 3 {
            let name = if parts[0].trim().is_empty() {
                "解析阵型".to_owned()
            } else {
                parts[0].trim().to_owned()
            };
            let tag = parts[1].trim().to_owned();
            let slots = parse_slot_triples(parts[2])?;
            return Ok(FormationSpec {
                name,
                tag,
                slots,
                notes: "通过阵型码解析".to_owned(),
            });
        }
    }
    // Also support compact official/community `1:2523,2:30098,...` or `2523,30098,...` codes
    let slots = parse_slot_triples(trimmed)?;
    Ok(FormationSpec {
        name: "解析阵型".to_owned(),
        tag: "超攻阵".to_owned(),
        slots,
        notes: "通过阵型码解析".to_owned(),
    })
}

fn parse_slot_triples(raw: &str) -> Result<Vec<FormationSlot>, String> {
    let mut slots = Vec::new();
    for token in raw.split([',', ';', ' ', '\n', '\r']) {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        let segs: Vec<&str> = t.split(':').collect();
        let (slot_index, pet_id, power) = match segs.len() {
            1 => {
                let pid: u32 = segs[0]
                    .parse()
                    .map_err(|_| format!("阵型编码无效：{t}"))?;
                ((slots.len() + 1) as u8, pid, 0)
            }
            2 => {
                let s: u8 = segs[0]
                    .parse()
                    .map_err(|_| format!("阵型站位无效：{t}"))?;
                let pid: u32 = segs[1]
                    .parse()
                    .map_err(|_| format!("精灵编号无效：{t}"))?;
                (s, pid, 0)
            }
            3 => {
                let s: u8 = segs[0]
                    .parse()
                    .map_err(|_| format!("阵型站位无效：{t}"))?;
                let pid: u32 = segs[1]
                    .parse()
                    .map_err(|_| format!("精灵编号无效：{t}"))?;
                let pwr: u32 = segs[2].parse().map_err(|_| format!("战力无效：{t}"))?;
                (s, pid, pwr)
            }
            _ => return Err(format!("阵型编码格式无效：{t}")),
        };
        if pet_id == 0 || slots.len() == 9 { return Err("请检查精灵编号与站位数量".into()); }
        {
            slots.push(FormationSlot {
                slot_index,
                pet_id,
                pet_name: format!("精灵#{pet_id}"),
                power,
            });
        }
    }
    if slots.is_empty() {
        return Err("阵型编码无效或未包含任何有效精灵编号。".to_owned());
    }
    validate_lineup(&slots)?;
    Ok(slots)
}

/// Native formation snapshots can start at 0. Community codes often start at 1.
/// Preserve transmitted indices and refuse collisions instead of silently clamping.
pub fn validate_lineup(slots: &[FormationSlot]) -> Result<(), String> {
    if slots.is_empty() || slots.len() > 9 { return Err("请设置 1 到 9 个站位".into()); }
    let max = if slots.iter().any(|s| s.slot_index == 0) {8} else {9};
    let mut seen = [false; 10];
    for slot in slots {
        if slot.pet_id == 0 || slot.slot_index > max || std::mem::replace(&mut seen[usize::from(slot.slot_index)],true) {
            return Err(format!("精灵编号无效或站位重复、越界：{}",slot.slot_index));
        }
    }
    Ok(())
}

/// A per-run choice. The MyPura 2.0.1 limit remains the default.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RankedGoal {
    #[default]
    Weekly100,
    Weekly150,
    MatchesOnly,
}

impl RankedGoal {
    pub fn max_matches(self) -> u8 {
        match self {
            Self::MatchesOnly => 2,
            Self::Weekly100 | Self::Weekly150 => 10,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Weekly100 => "周活跃 100",
            Self::Weekly150 => "周活跃 150",
            Self::MatchesOnly => "仅按场数",
        }
    }

    pub fn check(self, rank: &str, week: u32) -> Result<(), &'static str> {
        if rank.trim().is_empty() || rank.contains("未定级") {
            return Err("无法确认段位，已停止自动排位。");
        }
        if rank.contains("传说") || rank.contains("王者") {
            return Err("已达到传说或王者段位，已停止自动排位。");
        }
        match self {
            Self::Weekly100 if week >= 100 => Err("本周活跃已达 100，已停止自动排位。"),
            Self::Weekly150 if week >= 150 => Err("本周活跃已达 150，已停止自动排位。"),
            _ => Ok(()),
        }
    }
}

/// Original MyPura 2.0.1 weekly limit for callers using the default policy.
pub fn check_ranked_fairplay_guard(
    rank_label: Option<&str>,
    weekly_active: Option<u32>,
) -> Result<(), &'static str> {
    RankedGoal::default().check(
        rank_label.ok_or("无法确认段位，已停止自动排位。")?,
        weekly_active.ok_or("无法确认周活跃，已停止自动排位。")?,
    )
}

/// Validates a GuoBao / Guest Gift Bag share URL (`活动 -> 访客福袋`).
pub fn validate_gift_share_url(url: &str) -> Result<String, &'static str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("请粘贴官方活动生成的分享链接。");
    }
    if trimmed.len() > 2_048 {
        return Err("分享内容过长，请粘贴完整的官方活动链接。");
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("分享链接格式无效。");
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| "分享链接格式无效。")?;
    let host = parsed.domain().unwrap_or_default();
    if !(host == "100bt.com" || host.ends_with(".100bt.com"))
        || !parsed.username().is_empty() || parsed.password().is_some() || parsed.port().is_some()
    {
        return Err("请使用奥奇官网活动生成的分享链接。");
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    #[test]
    fn lineup_round_trip_keeps_slot_zero_and_rejects_collisions() {
        let spec = decode_formation_code("0:26:3300, 1:18:2400").unwrap();
        let copy = decode_formation_code(&encode_formation_code(&spec)).unwrap();
        assert_eq!(spec.slots, copy.slots);
        for invalid in ["0:26,9:18","1:26,1:18","10:31","3:2:x","1:0","1,2,3,4,5,6,7,8,9,10"] {
            assert!(decode_formation_code(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn share_links_require_the_actual_official_host() {
        assert!(validate_gift_share_url("https://aoqi.100bt.com/a").is_ok());
        for bad in ["https://100bt.com.example.org", "https://example.org/#100bt.com","https://user@100bt.com","http://not100bt.com/"] {
            assert!(validate_gift_share_url(bad).is_err());
        }
    }
}
