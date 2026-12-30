//! Read-only live world state tracker (`WorldStateStore`) consuming observed
//! Aoqi SmartFox [`XtPacket`] streams and maintaining [`WorldSnapshot`].

use std::collections::VecDeque;

use aoqi_protocol::{
    classify_resource_name, lookup_mypura_item, AllianceMemberPower, BattleSummary,
    CultivationCheckEntry, FormationSlot, FormationSpec, MailItem, RawBattlePacket,
    ResourceChangeEntry, TaskItem, WorldSnapshot, XtPacket, FORMATION_TYPE_PRESETS,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::battle_analyzer::analyze_battle_packet;

/// Maximum number of tasks retained in [`WorldSnapshot::tasks`] (bounded 24h soak cap).
pub const MAX_WORLD_TASKS: usize = 512;

/// Maximum number of mails retained in [`WorldSnapshot::mails`] (bounded 24h soak cap).
pub const MAX_WORLD_MAILS: usize = 512;

/// Maximum number of material/resource entries retained in [`WorldSnapshot::materials`].
pub const MAX_WORLD_MATERIALS: usize = 512;

/// Maximum number of resource change entries retained in [`WorldSnapshot::material_changes`].
pub const MAX_MATERIAL_CHANGES: usize = 200;

/// Structured arena status parsed from `ArenaExtension` (`16_24_A` / `16_24_V` / `16_24_K`)
/// or `RobMedalArenaExtension` (`60_1` / `60_2`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArenaInfo {
    pub rank: Option<u32>,
    pub score: Option<u32>,
    pub remaining_chances: Option<u32>,
    pub wins: Option<u32>,
    pub season: Option<u32>,
    pub updated_at_ms: u64,
}

/// Structured sign-in status parsed from `SignInExtension` (`39_0`..`39_5`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInInfo {
    pub signed_today: Option<bool>,
    pub sign_days: Option<u32>,
    pub gift_claimed: Option<bool>,
    pub updated_at_ms: u64,
}

/// Classification of what domain a packet updated in [`WorldStateStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldUpdateKind {
    Tasks,
    DailyActive,
    Mails,
    Arena,
    Battle,
    InventoryOrPlayer,
    Ignored,
}

/// Read-only live world state store updated solely from observed game packets.
/// All internal collections (`tasks`, `mails`, `materials`) are strictly bounded
/// to prevent unbounded memory growth during 24-hour unattended soak runs.
#[derive(Debug, Clone, Default)]
pub struct WorldStateStore {
    snapshot: WorldSnapshot,
    arena: Option<ArenaInfo>,
    sign_in: Option<SignInInfo>,
    live_formation: Option<FormationSpec>,
    material_order: VecDeque<String>,
    // Only inbound inventory balances can satisfy an inventory-increase stop.
    // Pair the count with a sequence number, even for unchanged balances.
    inventory_samples: std::collections::BTreeMap<String, (u64, u64)>,
    packets_observed: u64,
    last_packet_ms: u64,
}

