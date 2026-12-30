use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// MyPura `strategy` settings block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyConfig {
    pub last_type: Option<String>,
    pub last_name: String,
    pub sort: i32,
    pub exclusions: Vec<String>,
    pub auto_save_matched_replays: bool,
}

impl Default for StrategyConfig {
    fn default() -> Self {
        Self {
            last_type: None,
            last_name: String::new(),
            sort: 0,
            exclusions: Vec::new(),
            auto_save_matched_replays: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormationSlot {
    pub slot_index: u8,
    pub pet_id: u32,
    pub pet_name: String,
    pub power: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormationSpec {
    pub name: String,
    pub tag: String,
    pub slots: Vec<FormationSlot>,
    pub notes: String,
}

/// Raw battle replay schema matching official Aoqi `222.json` / `233.json`
/// (`_cmd: "1019_1_0"`, `br.fr`, `br.bi`, `br.abs`, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawBattlePacket {
    #[serde(rename = "_cmd", default)]
    pub cmd: String,
    #[serde(default)]
    pub ai: Option<i64>,
    #[serde(default)]
    pub win: Option<i64>,
    #[serde(default)]
    pub br: Option<RawBattleRecord>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawBattleRecord {
    #[serde(default)]
    pub abs: Option<String>,
    #[serde(default)]
    pub bi: Option<u64>,
    #[serde(default)]
    pub fr: Vec<RawBattleFrame>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawBattleFrame {
    #[serde(default)]
    pub bfn: Option<u32>,
    #[serde(default)]
    pub isf: Option<bool>,
    #[serde(default)]
    pub pan: Option<String>,
    #[serde(default)]
    pub pbn: Option<String>,
    #[serde(default)]
    pub rl: Vec<RawBattleAction>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawBattleAction {
    #[serde(default)]
    pub cci: Option<i64>,
    #[serde(default)]
    pub cpi: Option<i64>,
    #[serde(default)]
    pub cpn: Option<String>,
    #[serde(default)]
    pub cti: Option<i32>,
    #[serde(default)]
    pub si: Option<i64>,
    #[serde(default)]
    pub pr: Option<i32>,
    #[serde(default)]
    pub epbi: Option<i64>,
    #[serde(default)]
    pub seqa: Vec<i64>,
    #[serde(default)]
    pub seqb: Vec<i64>,
    #[serde(default)]
    pub trl: Vec<RawTargetResult>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawTargetResult {
    #[serde(default)]
    pub tci: Option<i64>,
    #[serde(default)]
    pub tpi: Option<i64>,
    #[serde(default)]
    pub tpn: Option<String>,
    #[serde(default)]
    pub tti: Option<i32>,
    #[serde(default)]
    pub ishit: Option<bool>,
    #[serde(default)]
    pub iscr: Option<bool>,
    #[serde(default)]
    pub isbl: Option<bool>,
    #[serde(default)]
    pub tn: Option<RawTargetNode>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawTargetNode {
    #[serde(default)]
    pub ahp: Option<i64>,
    #[serde(default)]
    pub ashp: Option<i64>,
    #[serde(default)]
    pub avg: Option<i64>,
    #[serde(default)]
    pub att_hps: Option<String>,
    #[serde(default)]
    pub att_shps: Option<String>,
    #[serde(default)]
    pub ad_bfs: Option<String>,
    #[serde(default)]
    pub bd_bfs: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Last observed HP for every member of the initial team, excluding summons.
/// A partial observation is represented by None on BattleSummary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSurvival {
    pub alive: usize,
    pub total: usize,
}

/// High-level analyzed summary of an Aoqi battle replay, displayed in the UI
/// Battle Inspector and used by the strategy matcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BattleSummary {
    pub battle_id: u64,
    pub cmd: String,
    pub activity_id: Option<i64>,
    pub player_a: String,
    pub player_b: String,
    /// Historical name for br.fr.len(), including empty replay fragments.
    pub rounds: usize,
    pub total_actions: usize,
    pub total_damage_dealt_a: i64,
    pub total_damage_dealt_b: i64,
    pub crit_hits: u32,
    pub block_hits: u32,
    pub win_flag: Option<i64>,
    /// Raw win codes are not necessarily player-relative. Only populated when
    /// the result agrees with the final HP of both teams.
    #[serde(default)]
    pub victory_a: Option<bool>,
    #[serde(default)]
    pub survival_a: Option<TeamSurvival>,
    #[serde(default)]
    pub survival_b: Option<TeamSurvival>,
    pub buff_pool_count: usize,
    pub turn_log: Vec<BattleTurnLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BattleTurnLine {
    pub round_index: usize,
    pub actor_side: i32,
    pub actor_owner: String,
    pub actor_id: Option<i64>,
    pub skill_id: Option<i64>,
    pub targets_hit: usize,
    pub total_damage: i64,
    pub had_crit: bool,
    pub had_block: bool,
}
