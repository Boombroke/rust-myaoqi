//! Battle replay parser, replay archive store, formation library, and
//! MyPura-parity strategy matcher for official Aoqi `1019_1_0` battle packets.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use aoqi_protocol::{
    BattleSummary, BattleTurnLine, FormationSpec, RawBattlePacket, StrategyConfig, TeamSurvival,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{atomic_write_bytes, atomic_write_json, AutomationError};

/// Default maximum number of saved replay JSON files retained by [`ReplayStore`].
pub const DEFAULT_MAX_REPLAYS: usize = 200;

/// Default filename used by [`FormationLibrary`] when anchored to a data directory.
pub const FORMATIONS_FILE_NAME: &str = "formations.json";

/// Parse a signed Aoqi damage delta string such as `"-3730644"` or a multi-hit
/// list `"-666318,-666318,-666318,-896429"` and return the total positive damage
/// dealt (strictly ignoring positive heals and zero values).
pub fn parse_damage_deltas(raw: Option<&str>) -> i64 {
    let Some(text) = raw else {
        return 0;
    };
    let mut total: i64 = 0;
    for token in text.split(',') {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = trimmed.parse::<i64>() {
            if val < 0 {
                total = total.saturating_add(val.saturating_neg());
            }
        }
    }
    total
}

/// Parse an official Aoqi battle replay JSON string (either direct
/// `{"_cmd":"1019_1_0","br":{...}}` or a SmartFox JSON envelope
/// `{"t":"xt","b":{"o":{"_cmd":"1019_1_0",...}}}`) and produce a [`BattleSummary`].
pub fn analyze_battle_json(raw_json: &str) -> Result<BattleSummary, AutomationError> {
    let cleaned = raw_json.trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        return Err(AutomationError::InvalidBattlePayload(
            "empty battle replay JSON".to_owned(),
        ));
    }

    let root: Value = serde_json::from_str(cleaned)?;
    let packet_value = if let Some(obj) = root.as_object() {
        if !obj.contains_key("br") && !obj.contains_key("_cmd") {
            if let Some(inner) = obj.get("b").and_then(|b| b.get("o")) {
                inner.clone()
            } else {
                root
            }
        } else {
            root
        }
    } else {
        return Err(AutomationError::InvalidBattlePayload(
            "battle replay JSON top level must be an object".to_owned(),
        ));
    };

    let pkt: RawBattlePacket = serde_json::from_value(packet_value)?;
    if pkt.br.is_none() || (!pkt.cmd.is_empty() && !pkt.cmd.starts_with("1019_")) {
        return Err(AutomationError::InvalidBattlePayload(format!(
            "missing battle record `br` or unrecognized command `{}`",
            pkt.cmd
        )));
    }

    Ok(analyze_battle_packet(&pkt))
}