impl WorldStateStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn inventory_sample(&self, key: &str) -> Option<(u64, u64)> {
        self.inventory_samples.get(key).copied()
    }

    /// Consume a server packet. Outbound commands are not evidence of game state.
    pub fn observe_packet(&mut self, pkt: &XtPacket) -> WorldUpdateKind {
        if pkt.direction != aoqi_protocol::PacketDirection::Inbound {
            return WorldUpdateKind::Ignored;
        }
        self.packets_observed = self.packets_observed.saturating_add(1);
        self.last_packet_ms = pkt.timestamp_ms;

        let payload = unwrap_payload_object(&pkt.params);

        // Query results for another player, shop listings and chat attachments
        // must never mutate this player's inventory, identity or stop criteria.
        if let Some(obj) = payload {
            if crate::daily::is_rejected(obj) { return WorldUpdateKind::Ignored; }
            if pkt.cmd == "query_player_info" {
                self.snapshot.queried_player = read_string(obj,&["duoduoId","did","ddid"])
                    .zip(read_string(obj,&["name","nickname","nickName"]));
                return WorldUpdateKind::InventoryOrPlayer;
            }
            if pkt.cmd == "ride_list" {
                if let Some(list)=obj.get("rides").and_then(Value::as_array) {
                    self.snapshot.rides=list.iter().filter_map(Value::as_object)
                        .filter_map(|e| Some((read_u32(e,&["ride_id","id"])?, read_u32(e,&["charges","remaining"])?)))
                        .take(500).collect();
                }
                return WorldUpdateKind::InventoryOrPlayer;
            }
            if pkt.ext.to_ascii_lowercase().contains("chat") { return WorldUpdateKind::Ignored; }
            if let Some(shop) = aoqi_protocol::ExchangeShopId::ALL.iter().copied().find(|shop| {
                let (ext, query, _) = shop.xt_extension_and_query();
                pkt.ext == ext && pkt.cmd == query
            }) {
                if let Some(items) = obj.get("goods").or_else(||obj.get("items")).and_then(Value::as_array) {
                    self.snapshot.shop_offers.retain(|offer| offer.shop != shop);
                    for item in items.iter().filter_map(Value::as_object).take(200) {
                        let (Some(item_id),Some(price),Some(remaining)) = (
                            read_u32(item,&["item_id","id"]),read_u32(item,&["price"]),read_u32(item,&["remaining"])
                        ) else {continue;};
                        if aoqi_protocol::SHOP_CATALOG_ITEMS.iter().any(|entry| entry.shop==shop && entry.id==item_id
                            && item.get("name").and_then(Value::as_str)==Some(entry.name)
                            && item.get("currency").and_then(Value::as_str)==Some(shop.currency_label_zh())) {
                            self.snapshot.shop_offers.push(aoqi_protocol::ShopOffer {
                                shop,item_id,price,remaining,observed_ms:pkt.timestamp_ms,
                            });
                        }
                    }
                    return WorldUpdateKind::InventoryOrPlayer;
                }
            }
        }

        // Always passively harvest player currency/login/materials hints if present.
        let mut touched_misc = false;
        if let Some(obj) = payload {
            touched_misc |= self.harvest_player_fields(obj);
            touched_misc |= self.harvest_materials_fields(obj);
        }
        // Any valid live inbound game server Xt/AMF3 packet proves the TCP game session is active.
        if pkt.direction == aoqi_protocol::PacketDirection::Inbound
            && !pkt.cmd.is_empty()
            && !self.snapshot.player.logged_in
            && (pkt.cmd == "login_ack"
                || pkt.cmd.contains('_')
                || payload.is_some_and(|o| {
                    o.contains_key("lastLoginTime")
                        || o.contains_key("firstLogin")
                        || o.contains_key("_cmd")
                }))
        {
            self.snapshot.player.logged_in = true;
            touched_misc = true;
        }

        // Dispatch by official Aoqi command & extension names.
        if pkt.cmd == "1019_1_0" || pkt.cmd.starts_with("1019_") {
            if let Some(raw_val) = unwrap_battle_value(&pkt.params) {
                if let Ok(raw_pkt) = serde_json::from_value::<RawBattlePacket>(raw_val.clone()) {
                    if raw_pkt.br.is_some() {
                        let summary = analyze_battle_packet(&raw_pkt);
                        self.snapshot.last_battle = Some(summary);
                        self.snapshot.player.fighting = false;
                        return WorldUpdateKind::Battle;
                    }
                    if pkt.cmd == "1019_1_0" {
                        self.snapshot.player.fighting = false;
                        if let Some(compact) = synthesize_compact_battle_summary(&raw_pkt, raw_val) {
                            self.snapshot.last_battle = Some(compact);
                        }
                        return WorldUpdateKind::Battle;
                    }
                }
            }
            if pkt.cmd == "1019_1_0" {
                self.snapshot.player.fighting = false;
                return WorldUpdateKind::Battle;
            }
        }

        if pkt.ext == "SignInExtension"
            || matches!(
                pkt.cmd.as_str(),
                "39_0" | "39_1" | "39_2" | "39_3" | "39_4" | "39_5"
            )
        {
            if let Some(obj) = payload {
                if self.apply_sign_in_packet(&pkt.cmd, obj, pkt.timestamp_ms) {
                    return WorldUpdateKind::DailyActive;
                }
            }
        }

        if pkt.ext == "DailyTaskExtension"
            || matches!(pkt.cmd.as_str(), "67_1" | "67_2" | "67_3" | "67_4" | "67_5")
        {
            if let Some(obj) = payload {
                if let Some(kind) = self.apply_daily_task_packet(&pkt.cmd, obj) {
                    return kind;
                }
            }
        }

        // Requests and 6_2 acknowledgements often contain only the ID. They
        // must not erase the last authoritative task state.
        if pkt.direction == aoqi_protocol::PacketDirection::Inbound
            && pkt.ext == "TaskExtension" && matches!(pkt.cmd.as_str(), "6_0" | "6_4") {
            if let Some(obj) = payload {
                if self.apply_task_packet(&pkt.cmd, obj) {
                    return WorldUpdateKind::Tasks;
                }
            }
        }

        if pkt.ext == "TimelinessActExtension"
            || pkt.cmd == "1008_20170623_dt_0"
            || pkt.cmd == "1008_20170623_dt_3"
            || pkt.cmd.starts_with("1008_20170623_dt_")
        {
            if let Some(obj) = payload {
                if self.apply_daily_active_packet(obj) {
                    return WorldUpdateKind::DailyActive;
                }
            }
        }

        if pkt.ext == "MailBoxExtension"
            || matches!(
                pkt.cmd.as_str(),
                "62_1" | "62_2" | "62_4" | "62_5" | "62_6" | "62_A"
            )
        {
            if let Some(obj) = payload {
                if self.apply_mail_packet(&pkt.cmd, obj) {
                    return WorldUpdateKind::Mails;
                }
            }
        }

        if pkt.ext == "ArenaExtension"
            || pkt.ext == "RobMedalArenaExtension"
            || pkt.cmd.starts_with("16_24_")
            || pkt.cmd == "60_1"
            || pkt.cmd == "60_2"
        {
            if let Some(obj) = payload {
                if self.apply_arena_packet(obj, pkt.timestamp_ms) {
                    return WorldUpdateKind::Arena;
                }
            }
        }

        if pkt.ext == "PJXExtension" && pkt.cmd == "2_2_10" {
            let next = formation_from_reply(pkt);
            if self.live_formation != next {
                self.snapshot.cultivation_results.clear();
            }
            self.live_formation = next;
            touched_misc = true;
        }

        if pkt.ext == "LeagueExtension" || pkt.cmd.starts_with("league_") {
            if let Some(obj) = payload {
                if self.apply_league_packet(obj) {
                    return WorldUpdateKind::InventoryOrPlayer;
                }
            }
        }

        if pkt.ext == "UserExtension" {
            if let Some(obj) = payload {
                if self.apply_user_packet(obj) || touched_misc {
                    return WorldUpdateKind::InventoryOrPlayer;
                }
            }
        }

        if touched_misc {
            WorldUpdateKind::InventoryOrPlayer
        } else {
            WorldUpdateKind::Ignored
        }
    }

    pub(crate) fn tasks(&self) -> &[TaskItem] {
        &self.snapshot.tasks
    }

    pub(crate) fn take_shop_offer(&mut self, item:&aoqi_protocol::ShopCatalogItem, count:u32, now:u64) -> bool {
        let valid=self.snapshot.shop_offers.iter().any(|offer| offer.matches(item,count,now));
        self.snapshot.shop_offers.retain(|offer| offer.shop!=item.shop || offer.item_id!=item.id);
        valid
    }

    pub fn snapshot(&self) -> WorldSnapshot {
        self.snapshot.clone()
    }

    pub fn arena_info(&self) -> Option<&ArenaInfo> {
        self.arena.as_ref()
    }

    pub fn sign_in_info(&self) -> Option<&SignInInfo> {
        self.sign_in.as_ref()
    }

    pub fn live_formation(&self) -> Option<&FormationSpec> {
        self.live_formation.as_ref()
    }

    pub fn packets_observed(&self) -> u64 {
        self.packets_observed
    }

    pub fn last_packet_ms(&self) -> u64 {
        self.last_packet_ms
    }

    pub fn clear_material_changes(&mut self) {
        self.snapshot.material_changes.clear();
    }

    pub fn set_cultivation_results(&mut self, entries: Vec<CultivationCheckEntry>) {
        self.snapshot.cultivation_results = entries;
    }

    /// Exports resource change logs in exact MyPura CSV schema (`时间,资源名称,变动数量`).
    pub fn export_material_changes_csv(&self) -> String {
        let mut out = String::from("\u{feff}时间,资源名称,变动数量,当前持有\n");
        for entry in &self.snapshot.material_changes {
            let mut safe_name = entry.item_name.clone();
            if safe_name.trim_start().starts_with(['=', '+', '-', '@']) {
                safe_name.insert(0, '\'');
            }
            if safe_name.contains([',', '"', '\n', '\r']) {
                safe_name = format!("\"{}\"", safe_name.replace('"', "\"\""));
            }
            out.push_str(&format!(
                "{},{},{:+},{}\n",
                entry.time_label, safe_name, entry.delta, entry.balance
            ));
        }
        out
    }

    fn enforce_task_cap(&mut self) {
        if self.snapshot.tasks.len() > MAX_WORLD_TASKS {
            let excess = self.snapshot.tasks.len() - MAX_WORLD_TASKS;
            self.snapshot.tasks.drain(0..excess);
        }
    }

    fn enforce_mail_cap(&mut self) {
        if self.snapshot.mails.len() > MAX_WORLD_MAILS {
            let excess = self.snapshot.mails.len() - MAX_WORLD_MAILS;
            self.snapshot.mails.drain(0..excess);
        }
    }

    fn insert_material(&mut self, key: String, value: u64) {
        let prev = self.snapshot.materials.get(&key).copied();
        if let Some(old_val) = prev {
            if old_val != value && !key.starts_with("arena_") && key != "mail_unread" {
                let delta = (value as i128 - old_val as i128)
                    .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
                let ts = self.last_packet_ms;
                let secs = (ts / 1000) % 86_400;
                let hh = (secs / 3600 + 8) % 24;
                let mm = (secs % 3600) / 60;
                let ss = secs % 60;
                self.snapshot.material_changes.push(ResourceChangeEntry {
                    timestamp_ms: ts,
                    time_label: format!("{hh:02}:{mm:02}:{ss:02}"),
                    item_name: key.clone(),
                    category: classify_resource_name(&key),
                    delta,
                    balance: value,
                });
                if self.snapshot.material_changes.len() > MAX_MATERIAL_CHANGES {
                    let excess = self.snapshot.material_changes.len() - MAX_MATERIAL_CHANGES;
                    self.snapshot.material_changes.drain(0..excess);
                }
            }
            self.snapshot.materials.insert(key, value);
            return;
        }
        while self.snapshot.materials.len() >= MAX_WORLD_MATERIALS {
            let evicted = loop {
                match self.material_order.pop_front() {
                    Some(oldest) => {
                        if self.snapshot.materials.remove(&oldest).is_some() {
                            self.inventory_samples.remove(&oldest);
                            break true;
                        }
                    }
                    None => break false,
                }
            };
            if !evicted {
                let Some(first_key) = self.snapshot.materials.keys().next().cloned() else {
                    break;
                };
                self.snapshot.materials.remove(&first_key);
                self.inventory_samples.remove(&first_key);
            }
        }
        self.snapshot.materials.insert(key.clone(), value);
        self.material_order.push_back(key);
    }

    fn apply_league_packet(&mut self, obj: &Map<String, Value>) -> bool {
        let arr = obj
            .get("members")
            .or_else(|| obj.get("memberList"))
            .or_else(|| obj.get("list"))
            .or_else(|| obj.get("ml"))
            .and_then(Value::as_array);
        let Some(arr) = arr else {
            return false;
        };
        let mut members = Vec::new();
        for item in arr {
            let Some(m) = item.as_object() else {
                continue;
            };
            let name = read_string(m, &["name", "nick", "nickName", "userName", "memberName"])
                .unwrap_or_else(|| "联盟成员".to_owned());
            let duoduo_id =
                read_string(m, &["duoduoId", "ddid", "uid", "id"]).unwrap_or_default();
            let total_power = read_u64(
                m,
                &["totalPower", "power", "combatPower", "fc", "fight", "zl"],
            )
            .unwrap_or(0);
            members.push(AllianceMemberPower {
                rank: 0,
                name,
                duoduo_id,
                total_power,
            });
        }
        if members.is_empty() {
            return false;
        }
        members.sort_by(|a, b| b.total_power.cmp(&a.total_power));
        for (i, m) in members.iter_mut().enumerate() {
            m.rank = (i + 1) as u32;
        }
        members.truncate(200);
        self.snapshot.alliance_members = members;
        true
    }

    fn apply_sign_in_packet(
        &mut self,
        cmd: &str,
        obj: &Map<String, Value>,
        timestamp_ms: u64,
    ) -> bool {
        let source = obj
            .get("data")
            .or_else(|| obj.get("info"))
            .and_then(Value::as_object)
            .unwrap_or(obj);

        let mut signed_today = read_bool(
            source,
            &[
                "signed",
                "signed_today",
                "signedToday",
                "isSigned",
                "isSign",
                "hasSigned",
                "todaySign",
                "signState",
            ],
        );
        let sign_days = read_u32(
            source,
            &[
                "sign_days",
                "signDays",
                "totalDays",
                "signCount",
                "sign_count",
                "continueDays",
                "streak",
                "days",
                "day",
            ],
        );
        let mut gift_claimed = read_bool(
            source,
            &[
                "gift_claimed",
                "giftClaimed",
                "bagClaimed",
                "rewardClaimed",
                "boxClaimed",
                "giftState",
            ],
        );

        let ack_ok = read_bool(source, &["ok", "success"]).unwrap_or(false)
            || read_i64(source, &["ret", "code", "errCode"]) == Some(0);
        if signed_today.is_none() && cmd == "39_1" && (ack_ok || source.is_empty()) {
            signed_today = Some(true);
        }
        if gift_claimed.is_none() && cmd == "39_2" && (ack_ok || source.is_empty()) {
            gift_claimed = Some(true);
        }

        let points_touched = self.apply_daily_active_packet(source);

        if signed_today.is_none()
            && sign_days.is_none()
            && gift_claimed.is_none()
            && !points_touched
            && !ack_ok
        {
            return false;
        }

        let info = self.sign_in.get_or_insert_with(SignInInfo::default);
        if let Some(v) = signed_today {
            info.signed_today = Some(v);
        }
        if let Some(v) = sign_days {
            info.sign_days = Some(v);
        }
        if let Some(v) = gift_claimed {
            info.gift_claimed = Some(v);
        }
        info.updated_at_ms = timestamp_ms;

        if let Some(v) = signed_today {
            self.insert_material("sign_in_signed_today".to_owned(), u64::from(v));
        }
        if let Some(v) = sign_days {
            self.insert_material("sign_in_days".to_owned(), u64::from(v));
        }
        if let Some(v) = gift_claimed {
            self.insert_material("sign_in_gift_claimed".to_owned(), u64::from(v));
        }
        true
    }

    fn apply_daily_task_packet(
        &mut self,
        cmd: &str,
        obj: &Map<String, Value>,
    ) -> Option<WorldUpdateKind> {
        let source = obj
            .get("info")
            .and_then(Value::as_object)
            .unwrap_or(obj);

        let mut updated_daily = self.apply_daily_active_packet(source);
        let mut updated_tasks = false;

        if let Some(arr) = source
            .get("dailyTasks")
            .or_else(|| source.get("tasks"))
            .or_else(|| source.get("list"))
            .or_else(|| source.get("tl"))
            .or_else(|| source.get("data"))
            .and_then(Value::as_array)
        {
            for task in arr.iter().filter_map(parse_task_item) {
                self.upsert_task(task);
                updated_tasks = true;
            }
        } else if let Some(task) = source
            .get("task")
            .and_then(parse_task_item)
            .or_else(|| parse_task_item(&Value::Object(source.clone())))
        {
            self.upsert_task(task);
            updated_tasks = true;
        }

        if let Some(finished) = read_u64(
            source,
            &[
                "finishedNum",
                "finished_num",
                "doneCount",
                "done_count",
                "finished",
            ],
        ) {
            self.insert_material("daily_task_finished".to_owned(), finished);
            updated_daily = true;
        }
        if let Some(sweeps) = read_u64(
            source,
            &[
                "sweepCount",
                "sweep_count",
                "leftSweep",
                "left_sweep",
                "leftCount",
                "left_count",
            ],
        ) {
            self.insert_material("daily_task_sweep_left".to_owned(), sweeps);
            updated_daily = true;
        }
        if cmd == "67_5"
            && (read_bool(source, &["ok", "success", "claimed", "claim_all"]).unwrap_or(false)
                || read_i64(source, &["ret", "code"]) == Some(0))
        {
            self.insert_material("daily_task_reward_claimed".to_owned(), 1);
            updated_daily = true;
        }

        if updated_daily {
            Some(WorldUpdateKind::DailyActive)
        } else if updated_tasks {
            Some(WorldUpdateKind::Tasks)
        } else {
            None
        }
    }

    fn apply_user_packet(&mut self, obj: &Map<String, Value>) -> bool {
        let mut changed = self.harvest_player_fields(obj);

        let nested = obj
            .get("user")
            .or_else(|| obj.get("player"))
            .or_else(|| obj.get("role"))
            .or_else(|| obj.get("data"))
            .or_else(|| obj.get("info"))
            .and_then(Value::as_object);

        if let Some(sub) = nested {
            changed |= self.harvest_player_fields(sub);
            changed |= self.harvest_materials_fields(sub);
        }

        let target = nested.unwrap_or(obj);
        let p = &mut self.snapshot.player;

        if let Some(nick) = read_string(target, &["name"]) {
            p.nickname = Some(nick);
            changed = true;
        }
        if let Some(srv) = read_string(target, &["server", "svr", "zone"]) {
            p.server_name = Some(srv);
            changed = true;
        }
        if let Some(coins) = read_u64(target, &["money", "jinbi"]) {
            p.coins = Some(coins);
            changed = true;
        }
        if let Some(diamonds) = read_u64(target, &["zuanshi", "au"]) {
            p.diamonds = Some(diamonds);
            changed = true;
        }
        if let Some(energy) = read_u32(target, &["tili", "power", "ap"]) {
            p.energy = Some(energy);
            changed = true;
        }
        if let Some(fighting) = read_bool(target, &["inBattle", "isFighting"]) {
            p.fighting = fighting;
            changed = true;
        }
        if changed && !p.logged_in {
            p.logged_in = true;
        }

        changed
    }

    fn apply_task_packet(&mut self, cmd: &str, obj: &Map<String, Value>) -> bool {
        let list_opt = obj
            .get("tasks")
            .or_else(|| obj.get("list"))
            .or_else(|| obj.get("tl"))
            .or_else(|| obj.get("data"))
            .and_then(Value::as_array);

        if let Some(arr) = list_opt {
            let parsed: Vec<TaskItem> = arr.iter().filter_map(parse_task_item).collect();
            if cmd == "6_0" {
                self.snapshot.tasks = parsed;
                self.enforce_task_cap();
            } else {
                for task in parsed {
                    self.upsert_task(task);
                }
            }
            return true;
        }

        // Single task update (commonly `6_4`).
        if let Some(task) = obj
            .get("task")
            .and_then(parse_task_item)
            .or_else(|| parse_task_item(&Value::Object(obj.clone())))
        {
            self.upsert_task(task);
            return true;
        }

        false
    }

    fn upsert_task(&mut self, task: TaskItem) {
        if let Some(existing) = self.snapshot.tasks.iter_mut().find(|t| {
            t.id == task.id || (t.task_id.is_some() && t.task_id == task.task_id)
        }) {
            *existing = task;
        } else {
            self.snapshot.tasks.push(task);
            self.enforce_task_cap();
        }
    }

    fn apply_daily_active_packet(&mut self, obj: &Map<String, Value>) -> bool {
        let points = read_u32(
            obj,
            &[
                "active_daily_points",
                "active_points",
                "activePoints",
                "active",
                "points",
                "point",
                "score",
                "ap",
                "av",
                "val",
            ],
        )
        .or_else(|| {
            obj.get("data")
                .or_else(|| obj.get("info"))
                .and_then(Value::as_object)
                .and_then(|sub| {
                    read_u32(
                        sub,
                        &[
                            "active_daily_points",
                            "active_points",
                            "activePoints",
                            "active",
                            "points",
                            "point",
                            "score",
                            "ap",
                        ],
                    )
                })
        });

        if let Some(pts) = points {
            self.snapshot.active_daily_points = Some(pts);
            return true;
        }
        false
    }

    fn apply_mail_packet(&mut self, cmd: &str, obj: &Map<String, Value>) -> bool {
        if cmd == "62_1" {
            let mut updated = false;
            if let Some(unread) = read_u64(
                obj,
                &[
                    "unread",
                    "unreadCount",
                    "unread_count",
                    "newMailCount",
                    "new_count",
                    "newCount",
                    "count",
                    "num",
                ],
            ) {
                self.insert_material("mail_unread".to_owned(), unread);
                updated = true;
            }
            if let Some(arr) = obj
                .get("headers")
                .or_else(|| obj.get("mails"))
                .or_else(|| obj.get("list"))
                .or_else(|| obj.get("ml"))
                .or_else(|| obj.get("data"))
                .and_then(Value::as_array)
            {
                for mail in arr.iter().filter_map(parse_mail_item) {
                    self.upsert_mail(mail);
                    updated = true;
                }
            } else if let Some(mail) = obj
                .get("mail")
                .and_then(parse_mail_item)
                .or_else(|| parse_mail_item(&Value::Object(obj.clone())))
            {
                self.upsert_mail(mail);
                updated = true;
            }
            return updated;
        }

        if cmd == "62_4" {
            if let Some(mail_id) = read_string(obj, &["mail_id", "mailId", "mid", "id"]) {
                for mail in &mut self.snapshot.mails {
                    if mail.mail_id == mail_id {
                        mail.read = true;
                    }
                }
                return true;
            }
        }

        if cmd == "62_6" {
            if let Some(mail_id) = read_string(obj, &["mail_id", "mailId", "mid", "id"]) {
                self.snapshot.mails.retain(|m| m.mail_id != mail_id);
                return true;
            }
        }

        if cmd == "62_5" {
            // Claim mail(s) acknowledgment.
            if let Some(mail_id) = read_string(obj, &["mail_id", "mailId", "mid", "id"]) {
                for mail in &mut self.snapshot.mails {
                    if mail.mail_id == mail_id {
                        mail.claimed = true;
                        mail.read = true;
                    }
                }
                return true;
            }
            if obj
                .get("claim_all")
                .or_else(|| obj.get("all"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                for mail in &mut self.snapshot.mails {
                    if mail.has_attachment {
                        mail.claimed = true;
                    }
                    mail.read = true;
                }
                return true;
            }
        }

        let list_opt = obj
            .get("mails")
            .or_else(|| obj.get("list"))
            .or_else(|| obj.get("ml"))
            .or_else(|| obj.get("data"))
            .and_then(Value::as_array);

        if let Some(arr) = list_opt {
            let parsed: Vec<MailItem> = arr.iter().filter_map(parse_mail_item).collect();
            if cmd == "62_2" {
                self.snapshot.mails = parsed;
                self.enforce_mail_cap();
            } else {
                for mail in parsed {
                    self.upsert_mail(mail);
                }
            }
            return true;
        }

        if let Some(mail) = obj
            .get("mail")
            .and_then(parse_mail_item)
            .or_else(|| parse_mail_item(&Value::Object(obj.clone())))
        {
            self.upsert_mail(mail);
            return true;
        }

        false
    }

    fn upsert_mail(&mut self, mail: MailItem) {
        if let Some(existing) = self
            .snapshot
            .mails
            .iter_mut()
            .find(|m| m.mail_id == mail.mail_id)
        {
            *existing = mail;
        } else {
            self.snapshot.mails.push(mail);
            self.enforce_mail_cap();
        }
    }

    fn apply_arena_packet(&mut self, obj: &Map<String, Value>, timestamp_ms: u64) -> bool {
        let source = obj
            .get("arena")
            .or_else(|| obj.get("data"))
            .and_then(Value::as_object)
            .unwrap_or(obj);

        let rank = read_u32(source, &["rank", "rk", "myRank", "my_rank"]);
        let score = read_u32(source, &["score", "sc", "points", "pt"]);
        let remaining_chances = read_u32(
            source,
            &[
                "remaining_chances",
                "chances",
                "leftCount",
                "left_count",
                "left",
                "times",
            ],
        );
        let wins = read_u32(source, &["wins", "winCount", "win_count"]);
        let season = read_u32(source, &["season", "seasonId", "season_id"]);

        if rank.is_none()
            && score.is_none()
            && remaining_chances.is_none()
            && wins.is_none()
            && season.is_none()
        {
            return false;
        }

        let info = self.arena.get_or_insert_with(ArenaInfo::default);
        if let Some(v) = rank {
            info.rank = Some(v);
        }
        if let Some(v) = score {
            info.score = Some(v);
        }
        if let Some(v) = remaining_chances {
            info.remaining_chances = Some(v);
        }
        if let Some(v) = wins {
            info.wins = Some(v);
        }
        if let Some(v) = season {
            info.season = Some(v);
        }
        info.updated_at_ms = timestamp_ms;

        if let Some(v) = rank {
            self.insert_material("arena_rank".to_owned(), u64::from(v));
        }
        if let Some(lbl) = read_string(source, &["rankName", "tierName", "danName", "gradeName"]) {
            self.snapshot.arena_rank_label = Some(lbl);
        }
        if let Some(wa) = read_u32(source, &["weeklyActive", "weekActive", "weekMedal", "activeMedal"]) {
            self.snapshot.arena_weekly_active = Some(wa);
        }
        if let Some(v) = score {
            self.insert_material("arena_score".to_owned(), u64::from(v));
        }
        if let Some(v) = remaining_chances {
            self.insert_material("arena_chances".to_owned(), u64::from(v));
        }
        if let Some(v) = wins {
            self.insert_material("arena_wins".to_owned(), u64::from(v));
        }
        true
    }

    fn harvest_player_fields(&mut self, obj: &Map<String, Value>) -> bool {
        let mut changed = false;
        let p = &mut self.snapshot.player;

        if let Some(v) = obj.get("logged_in").and_then(Value::as_bool) {
            p.logged_in = v;
            changed = true;
        }
        if obj.contains_key("lastLoginTime") || obj.contains_key("firstLogin") {
            p.logged_in = true;
            changed = true;
        }
        if obj.get("_cmd").and_then(Value::as_str) == Some("logOK") {
            p.logged_in = true;
            if let Some(ddi) = read_string(obj, &["n", "duoduoId", "ddid"]) {
                p.duoduo_id = Some(ddi);
            }
            changed = true;
        }
        if let Some(uid) = read_string(obj, &["duoduo_id", "duoduoId", "ddid", "uid", "userId", "id"]) {
            if p.duoduo_id.is_none() && uid.chars().all(|c| c.is_ascii_digit()) && uid.len() >= 5 {
                p.duoduo_id = Some(uid);
                p.logged_in = true;
                changed = true;
            }
        }
        if let Some(nick) = read_string(
            obj,
            &[
                "nickname",
                "nickName",
                "nick",
                "roleName",
                "myUserName",
                "userName",
                "playerName",
            ],
        ) {
            p.nickname = Some(nick);
            changed = true;
        }
        if let Some(srv) = read_string(obj, &["server_name", "serverName", "svrName", "zoneName"]) {
            p.server_name = Some(srv);
            changed = true;
        }
        let mut coin_sync = None;
        let mut diamond_sync = None;
        if let Some(coins) = read_u64(obj, &["coins", "coin", "gold", "jb"]) {
            p.coins = Some(coins);
            coin_sync = Some(coins);
            changed = true;
        }
        if let Some(diamonds) = read_u64(obj, &["diamonds", "diamond", "zs"]) {
            p.diamonds = Some(diamonds);
            diamond_sync = Some(diamonds);
            changed = true;
        }
        if let Some(energy) = read_u32(obj, &["energy", "vit", "stamina"]) {
            p.energy = Some(energy);
            changed = true;
        }
        if let Some(fighting) = obj.get("fighting").and_then(Value::as_bool) {
            p.fighting = fighting;
            changed = true;
        }
        if let Some(simple) = obj.get("simple_battle_res").and_then(Value::as_bool) {
            p.simple_battle_res = simple;
            changed = true;
        }
        if let Some(c) = coin_sync {
            self.insert_material("金币".to_owned(), c);
        }
        if let Some(d) = diamond_sync {
            self.insert_material("赠送钻石".to_owned(), d);
        }

        changed
    }

    fn record_inventory(&mut self, field: &str, name: String, quantity: u64) {
        // Generic items lists may contain offers, costs or initial loadouts.
        // Never treat them as authoritative balances.
        if field != "items" {
            self.inventory_samples.insert(name.clone(), (self.packets_observed, quantity));
        }
        self.insert_material(name, quantity);
    }

    fn harvest_materials_fields(&mut self, obj: &Map<String, Value>) -> bool {
        let mut changed = false;

        for key in ["materials", "inventory", "bag", "items"] {
            let Some(val) = obj.get(key) else {
                continue;
            };
            match val {
                Value::Object(map) => {
                    for (k, v) in map {
                        if let Some(n) = value_as_u64(v) {
                            self.record_inventory(key, k.clone(), n);
                            changed = true;
                        }
                    }
                }
                Value::Array(arr) => {
                    for item in arr {
                        let Some(item_obj) = item.as_object() else {
                            continue;
                        };
                        let kind_num = read_u32(item_obj, &["type", "kind", "itemType", "t"]);
                        let id_num = read_u32(item_obj, &["id", "itemId", "item_id", "i"]);
                        let resolved_name = match (kind_num, id_num) {
                            (Some(k), Some(i)) => {
                                lookup_mypura_item(k, i).map(|(n, _)| n.to_owned())
                            }
                            _ => None,
                        };
                        let name = resolved_name
                            .or_else(|| read_string(item_obj, &["name", "key", "id", "itemId"]));
                        let qty = read_u64(item_obj, &["count", "num", "amount", "qty"]);
                        if let (Some(name), Some(qty)) = (name, qty) {
                            self.record_inventory(key, name, qty);
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
        }

        changed
    }
}

pub(crate) fn unwrap_payload_object(params: &Value) -> Option<&Map<String, Value>> {
    match params {
        Value::Object(m) => Some(m),
        Value::Array(arr) => arr.iter().find_map(Value::as_object),
        _ => None,
    }
}

fn unwrap_battle_value(params: &Value) -> Option<&Value> {
    let top = match params {
        Value::Object(_) => Some(params),
        Value::Array(arr) => arr.iter().find(|v| v.is_object()),
        _ => None,
    }?;
    if let Some(obj) = top.as_object() {
        if !obj.contains_key("br") && !obj.contains_key("_cmd") {
            if let Some(inner) = obj.get("b").and_then(|b| b.get("o")) {
                return Some(inner);
            }
        }
    }
    Some(top)
}

fn synthesize_compact_battle_summary(
    raw_pkt: &RawBattlePacket,
    raw_val: &Value,
) -> Option<BattleSummary> {
    let obj = raw_val.as_object()?;
    let win_flag = raw_pkt
        .win
        .or_else(|| read_i64(obj, &["win", "isWin", "result", "winFlag"]));
    let battle_id = read_u64(obj, &["bi", "battleId", "battle_id"]).unwrap_or(0);
    let activity_id = raw_pkt.ai.or_else(|| read_i64(obj, &["ai", "activityId"]));
    if win_flag.is_none() && battle_id == 0 && activity_id.is_none() {
        return None;
    }
    Some(BattleSummary {
        battle_id,
        cmd: if raw_pkt.cmd.is_empty() {
            "1019_1_0".to_owned()
        } else {
            raw_pkt.cmd.clone()
        },
        activity_id,
        player_a: read_string(obj, &["player_a", "pan", "playerA"]).unwrap_or_default(),
        player_b: read_string(obj, &["player_b", "pbn", "playerB"]).unwrap_or_default(),
        rounds: 0,
        total_actions: 0,
        total_damage_dealt_a: 0,
        total_damage_dealt_b: 0,
        crit_hits: 0,
        block_hits: 0,
        win_flag,
        victory_a: None,
        survival_a: None,
        survival_b: None,
        buff_pool_count: 0,
        turn_log: Vec::new(),
    })
}

pub(crate) fn parse_task_item(val: &Value) -> Option<TaskItem> {
    let obj = val.as_object()?;
    let task_id = read_i64(obj, &["task_id", "taskId", "tid"]);
    let id = read_string(obj, &["tsk", "id", "task_id", "taskId", "tid"])?;
    let state = read_i64(obj, &["state", "st", "s", "status"]);
    let cur_step_id = read_i64(obj, &["cur_step_id", "curStepId", "step", "stepId", "t"]);
    if task_id.is_none() && state.is_none() && cur_step_id.is_none() {
        return None;
    }
    Some(TaskItem {
        id,
        task_id,
        state,
        cur_step_id,
    })
}

fn parse_mail_item(val: &Value) -> Option<MailItem> {
    let obj = val.as_object()?;
    let mail_id = read_string(obj, &["mail_id", "mailId", "mid", "id"])?;
    let title = read_string(obj, &["title", "subject", "t"]).unwrap_or_default();
    let sender = read_string(obj, &["sender", "from", "s"]).unwrap_or_default();
    if title.is_empty() && sender.is_empty() && obj.get("has_attachment").is_none() && obj.get("hasAttachment").is_none() {
        return None;
    }
    let has_attachment = read_bool(obj, &["has_attachment", "hasAttachment", "attach"])
        .unwrap_or_else(|| {
            obj.get("items")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false)
        });
    let claimed = read_bool(obj, &["claimed", "isClaimed", "got"]).unwrap_or(false);
    let read = read_bool(obj, &["read", "isRead"]).unwrap_or(false);

    Some(MailItem {
        mail_id,
        title,
        sender,
        has_attachment,
        claimed,
        read,
    })
}

fn read_string(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            match v {
                Value::String(s) if !s.trim().is_empty() => return Some(s.trim().to_owned()),
                Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn read_i64(obj: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(s) = v.as_str().and_then(|s| s.trim().parse::<i64>().ok()) {
                return Some(s);
            }
        }
    }
    None
}

fn read_u64(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for &k in keys {
        if let Some(v) = obj.get(k).and_then(value_as_u64) {
            return Some(v);
        }
    }
    None
}

fn read_u32(obj: &Map<String, Value>, keys: &[&str]) -> Option<u32> {
    read_u64(obj, keys).and_then(|v| u32::try_from(v).ok())
}

fn read_bool(obj: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            match v {
                Value::Bool(b) => return Some(*b),
                Value::Number(n) => return Some(n.as_i64().unwrap_or(0) != 0),
                Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => return Some(true),
                    "false" | "0" | "no" => return Some(false),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    None
}

fn value_as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn extract_ps_slots(entry: &Map<String, Value>) -> Option<Vec<FormationSlot>> {
    let mut slots = Vec::new();
    // The wire format has position placeholders. Convert once to 1..=9 even
    // when the first position is empty, so a saved preview never shifts left.
    let ps = entry.get("ps")?.as_str()?.trim_end_matches('#');
    for (idx, raw) in ps.split('#').enumerate() {
        if idx >= 9 { return None; }
        let raw = raw.trim();
        if matches!(raw, "" | "-1" | "0") { continue; }
        let pet_id = raw.parse::<u32>().ok()?;
        slots.push(FormationSlot {
            slot_index: (idx + 1) as u8,
            pet_id,
            pet_name: format!("精灵#{pet_id}"),
            power: 0,
        });
    }
    Some(slots)
}

/// Use only the active lineup. A stronger, inactive preset is not the live team.
pub fn formation_from_reply(pkt: &XtPacket) -> Option<FormationSpec> {
    if pkt.direction != aoqi_protocol::PacketDirection::Inbound
        || pkt.ext != "PJXExtension" || pkt.cmd != "2_2_10" {
        return None;
    }
    let obj = unwrap_payload_object(&pkt.params)?;
    if crate::daily::is_rejected(obj) { return None; }
    let spec = parse_pjx_live_formation(obj)?;
    aoqi_protocol::validate_lineup(&spec.slots).ok()?;
    Some(spec)
}

/// Parses an official Aoqi `PJXExtension/2_2_10` formation list packet
/// (`{"fis":{"cfid":17,"fl":[{"id":1,"lv":10,"ps":"-1#2523#...","p":400025},...]}}`
/// or a flattened `{"formId":1,"pets":[...]}` structure) into a [`FormationSpec`]
/// representing the active formation.
fn parse_pjx_live_formation(obj: &Map<String, Value>) -> Option<FormationSpec> {
    if let Some(fis) = obj.get("fis").and_then(Value::as_object) {
        let active_id = read_u32(fis, &["cfid", "fid"])?;
        let chosen = fis.get("fl")?.as_array()?.iter()
            .filter_map(Value::as_object)
            .find(|f| read_u32(f, &["id"]) == Some(active_id))?;

        let fid = read_u32(chosen, &["id"]).unwrap_or(active_id);
        let level = read_u32(chosen, &["lv"]).unwrap_or(1);
        let power = read_u32(chosen, &["p", "pcs"]).unwrap_or(0);
        let (form_name, form_buff) = FORMATION_TYPE_PRESETS
            .iter()
            .find(|&&(id, _, _)| id == fid)
            .map(|&(_, n, b)| (n.to_owned(), b))
            .unwrap_or_else(|| (format!("特技阵型#{fid}"), "专属战术阵型"));

        let slots = extract_ps_slots(chosen)?;

        return Some(FormationSpec {
            name: format!("[当前] {form_name} (ID:{fid})"),
            tag: form_name,
            slots,
            notes: format!("Lv.{level} · {form_buff} · 战力 {power}"),
        });
    }

    // Fallback schema: `{"formId": 1, "pets": [{"pos": 1, "petId": 4521, "name": "...", "power": 52000}]}`
    let pets = obj.get("pets").and_then(Value::as_array)?;
    let fid = read_u32(obj, &["formId", "fid", "id"]).unwrap_or(1);
    let (form_name, form_buff) = FORMATION_TYPE_PRESETS
        .iter()
        .find(|&&(id, _, _)| id == fid)
        .map(|&(_, n, b)| (n, b))
        .unwrap_or(("百变阵", "当前阵型"));
    let mut slots = Vec::new();
    let mut total_power = 0u32;
    for (idx, p) in pets.iter().enumerate() {
        let Some(pobj) = p.as_object() else {
            continue;
        };
        let pet_id = read_u32(pobj, &["petId", "pet_id", "id"]).unwrap_or(0);
        if pet_id == 0 {
            continue;
        }
        let slot_index = u8::try_from(read_u32(pobj, &["pos", "slot", "slot_index"])
            .unwrap_or(idx as u32)).ok()?;
        let power = read_u32(pobj, &["power", "p"]).unwrap_or(0);
        total_power = total_power.saturating_add(power);
        let pet_name = read_string(pobj, &["name", "pet_name"])
            .unwrap_or_else(|| format!("精灵#{pet_id}"));
        slots.push(FormationSlot {
            slot_index,
            pet_id,
            pet_name,
            power,
        });
    }
    if slots.is_empty() {
        return None;
    }
    Some(FormationSpec {
        name: format!("[当前] {form_name} (ID:{fid})"),
        tag: form_name.to_owned(),
        slots,
        notes: format!("{form_buff} · 战力 {total_power}"),
    })
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    use aoqi_protocol::{PacketDirection, SHOP_CATALOG_ITEMS};
    use serde_json::json;
    fn pkt(ext:&str,cmd:&str,params:Value) -> XtPacket {
        XtPacket{ext:ext.into(),cmd:cmd.into(),direction:PacketDirection::Inbound,room_id:None,params,timestamp_ms:500,raw_preview:String::new()}
    }

    #[test]
    fn current_lineup_never_substitutes_a_different_preset_or_wraps_positions() {
        let mut p = pkt("PJXExtension","2_2_10",json!({"fis":{"cfid":2,"fl":[
            {"id":1,"ps":"123#456","p":900},{"id":2,"ps":"-1#-1","p":0}]}}));
        assert!(formation_from_reply(&p).is_none());
        p.params=json!({"fis":{"cfid":2,"fl":[{"id":2,"ps":"-1#42#-1"}]}});
        assert_eq!(formation_from_reply(&p).unwrap().slots[0].slot_index, 2);
        p.params=json!({"pets":[{"pos":257,"petId":42}]});
        assert!(formation_from_reply(&p).is_none());
        p.params=json!({"pets":[{"pos":1,"petId":42}]});
        assert_eq!(formation_from_reply(&p).unwrap().slots[0].pet_id,42);
        p.direction=PacketDirection::Outbound;
        assert!(formation_from_reply(&p).is_none());
    }

    #[test]
    fn query_does_not_replace_player_or_resources() {
        let mut world=WorldStateStore::new();
        world.observe_packet(&pkt("UserExtension","query_player_info",json!({"did":"12345","nickname":"test","gold":999})));
        assert_eq!(world.snapshot.queried_player,Some(("12345".into(),"test".into())));
        assert!(world.snapshot.player.nickname.is_none());
        world.observe_packet(&pkt("RideExtension","ride_list",json!({"rides":[{"id":42,"charges":7}]})));
        assert_eq!(world.snapshot.rides[&42],7);
        world.observe_packet(&pkt("ChatExtension","msg",json!({"items":{"x":999}})));
        assert!(world.snapshot.materials.is_empty());
    }

    #[test]
    fn matching_shop_offers_expire_and_do_not_count_as_drops() {
        for item in SHOP_CATALOG_ITEMS {
            let mut world=WorldStateStore::new();
            let (ext,cmd,_)=item.shop.xt_extension_and_query();
            world.observe_packet(&pkt(ext,cmd,json!({"items":[{"name":item.name,"id":item.id,"remaining":1,
                "currency":item.shop.currency_label_zh(),"price":item.price,"count":99}]})));
            let offer=&world.snapshot.shop_offers[0];
            assert!(offer.matches(item,1,501));
            assert!(!offer.matches(item,1,30_501));
            assert!(!offer.matches(item,2,501));
            assert!(world.snapshot.materials.is_empty());
        }
    }
    #[test]
    fn csv_keeps_delimiters_and_escapes_formula_like_item_names() {
        let mut world=WorldStateStore::new();
        for n in [1,3] {
            world.observe_packet(&pkt("MaterialExtension","3_0",json!({"inventory":{"=a,\"b":n}})));
        }
        assert!(world.export_material_changes_csv().contains("\"'=a,\"\"b\",+2,3"));
    }
}
