//! Charge only with the current game's experience pool and unused cards.
//! No request in this module uses the diamond command (129_1_5).
use super::app::ClientRuntime;
use aoqi_protocol::{
    ride::{Order, Recipe},
    PacketDirection, PacketRecordMode, QueueConfig, QueueRunState, XtPacket,
};
use aoqi_telemetry::unix_millis;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const RIDE: &str = "RideExtension";
const LIST: &str = "129_0";
const CHARGE: &str = "129_1_4";
const EXP: &str = "2_45_0";
const PET: &str = "PJXExtension";

// Neither the spending permission nor a pending order is ever serialized.
#[derive(Default)]
pub struct RideSession {
    budget: Option<(u32, Recipe, u32)>,
    pending: Option<Request>,
    receipt: Option<String>,
}

struct Request {
    started: Instant,
    sent_ms: u64,
    phase: Phase,
}

enum Phase {
    Charge(Order),
    Read {
        inventory: bool,
        pool: bool,
        verify: Option<Order>,
    },
}

impl RideSession {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn disarm(&mut self) {
        self.budget = None;
    }

    pub fn status(&self) -> Option<String> {
        match self.pending.as_ref().map(|p| &p.phase) {
            Some(Phase::Charge(_)) => Some("充能请求已提交，等待回执".into()),
            Some(Phase::Read {
                verify: Some(_), ..
            }) => Some("核对上阵次数、经验池和材料卡".into()),
            Some(Phase::Read { .. }) => Some("正在读取灵骑余量".into()),
            None if self.budget.is_none() => self.receipt.clone(),
            None => self.budget.as_ref().map(|(_, _, left)| {
                if *left == 0 {
                    "本轮授权已用完，下次耗尽时暂停".into()
                } else {
                    format!("自动充能已授权 · 本轮还可补 {left} 份")
                }
            }),
        }
    }

    pub fn authorized_id(&self) -> Option<u32> {
        self.budget.as_ref().map(|(id, _, _)| *id)
    }

    fn reserve(&mut self, order: &Order) -> Result<(), &'static str> {
        let Some((id, recipe, left)) = &mut self.budget else {
            return Err("自动充能未授权");
        };
        if order.id != *id || order.recipe != *recipe || order.before != 0 || order.units != 1 {
            return Err("灵骑、配方或余量有变化，未充能");
        }
        *left = left.checked_sub(1).ok_or("本轮充能已达到授权上限")?;
        Ok(())
    }
}

// Read the official config embedded in the cached module. Older modules used
// a different cost model and 30/100 caps, so reject them rather than guessing.
fn recipes(bytes: &[u8]) -> Option<BTreeMap<u32, Recipe>> {
    if bytes.len() > 2_000_000 || u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) > 2_000_000
    {
        return None;
    }
    let data = ruffle_core::swf::decompress_swf(bytes).ok()?.data;
    let locate = |s: &[u8]| data.windows(s.len()).position(|w| w == s);
    locate(b"129_1_4")?;
    locate(b"CMD_CHARGE_WITH_ITEM")?;
    locate(b"maxChargeCount")?;
    let end = b"</rideconfig>";
    let xml =
        std::str::from_utf8(data.get(locate(b"<rideconfig>")?..locate(end)? + end.len())?).ok()?;
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut names = BTreeMap::new();
    for row in doc.descendants().filter(|n| n.has_tag_name("petCard")) {
        let id = row.attribute("materialId")?.parse::<u32>().ok()?;
        names.insert(id, row.attribute("name")?);
    }
    let mut recipes = BTreeMap::new();
    for row in doc.descendants().filter(|n| n.has_tag_name("charge")) {
        let number = |attr| row.attribute(attr)?.parse::<u32>().ok();
        let mount = number("petCardId")?;
        let mut need = row.attribute("needPetCards")?.split(':');
        let material = need.next()?.parse::<u32>().ok()?;
        if need.next()? != "1" {
            continue;
        }
        let cards = need.next()?.parse::<u32>().ok()?;
        let recipe = Recipe {
            mount,
            title: names.get(&mount)?.to_string(),
            exp: u64::from(number("needExpValue")?),
            material,
            cards,
            battles: number("addTimesByCharge")?,
            ceiling: number("maxBattleTimes")?,
        };
        if need.next().is_some()
            || material == 0
            || material == mount
            || !names.contains_key(&material)
            || !(1..=10).contains(&cards)
            || recipe.ceiling != 500
            || !(1..=800_000).contains(&recipe.exp)
            || !matches!(recipe.battles, 10 | 20)
            || recipes.insert(mount, recipe).is_some()
        {
            return None;
        }
    }
    (!recipes.is_empty()).then_some(recipes)
}