/// Analyze a deserialized [`RawBattlePacket`] into a structured [`BattleSummary`].
pub fn analyze_battle_packet(pkt: &RawBattlePacket) -> BattleSummary {
    let br = pkt.br.as_ref();

    let battle_id = br.and_then(|r| r.bi).unwrap_or(0);
    let cmd = if pkt.cmd.is_empty() {
        "1019_1_0".to_owned()
    } else {
        pkt.cmd.clone()
    };
    let activity_id = pkt.ai;

    // Official Aoqi replays place `"win"` inside `br.win`, while some synthetic
    // or normalized wrappers place `"win"` at top level. Support both cleanly.
    let win_flag = pkt.win.or_else(|| {
        br.and_then(|r| r.extra.get("win"))
            .and_then(Value::as_i64)
    });

    let buff_pool_count = br
        .and_then(|r| r.abs.as_deref())
        .map(|abs| {
            abs.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .count()
        })
        .unwrap_or(0);

    let (mut player_a, mut player_b) = extract_frame_players(br);
    if player_a.is_empty() || player_b.is_empty() {
        let (fallback_a, fallback_b) = extract_team_players(br);
        if player_a.is_empty() {
            player_a = fallback_a;
        }
        if player_b.is_empty() {
            player_b = fallback_b;
        }
    }

    let frames = br.map(|r| r.fr.as_slice()).unwrap_or(&[]);
    let rounds = frames.len();

    let mut total_actions: usize = 0;
    let mut total_damage_dealt_a: i64 = 0;
    let mut total_damage_dealt_b: i64 = 0;
    let mut crit_hits: u32 = 0;
    let mut block_hits: u32 = 0;
    let mut turn_log = Vec::new();

    for (round_index, frame) in frames.iter().enumerate() {
        for action in &frame.rl {
            total_actions += 1;

            let actor_side = action.cti.unwrap_or(-1);
            let actor_owner = action
                .cpn
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| match actor_side {
                    0 => player_a.clone(),
                    1 => player_b.clone(),
                    _ => String::new(),
                });

            let mut targets_hit: usize = 0;
            let mut action_damage: i64 = 0;
            let mut had_crit = false;
            let mut had_block = false;

            for target in &action.trl {
                let is_hit = target.ishit.unwrap_or(false);
                let is_crit = target.iscr.unwrap_or(false);
                let is_block = target.isbl.unwrap_or(false);

                if is_crit {
                    crit_hits = crit_hits.saturating_add(1);
                    had_crit = true;
                }
                if is_block {
                    block_hits = block_hits.saturating_add(1);
                    had_block = true;
                }

                let target_damage = target
                    .tn
                    .as_ref()
                    .map(|tn| {
                        parse_damage_deltas(tn.att_hps.as_deref())
                            .saturating_add(parse_damage_deltas(tn.att_shps.as_deref()))
                    })
                    .unwrap_or(0);

                if is_hit || target_damage > 0 {
                    targets_hit += 1;
                }

                action_damage = action_damage.saturating_add(target_damage);
            }

            if actor_side == 0 {
                total_damage_dealt_a = total_damage_dealt_a.saturating_add(action_damage);
            } else if actor_side == 1 {
                total_damage_dealt_b = total_damage_dealt_b.saturating_add(action_damage);
            }

            turn_log.push(BattleTurnLine {
                round_index,
                actor_side,
                actor_owner,
                actor_id: action.cci,
                skill_id: action.si,
                targets_hit,
                total_damage: action_damage,
                had_crit,
                had_block,
            });
        }
    }

    let survival_a = br.and_then(|record| team_survival(record, 0));
    let survival_b = br.and_then(|record| team_survival(record, 1));
    // 222.json and 233.json both contain br.win=1 with no survivors on
    // team 0. Never read br.win as a player-relative success boolean.
    let victory_a = match (survival_a, survival_b, win_flag) {
        (Some(a), Some(b), Some(0)) if a.alive > 0 && b.alive == 0 => Some(true),
        (Some(a), Some(b), Some(1)) if a.alive == 0 && b.alive > 0 => Some(false),
        _ => None,
    };
    BattleSummary {
        battle_id,
        cmd,
        activity_id,
        player_a,
        player_b,
        rounds,
        total_actions,
        total_damage_dealt_a,
        total_damage_dealt_b,
        crit_hits,
        block_hits,
        win_flag,
        victory_a,
        survival_a,
        survival_b,
        buff_pool_count,
        turn_log,
    }
}

fn team_survival(record: &aoqi_protocol::RawBattleRecord, side: i32) -> Option<TeamSurvival> {
    let teams = record.extra.get("or")?.get("team")?.as_array()?;
    let mut roster = BTreeMap::new();
    for team in teams.iter().filter(|t| t.get("id").and_then(Value::as_i64) == Some(i64::from(side))) {
        for player in team.get("players")?.as_array()? {
            for unit in player.get("cts")?.as_array()? {
                let id = unit.get("id")?.as_i64()?;
                if roster.insert(id, None).is_some() {
                    // A duplicate id would conflate two units on the same side.
                    return None;
                }
            }
        }
    }
    if roster.is_empty() {
        return None;
    }
    // Initial cts.hp is not a final observation. Process updates in order so
    // resurrection and subsequent deaths replace earlier HP for the same unit.
    for action in record.fr.iter().flat_map(|frame| &frame.rl) {
        if action.cti == Some(side) {
            if let Some(hp) = action.cci.and_then(|id| roster.get_mut(&id)) {
                *hp = action.extra.get("cn").and_then(|n| n.get("ahp")).and_then(Value::as_i64);
            }
        }
        for target in &action.trl {
            if target.tti == Some(side) {
                if let Some(hp) = target.tci.and_then(|id| roster.get_mut(&id)) {
                    *hp = target.tn.as_ref().and_then(|node| node.ahp);
                }
            }
        }
    }
    let mut alive = 0;
    for hp in roster.values() {
        let hp = (*hp).filter(|hp| *hp >= 0)?;
        alive += usize::from(hp > 0);
    }
    Some(TeamSurvival { alive, total: roster.len() })
}

