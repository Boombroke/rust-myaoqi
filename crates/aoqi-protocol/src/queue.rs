use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Grind action primitives aligned with MyPura (`grind.prepare/run/reset/return/suicide/preset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrindAction {
    Prepare,
    Run,
    Reset,
    Return,
    Suicide,
    Preset,
}

impl GrindAction {
    pub const ALL: [Self; 6] = [
        Self::Prepare,
        Self::Run,
        Self::Reset,
        Self::Return,
        Self::Suicide,
        Self::Preset,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Prepare => "战前准备",
            Self::Run => "常规挑战",
            Self::Reset => "重置进度",
            Self::Return => "回到挑战界面",
            Self::Suicide => "一键送死",
            Self::Preset => "攻略预设",
        }
    }
}

/// MyPura 2.0.1 smart stop condition for each grind queue stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QueueStopCondition {
    /// 刷满指定次数后进入下一阶段
    #[default]
    RepeatCount,
    /// 不限次数，持续刷取直至手动停止
    Unlimited,
    /// 胜利即停，首胜立即切入下一阶段
    OnWin,
    /// 存活条件（例如全活 / 全死 / 自定义存活表达式）
    AliveExpr,
    /// 特征条件（例如伤害/暴击/回合匹配表达式）
    TraitExpr,
    /// 掉落/获得指定物品即停
    OnDropItem,
}

impl QueueStopCondition {
    pub const ALL: [Self; 6] = [
        Self::RepeatCount,
        Self::Unlimited,
        Self::OnWin,
        Self::AliveExpr,
        Self::TraitExpr,
        Self::OnDropItem,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::RepeatCount => "刷满次数",
            Self::Unlimited => "不限次数",
            Self::OnWin => "胜利即停",
            Self::AliveExpr => "存活条件",
            Self::TraitExpr => "特征条件",
            Self::OnDropItem => "目标库存增加",
        }
    }
}

/// Live outbound packet recording mode for MyPura-style "录制常规 / 录制重置".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PacketRecordMode {
    #[default]
    Idle,
    /// Recording the next outbound gameplay Xt packet into the selected stage.
    NormalChallenge(usize),
    /// Recording the next outbound reset Xt packet into the selected stage.
    ResetAction(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueStage {
    pub id: String,
    pub name: String,
    pub action: GrindAction,
    pub target_code: String,
    pub repeat: u32,
    pub max_failures: u32,
    pub cooldown_ms: u64,
    pub enabled: bool,
    #[serde(default)]
    pub formation_name: Option<String>,
    #[serde(default)]
    pub stop_on_win: bool,
    #[serde(default)]
    pub stop_condition: QueueStopCondition,
    #[serde(default)]
    pub condition_expr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_ext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_params: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_ext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_params: Option<Value>,
}

impl QueueStage {
    pub fn new(name: impl Into<String>, action: GrindAction, target_code: impl Into<String>) -> Self {
        let name = name.into();
        let target_code = target_code.into();
        Self {
            id: format!("stage-{}", target_code.replace(' ', "_")),
            name,
            action,
            target_code,
            repeat: 5,
            max_failures: 3,
            cooldown_ms: 800,
            enabled: true,
            formation_name: None,
            stop_on_win: false,
            stop_condition: QueueStopCondition::RepeatCount,
            condition_expr: String::new(),
            recorded_ext: None,
            recorded_cmd: None,
            recorded_params: None,
            reset_ext: None,
            reset_cmd: None,
            reset_params: None,
        }
    }

    /// Returns the effective stop condition, honoring legacy `stop_on_win = true`.
    pub fn effective_stop_condition(&self) -> QueueStopCondition {
        if self.stop_condition == QueueStopCondition::RepeatCount && self.stop_on_win {
            QueueStopCondition::OnWin
        } else {
            self.stop_condition
        }
    }

    /// Returns `"Ext/Cmd"` when this stage has a live-recorded challenge packet.
    pub fn recorded_summary(&self) -> Option<String> {
        match (&self.recorded_ext, &self.recorded_cmd) {
            (Some(ext), Some(cmd)) if !ext.is_empty() && !cmd.is_empty() => {
                Some(format!("{ext}/{cmd}"))
            }
            _ => None,
        }
    }
}

/// Complete MyPura 2.0.1 `queue` settings block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueConfig {
    pub stages: Vec<QueueStage>,
    /// 挂机（无窗口）: Drop Flash GPU rendering to 0 FPS during unattended queue execution.
    pub headless: bool,
    /// 系统提示: Show Windows desktop notification when queue finishes or pauses on error.
    pub notify: bool,
    /// 语音提示: Speak status via Windows SAPI voice synthesis when queue finishes.
    pub speak: bool,
    pub warned: bool,
    /// Check before each run. Spending always needs a separate confirmation.
    pub auto_ride_charge: bool,
    /// Optional ceiling in material batches. The queue still requires a fresh per-run confirmation.
    pub ride_refill_limit: u32,
    /// Zero is intentionally unconfigured for imported presets.
    pub ride_id: u32,
    /// 医院回血 (`hospital`)
    pub hospital_heal: bool,
    /// 一键送死间隔 (ms)
    pub suicide_interval_ms: u64,
    /// 指定送死宠物编号 (0 = 不指定，按阵型原样送死)
    pub suicide_pet_id: u32,
}

impl QueueConfig {
    /// Isolate a selected stage without mutating the editable multi-stage list.
    pub fn single_stage(&self, index: usize) -> Option<Self> {
        let mut stage = self.stages.get(index)?.clone();
        stage.enabled = true;
        Some(Self { stages: vec![stage], ..self.clone() })
    }
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            stages: vec![QueueStage::new("我的挑战", GrindAction::Run, "")],
            headless: false,
            notify: true,
            speak: false,
            warned: false,
            auto_ride_charge: false,
            ride_refill_limit: 0,
            ride_id: 0,
            hospital_heal: false,
            suicide_interval_ms: 800,
            suicide_pet_id: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QueueRunState {
    #[default]
    Idle,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl QueueRunState {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Running => "刷关中",
            Self::Paused => "已暂停",
            Self::Completed => "已完成",
            Self::Failed => "异常暂停",
            Self::Cancelled => "已取消",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueRuntimeSnapshot {
    pub state: QueueRunState,
    pub current_stage_index: usize,
    pub current_stage_name: Option<String>,
    pub current_repeat: u32,
    pub target_repeat: u32,
    pub total_runs: u32,
    pub total_wins: u32,
    pub consecutive_failures: u32,
    pub headless_active: bool,
    #[serde(default)]
    pub ride_id: Option<u32>,
    pub last_message: String,
    pub recovered_from_checkpoint: bool,
}