impl ClientRuntime {
    pub(super) fn arm_ride(&mut self, cfg: &QueueConfig) -> bool {
        if self.feedback.ride.busy() {
            self.show_toast("请等待灵骑操作完成".into());
            return false;
        }
        self.feedback.ride.disarm();
        let limit = cfg.ride_refill_limit;
        if !cfg.auto_ride_charge || limit == 0 {
            return true;
        }
        let id = cfg.ride_id;
        let world = self.hub.world_snapshot();
        if limit > 50 || world.recent_ride_balance(id, unix_millis()).is_none() {
            self.show_toast("请刷新灵骑并将本轮充能上限设为 1 至 50 份".into());
            return false;
        }
        let Some(recipe) = world.ride_recipe(id) else {
            self.show_toast("请在游戏中打开灵骑面板后刷新，核对配方与目标".into());
            return false;
        };
        if !self.confirm_cost(&format!(
            "本轮允许自动补充 {} #{id} 吗？\n每次耗尽补 1 份，增加 {} 场。最多 {limit} 份，共消耗不超过 {} 经验和 {} 张未培养的 #{} 卡。\n不使用钻石。停止或断线后授权失效。",
            recipe.title, recipe.battles, recipe.exp * u64::from(limit),
            recipe.cards * limit, recipe.material
        )) {
            return false;
        }
        self.feedback.ride.budget = Some((id, recipe.clone(), limit));
        true
    }

    fn ride_failed(&mut self, why: &str) {
        self.feedback.ride.receipt = Some(why.to_owned());
        self.feedback.ride = RideSession::default();
        self.hub.discard_rides();
        if self.hub.queue_ride_target().is_some() && self.queue_in_flight.is_none() {
            self.hub.suspend_queue(why);
        }
        self.ui_snapshots_dirty = true;
        self.show_toast(why.into());
    }

    fn send_ride(&self, ext: &str, cmd: &str, data: Value) -> bool {
        self.engine.as_ref().is_some_and(|engine| {
            engine.has_active_socket() && engine.send_xt(ext, cmd, &data).is_ok()
        })
    }

    pub(super) fn refresh_rides(&mut self) {
        if self.feedback.ride.busy() || self.queue_in_flight.is_some() {
            self.show_toast("请等待当前战斗或灵骑操作完成".into());
            return;
        }
        if self.hub.queue_snapshot().state != QueueRunState::Running {
            let config = self
                .cache
                .ride_module()
                .as_deref()
                .and_then(recipes)
                .unwrap_or_default();
            self.hub.set_ride_recipes(config.into());
        }
        self.request_stock(None);
    }

    fn request_stock(&mut self, verify: Option<Order>) {
        self.feedback.ride.receipt = None;
        self.hub.discard_rides();
        self.ui_snapshots_dirty = true;
        let sent_ms = unix_millis();
        let need_exp = verify.is_some()
            || self.feedback.ride.budget.is_some()
            || self.hub.queue_snapshot().state != QueueRunState::Running;
        if !self.send_ride(RIDE, LIST, json!({}))
            || (need_exp && !self.send_ride(PET, EXP, json!({})))
        {
            self.ride_failed("灵骑或经验池查询发送失败，请进服后核对，未自动重试");
            return;
        }
        self.feedback.ride.pending = Some(Request {
            started: Instant::now(),
            sent_ms,
            phase: Phase::Read {
                inventory: false,
                pool: !need_exp,
                verify,
            },
        });
    }