fn extract_frame_players(br: Option<&aoqi_protocol::RawBattleRecord>) -> (String, String) {
    let Some(record) = br else {
        return (String::new(), String::new());
    };
    let mut player_a = String::new();
    let mut player_b = String::new();
    for frame in &record.fr {
        if player_a.is_empty() {
            if let Some(pan) = frame.pan.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                player_a = pan.to_owned();
            }
        }
        if player_b.is_empty() {
            if let Some(pbn) = frame.pbn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                player_b = pbn.to_owned();
            }
        }
        if !player_a.is_empty() && !player_b.is_empty() {
            break;
        }
    }
    (player_a, player_b)
}

fn extract_team_players(br: Option<&aoqi_protocol::RawBattleRecord>) -> (String, String) {
    let Some(teams) = br
        .and_then(|r| r.extra.get("or"))
        .and_then(|or| or.get("team"))
        .and_then(Value::as_array)
    else {
        return (String::new(), String::new());
    };

    let mut player_a = String::new();
    let mut player_b = String::new();
    for team in teams {
        let id = team.get("id").and_then(Value::as_i64);
        let name = team
            .get("players")
            .and_then(Value::as_array)
            .and_then(|players| players.first())
            .and_then(|p| p.get("name").or_else(|| p.get("nn")))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        match id {
            Some(0) if player_a.is_empty() => player_a = name.to_owned(),
            Some(1) if player_b.is_empty() => player_b = name.to_owned(),
            _ => {}
        }
    }
    (player_a, player_b)
}

/// Metadata entry for a replay JSON file managed by [`ReplayStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub battle_id: Option<u64>,
    pub size_bytes: u64,
    pub modified_ms: u64,
}

/// Bounded local archive for official Aoqi battle replay `.json` files.
#[derive(Debug, Clone)]
pub struct ReplayStore {
    replays_dir: PathBuf,
    max_replays: usize,
}

impl ReplayStore {
    /// Create a replay store rooted at `replays_dir` with [`DEFAULT_MAX_REPLAYS`].
    pub fn new(replays_dir: impl Into<PathBuf>) -> Self {
        Self::with_max_replays(replays_dir, DEFAULT_MAX_REPLAYS)
    }

    /// Create a replay store with an explicit maximum file count cap (minimum 1).
    pub fn with_max_replays(replays_dir: impl Into<PathBuf>, max_replays: usize) -> Self {
        Self {
            replays_dir: replays_dir.into(),
            max_replays: max_replays.max(1),
        }
    }

    pub fn replays_dir(&self) -> &Path {
        &self.replays_dir
    }

    pub fn max_replays(&self) -> usize {
        self.max_replays
    }

    /// Save raw battle replay JSON to `<replays_dir>/<battle_id>.json` atomically
    /// and enforce the configured replay count cap.
    pub fn save_replay(&self, battle_id: u64, raw_json: &str) -> Result<PathBuf, AutomationError> {
        // Validate that payload is well-formed JSON before persisting.
        let cleaned = raw_json.trim_start_matches('\u{feff}').trim();
        let _: Value = serde_json::from_str(cleaned)?;

        fs::create_dir_all(&self.replays_dir)?;
        let target = self.replays_dir.join(format!("{battle_id}.json"));
        atomic_write_bytes(&target, cleaned.as_bytes())?;
        self.enforce_cap(Some(&target))?;
        Ok(target)
    }

    /// Analyze a battle replay JSON string, evaluate `matcher`, and persist it if
    /// matched and `auto_save_matched_replays` is enabled.
    pub fn save_if_matched(
        &self,
        raw_json: &str,
        matcher: &StrategyMatcher,
    ) -> Result<(BattleSummary, Option<PathBuf>), AutomationError> {
        let summary = analyze_battle_json(raw_json)?;
        let eval = matcher.evaluate(&summary);
        let saved = if eval.should_save_replay {
            Some(self.save_replay(summary.battle_id, raw_json)?)
        } else {
            None
        };
        Ok((summary, saved))
    }

    /// Import any external replay `.json` file (e.g. `222.json` or `233.json`),
    /// summarize it, and store it under `<replays_dir>/<battle_id>.json`.
    pub fn import_file(&self, src_path: &Path) -> Result<(PathBuf, BattleSummary), AutomationError> {
        let raw_json = fs::read_to_string(src_path)?;
        let summary = analyze_battle_json(&raw_json)?;
        let saved = self.save_replay(summary.battle_id, &raw_json)?;
        Ok((saved, summary))
    }

    /// List saved `.json` replay files in `replays_dir`, ordered newest first.
    pub fn list_replays(&self) -> Result<Vec<ReplayEntry>, AutomationError> {
        if !self.replays_dir.exists() {
            return Ok(Vec::new());
        }

        let mut entries = Vec::new();
        for item in fs::read_dir(&self.replays_dir)? {
            let entry = item?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_json = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("json"))
                .unwrap_or(false);
            if !is_json {
                continue;
            }

            let meta = entry.metadata()?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let battle_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok());
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
                .unwrap_or(0);

            entries.push(ReplayEntry {
                path,
                file_name,
                battle_id,
                size_bytes: meta.len(),
                modified_ms,
            });
        }

        entries.sort_by(|a, b| {
            b.modified_ms
                .cmp(&a.modified_ms)
                .then_with(|| b.file_name.cmp(&a.file_name))
        });
        Ok(entries)
    }

    /// Load and summarize any `.json` battle replay file on disk (either inside
    /// `replays_dir` or an external user-imported path such as `222.json`).
    pub fn load_and_summarize(&self, path: &Path) -> Result<BattleSummary, AutomationError> {
        Self::summarize_file(path)
    }

    /// Load and summarize a battle replay JSON file from any filesystem path.
    pub fn summarize_file(path: &Path) -> Result<BattleSummary, AutomationError> {
        let raw = fs::read_to_string(path)?;
        analyze_battle_json(&raw)
    }

    /// Delete a saved replay by `battle_id`. Returns `true` if a file was removed.
    pub fn delete_replay(&self, battle_id: u64) -> Result<bool, AutomationError> {
        let target = self.replays_dir.join(format!("{battle_id}.json"));
        if target.exists() {
            fs::remove_file(target)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn enforce_cap(&self, protected: Option<&Path>) -> Result<(), AutomationError> {
        let mut entries = self.list_replays()?;
        if entries.len() <= self.max_replays {
            return Ok(());
        }

        // Oldest first so we prune the oldest replays while never deleting the
        // file that was just written.
        entries.sort_by(|a, b| {
            a.modified_ms
                .cmp(&b.modified_ms)
                .then_with(|| a.file_name.cmp(&b.file_name))
        });

        let mut remaining = entries.len();
        for entry in entries {
            if remaining <= self.max_replays {
                break;
            }
            if protected.map(|p| p == entry.path).unwrap_or(false) {
                continue;
            }
            let _ = fs::remove_file(&entry.path);
            remaining = remaining.saturating_sub(1);
        }

        Ok(())
    }
}

/// Persistent collection of named [`FormationSpec`] presets stored in `formations.json`.
#[derive(Debug, Clone)]
pub struct FormationLibrary {
    file_path: PathBuf,
    formations: Vec<FormationSpec>,
}

impl FormationLibrary {
    /// Create a formation library backed by an explicit file path.
    pub fn new(file_path: impl Into<PathBuf>) -> Self {
        Self {
            file_path: file_path.into(),
            formations: Vec::new(),
        }
    }

    /// Create a formation library stored at `<data_dir>/formations.json`.
    pub fn in_dir(data_dir: impl AsRef<Path>) -> Self {
        Self::new(data_dir.as_ref().join(FORMATIONS_FILE_NAME))
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Load formations from disk. Returns `Ok(0)` when `formations.json` does not exist yet.
    pub fn load(&mut self) -> Result<usize, AutomationError> {
        if !self.file_path.exists() {
            self.formations.clear();
            return Ok(0);
        }
        let raw = fs::read_to_string(&self.file_path)?;
        let cleaned = raw.trim_start_matches('\u{feff}').trim();
        if cleaned.is_empty() {
            self.formations.clear();
            return Ok(0);
        }
        let loaded: Vec<FormationSpec> = serde_json::from_str(cleaned)?;
        self.formations = loaded;
        Ok(self.formations.len())
    }

    /// Persist all formations atomically to `formations.json`.
    pub fn save(&self) -> Result<(), AutomationError> {
        atomic_write_json(&self.file_path, &self.formations)
    }

    pub fn list(&self) -> &[FormationSpec] {
        &self.formations
    }

    pub fn len(&self) -> usize {
        self.formations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.formations.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&FormationSpec> {
        self.formations.iter().find(|f| f.name == name)
    }

    /// Add a formation or replace an existing formation with the same `name`.
    /// Returns `true` if inserted as new, `false` if updated in place.
    pub fn add(&mut self, spec: FormationSpec) -> bool {
        if let Some(existing) = self.formations.iter_mut().find(|f| f.name == spec.name) {
            *existing = spec;
            false
        } else {
            self.formations.push(spec);
            true
        }
    }

    /// Remove a formation by exact `name`.
    pub fn remove(&mut self, name: &str) -> Option<FormationSpec> {
        let pos = self.formations.iter().position(|f| f.name == name)?;
        Some(self.formations.remove(pos))
    }

    /// Import one formation JSON object or an array of [`FormationSpec`] objects,
    /// merging by `name`. Returns the number of imported entries.
    pub fn import_json(&mut self, raw_json: &str) -> Result<usize, AutomationError> {
        let cleaned = raw_json.trim_start_matches('\u{feff}').trim();
        let val: Value = serde_json::from_str(cleaned)?;
        let specs: Vec<FormationSpec> = match val {
            Value::Array(_) => serde_json::from_value(val)?,
            Value::Object(_) => vec![serde_json::from_value(val)?],
            _ => {
                return Err(AutomationError::InvalidConfig(
                    "formations import JSON must be an object or array".to_owned(),
                ))
            }
        };

        // Validate the whole batch before merging. Empty local drafts are allowed.
        for spec in &specs {
            if spec.name.trim().is_empty() {
                return Err(AutomationError::InvalidConfig("阵型名称不能为空".into()));
            }
            if !spec.slots.is_empty() {
                aoqi_protocol::validate_lineup(&spec.slots).map_err(AutomationError::InvalidConfig)?;
            }
        }
        let count = specs.len();
        for spec in specs {
            self.add(spec);
        }
        Ok(count)
    }

    /// Export all formations as pretty-printed JSON.
    pub fn export_json(&self) -> Result<String, AutomationError> {
        Ok(serde_json::to_string_pretty(&self.formations)?)
    }
}

/// Optional match criteria evaluated alongside [`StrategyConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyCriteria {
    /// Require a confirmed team A victory.
    pub win_only: bool,
    /// When non-empty, require `summary.activity_id` to match one of these IDs.
    pub activity_ids: Vec<i64>,
    /// Optional minimum frame/round count.
    pub min_rounds: Option<usize>,
    /// Optional minimum damage dealt by side A (`cti == 0`).
    pub min_damage_a: Option<i64>,
}

/// Detailed result of evaluating a battle summary against [`StrategyMatcher`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyMatchResult {
    pub matched: bool,
    pub should_save_replay: bool,
    pub reasons: Vec<String>,
}

/// Evaluates [`StrategyConfig`] exclusions and match criteria against a [`BattleSummary`]
/// to determine whether `auto_save_matched_replays` should persist the replay.
#[derive(Debug, Clone)]
pub struct StrategyMatcher {
    config: StrategyConfig,
    criteria: StrategyCriteria,
}

impl StrategyMatcher {
    pub fn new(config: StrategyConfig) -> Self {
        Self {
            config,
            criteria: StrategyCriteria::default(),
        }
    }

    pub fn with_criteria(mut self, criteria: StrategyCriteria) -> Self {
        self.criteria = criteria;
        self
    }

    pub fn win_only(mut self, enabled: bool) -> Self {
        self.criteria.win_only = enabled;
        self
    }

    pub fn activity_ids(mut self, ids: impl IntoIterator<Item = i64>) -> Self {
        self.criteria.activity_ids = ids.into_iter().collect();
        self
    }

    pub fn min_rounds(mut self, min_rounds: usize) -> Self {
        self.criteria.min_rounds = Some(min_rounds);
        self
    }

    pub fn min_damage_a(mut self, min_damage: i64) -> Self {
        self.criteria.min_damage_a = Some(min_damage);
        self
    }

    pub fn config(&self) -> &StrategyConfig {
        &self.config
    }

    pub fn criteria(&self) -> &StrategyCriteria {
        &self.criteria
    }

    /// Evaluate all exclusions and match criteria on `summary`.
    pub fn evaluate(&self, summary: &BattleSummary) -> StrategyMatchResult {
        let mut reasons = Vec::new();

        // 1. Evaluate `StrategyConfig.exclusions` (case-insensitive match against
        //    player names, command, battle/activity IDs, actor owners, and skill IDs).
        for raw_ex in &self.config.exclusions {
            let ex = raw_ex.trim();
            if ex.is_empty() {
                continue;
            }
            if matches_exclusion(summary, ex) {
                reasons.push(format!("excluded by rule `{ex}`"));
            }
        }

        // 2. Evaluate win-only criterion (explicit or encoded in `last_type`).
        let win_only = self.criteria.win_only
            || self
                .config
                .last_type
                .as_deref()
                .map(|t| {
                    let lower = t.trim().to_ascii_lowercase();
                    lower == "win_only" || lower == "win" || lower == "victory"
                })
                .unwrap_or(false);
        if win_only && summary.victory_a != Some(true) {
            reasons.push(format!(
                "win-only filter rejected win_flag={:?}",
                summary.win_flag
            ));
        }

        // 3. Evaluate activity-id filter (explicit list or `last_type = "activity:<id>"`).
        let mut allowed_activities = self.criteria.activity_ids.clone();
        if let Some(last_type) = self.config.last_type.as_deref() {
            if let Some(id_str) = last_type
                .trim()
                .strip_prefix("activity:")
                .or_else(|| last_type.trim().strip_prefix("ai:"))
            {
                if let Ok(id) = id_str.trim().parse::<i64>() {
                    if !allowed_activities.contains(&id) {
                        allowed_activities.push(id);
                    }
                }
            }
        }
        if !allowed_activities.is_empty() {
            let ok = summary
                .activity_id
                .map(|ai| allowed_activities.contains(&ai))
                .unwrap_or(false);
            if !ok {
                reasons.push(format!(
                    "activity_id={:?} not in allowed {:?}",
                    summary.activity_id, allowed_activities
                ));
            }
        }

        // 4. Optional minimum rounds & damage thresholds.
        if let Some(min_r) = self.criteria.min_rounds {
            if summary.rounds < min_r {
                reasons.push(format!("rounds {} < min_rounds {}", summary.rounds, min_r));
            }
        }
        if let Some(min_dmg) = self.criteria.min_damage_a {
            if summary.total_damage_dealt_a < min_dmg {
                reasons.push(format!(
                    "damage_a {} < min_damage_a {}",
                    summary.total_damage_dealt_a, min_dmg
                ));
            }
        }

        let matched = reasons.is_empty();
        let should_save_replay = matched && self.config.auto_save_matched_replays;
        if matched && !self.config.auto_save_matched_replays {
            reasons.push("auto_save_matched_replays is disabled".to_owned());
        }

        StrategyMatchResult {
            matched,
            should_save_replay,
            reasons,
        }
    }

    /// Convenience predicate returning `true` when the replay matched and should
    /// be auto-saved.
    pub fn should_save(&self, summary: &BattleSummary) -> bool {
        self.evaluate(summary).should_save_replay
    }
}

fn matches_exclusion(summary: &BattleSummary, exclusion: &str) -> bool {
    let needle = exclusion.to_ascii_lowercase();

    if summary.player_a.to_ascii_lowercase().contains(&needle)
        || summary.player_b.to_ascii_lowercase().contains(&needle)
        || summary.cmd.to_ascii_lowercase().contains(&needle)
    {
        return true;
    }

    if summary.battle_id.to_string() == exclusion {
        return true;
    }

    if let Some(ai) = summary.activity_id {
        if ai.to_string() == exclusion || format!("activity:{ai}").eq_ignore_ascii_case(exclusion) {
            return true;
        }
    }

    for turn in &summary.turn_log {
        if turn.actor_owner.to_ascii_lowercase().contains(&needle) {
            return true;
        }
        if let Some(actor_id) = turn.actor_id {
            if actor_id.to_string() == exclusion {
                return true;
            }
        }
        if let Some(skill_id) = turn.skill_id {
            if skill_id.to_string() == exclusion {
                return true;
            }
        }
    }

    false
}