    pub(super) fn manual_charge(&mut self, id: u32, count: u32) {
        let status = self.hub.status_snapshot();
        if self.feedback.ride.busy()
            || self.queue_in_flight.is_some()
            || status.queue.state == QueueRunState::Running
            || status.daily.active
            || status.story.active
            || self.ui_app.state.record_mode != PacketRecordMode::Idle
        {
            self.show_toast("请先停止录制或自动任务，并等待当前操作完成".into());
            return;
        }
        let order = match self
            .hub
            .world_snapshot()
            .ride_order(id, count, unix_millis())
        {
            Ok(order) => order,
            Err(reason) => return self.show_toast(reason.into()),
        };
        if self.confirm_cost(&format!(
            "{} #{id} 补 {count} 份，上阵次数 {} → {}。\n消耗 {} 经验、{} 张未培养的 #{} 卡，确认提交吗？",
            order.recipe.title, order.before, order.after(), order.cost(), order.cards.len(), order.recipe.material
        )) {
            self.charge(order);
        }
    }

    pub(super) fn auto_charge(&mut self, id: u32) {
        if self.feedback.ride.busy() {
            return;
        }
        if self
            .feedback
            .ride
            .budget
            .as_ref()
            .is_some_and(|(_, _, left)| *left == 0)
        {
            self.feedback.ride.disarm();
            self.hub.suspend_queue("本轮自动充能额度已用完，未继续消耗");
            return;
        }
        let order = match self.hub.world_snapshot().ride_order(id, 1, unix_millis()) {
            Ok(order) => order,
            Err(reason) => return self.ride_failed(reason),
        };
        if let Err(reason) = self.feedback.ride.reserve(&order) {
            return self.ride_failed(reason);
        }
        self.charge(order);
    }

    fn charge(&mut self, order: Order) {
        let current = self.cache.ride_module().as_deref().and_then(recipes);
        if current
            .as_ref()
            .and_then(|map| map.get(&order.recipe.mount))
            != Some(&order.recipe)
            || !self.hub.consume_ride_order(&order)
        {
            return self.ride_failed("灵骑、配方或余额已变化，请刷新后核对");
        }
        self.ui_snapshots_dirty = true;
        let sent_ms = unix_millis();
        if !self.send_ride(RIDE, CHARGE, order.params()) {
            return self.ride_failed("充能提交异常，请核对游戏内结果，未自动重试");
        }
        self.feedback.ride.pending = Some(Request {
            started: Instant::now(),
            sent_ms,
            phase: Phase::Charge(order),
        });
        self.show_toast("充能已提交，等待服务器回执与余额核对".into());
    }

    pub(super) fn observe_ride(&mut self, pkt: &XtPacket) {
        if pkt.direction != PacketDirection::Inbound {
            return;
        }
        let Some(pending) = &mut self.feedback.ride.pending else {
            return;
        };
        if pending.started.elapsed() >= Duration::from_secs(12) {
            return self.ride_failed("灵骑操作已超时，请核对上阵次数与材料，未自动重试");
        }
        if pkt.timestamp_ms < pending.sent_ms {
            return;
        }
        let obj = pkt
            .params
            .as_object()
            .or_else(|| pkt.params.as_array()?.iter().find_map(Value::as_object));
        match &mut pending.phase {
            Phase::Charge(order) if pkt.ext == RIDE && pkt.cmd == CHARGE => {
                if !obj.is_some_and(aoqi_automation::world::ride_success) {
                    return self.ride_failed("服务器拒绝充能或回执异常，已停止自动补充");
                }
                let order = order.clone();
                self.request_stock(Some(order));
            }
            Phase::Read {
                inventory,
                pool,
                verify,
            } => {
                match (pkt.ext.as_str(), pkt.cmd.as_str()) {
                    (RIDE, LIST) => *inventory = true,
                    (PET, EXP) => *pool = true,
                    _ => return,
                }
                if !obj.is_some_and(aoqi_automation::world::ride_success) {
                    return self.ride_failed("灵骑或经验池返回异常，未自动重试");
                }
                if !(*inventory && *pool) {
                    return;
                }
                let world = self.hub.world_snapshot();
                if world.rides_observed_ms <= pending.sent_ms {
                    return self.ride_failed("没有最新灵骑数据，请手动核对");
                }
                if let Some(order) = verify {
                    if !order.verified(&world, pending.sent_ms, unix_millis()) {
                        return self.ride_failed(
                            "上阵次数、经验或卡牌变动与预期不符，请在游戏中核对，未重试",
                        );
                    }
                    if let Some((_, _, left)) = &self.feedback.ride.budget {
                        self.show_toast(format!("充能已核实，本轮还可补 {left} 份"));
                    } else {
                        let receipt = format!(
                            "已核实 {} #{} 上阵 {} → {} 次，消耗 {} 经验和 {} 张卡。已打开的游戏列表需重新打开。",
                            order.recipe.title, order.id, order.before, order.after(), order.cost(), order.cards.len()
                        );
                        self.feedback.ride.receipt = Some(receipt);
                        self.show_toast("充能已核实，请重开游戏内灵骑列表查看".into());
                    }
                }
                self.feedback.ride.pending = None;
                self.ui_snapshots_dirty = true;
            }
            _ => {}
        }
    }

    pub(super) fn expire_ride(&mut self, now: Instant, connected: bool) {
        if !connected {
            self.feedback.ride.receipt = None;
        }
        if !connected
            || (self.feedback.ride.budget.is_some()
                && matches!(
                    self.hub.queue_snapshot().state,
                    QueueRunState::Completed | QueueRunState::Cancelled | QueueRunState::Idle
                ))
        {
            self.feedback.ride.disarm();
        }
        if self.feedback.ride.pending.as_ref().is_some_and(|request| {
            !connected || now.saturating_duration_since(request.started) >= Duration::from_secs(12)
        }) {
            self.ride_failed("灵骑操作超时或断线，请核对上阵次数与材料，未自动重试");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ride_budget_expires_after_one_authorized_order_or_disconnect() {
        let mut world = aoqi_protocol::WorldSnapshot::default();
        let recipe = Recipe {
            mount: 2,
            title: "灵骑".into(),
            exp: 200_000,
            material: 1,
            cards: 1,
            battles: 10,
            ceiling: 500,
        };
        std::sync::Arc::make_mut(&mut world.ride_stock)
            .materials
            .insert(9, 2);
        std::sync::Arc::make_mut(&mut world.ride_stock)
            .unused
            .insert(1, vec![80]);
        std::sync::Arc::make_mut(&mut world.ride_recipes).insert(2, recipe.clone());
        world.rides.insert(9, 0);
        world.rides_observed_ms = 5;
        world.ride_exp = Some((300_000, 5));
        let order = world.ride_order(9, 1, 6).unwrap();
        let mut session = RideSession::default();
        assert!(session.reserve(&order).is_err());
        session.budget = Some((9, recipe.clone(), 1));
        let mut changed = order.clone();
        changed.recipe.exp += 1;
        assert!(session.reserve(&changed).is_err());
        assert!(session.reserve(&order).is_ok());
        assert!(session.reserve(&order).is_err());
        session.budget = Some((9, recipe, 2));
        session.disarm();
        assert!(session.reserve(&order).is_err());
    }

    #[test]
    #[ignore = "requires a local official RideV2 module via AOQI_RIDE_SWF"]
    fn read_cached_ride_recipes() {
        let path = std::env::var_os("AOQI_RIDE_SWF").unwrap();
        let table = recipes(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(table.len(), 48);
        assert_eq!(table[&2].battles, 10);
        assert_eq!(table[&12].cards, 10);
        assert_eq!(table[&12].exp, 800_000);
        assert_eq!(table[&12].ceiling, 500);
    }
}
