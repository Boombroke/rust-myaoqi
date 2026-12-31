//! One explicit watch covers one standard PetEvoPanelClient operation.
//! A lineup substitution alone is never authority to change an account.
use aoqi_protocol::{PacketDirection, XtPacket};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const WAIT_MS: u64 = 12_000;
const WATCH_MS: u64 = 900_000;
const CHOOSE: &str = "1022_1";
const PACK: &str = "2_1_10";
const STORE: &str = "2_1_S";
const VIEW: &str = "2_1_R";
// The final character is uppercase O, not zero. P is release, never called here.
const MARK: &str = "2_1_O";

type Inventory = BTreeMap<u32, u32>;
type Object = Map<String, Value>;

#[derive(Default)]
pub struct EliteWatch {
    phase: Phase,
    sent_ms: u64,
    until_ms: u64,
    before: Inventory,
    after: Inventory,
}

#[derive(Default, Clone, Copy)]
enum Phase {
    #[default]
    Off,
    Pack(Option<Choice>),
    Store(Option<Choice>),
    Armed,
    Waiting(Choice),
    Checking(Target),
    Writing(Target),
    Reading(Target),
}

#[derive(Clone, Copy)]
struct Choice {
    race: u32,
    source: Option<u32>,
    change_id: i64,
}

#[derive(Clone, Copy)]
struct Target {
    race: u32,
    id: u32,
}

#[derive(Debug)]
pub struct Step {
    pub status: String,
    pub send: Option<(&'static str, Value)>,
}

fn integer(v: &Value) -> Option<i64> {
    if let Some(s) = v.as_str() {
        return s.parse().ok();
    }
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

fn id(v: &Value) -> Option<u32> {
    u32::try_from(integer(v)?).ok().filter(|n| *n > 0)
}

fn object(p: &XtPacket) -> Option<&Object> {
    match &p.params {
        Value::Array(values) if values.len() == 1 => values[0].as_object(),
        v => v.as_object(),
    }
}

fn collect(dst: &mut Inventory, data: &Object, key: &str, race: &str) -> Option<()> {
    for pet in data.get(key)?.as_array()? {
        let instance = id(&pet["id"])?;
        let species = id(&pet[race])?;
        if dst.insert(instance, species).is_some() {
            // A transfer between reads can otherwise look like a new pet.
            return None;
        }
    }
    Some(())
}

impl EliteWatch {
    pub fn active(&self) -> bool {
        !matches!(self.phase, Phase::Off)
    }

    pub fn start(&mut self, now: u64) -> Step {
        *self = Self::default();
        self.step(now, Phase::Pack(None), "正在读取进化前背包")
    }

    pub fn stop(&mut self, reason: &str) -> Step {
        let pending = matches!(self.phase, Phase::Writing(_) | Phase::Reading(_));
        *self = Self::default();
        Step {
            status: if pending {
                format!("{reason}。标记结果未知，请在游戏内核对")
            } else {
                reason.to_owned()
            },
            send: None,
        }
    }

    fn step(&mut self, now: u64, phase: Phase, message: impl Into<String>) -> Step {
        self.phase = phase;
        self.sent_ms = now;
        self.until_ms = now.saturating_add(if matches!(phase, Phase::Armed) {
            WATCH_MS
        } else {
            WAIT_MS
        });
        let send = match phase {
            Phase::Pack(_) => Some((PACK, json!({}))),
            Phase::Store(_) => Some((STORE, json!({}))),
            Phase::Checking(t) | Phase::Reading(t) => Some((VIEW, json!({"pi":t.id}))),
            Phase::Writing(t) => Some((MARK, json!({"pi":t.id,"e":true}))),
            _ => None,
        };
        Step {
            status: message.into(),
            send,
        }
    }

    pub fn expire(&mut self, now: u64) -> Option<Step> {
        (self.active() && (now >= self.until_ms || now < self.sent_ms))
            .then(|| self.stop("已超时，监听结束，未自动重试"))
    }

    pub fn observe(&mut self, p: &XtPacket, now: u64) -> Option<Step> {
        if let Some(step) = self.expire(now) {
            return Some(step);
        }
        if !self.active() || p.timestamp_ms < self.sent_ms || p.timestamp_ms > now {
            return None;
        }
        if p.direction == PacketDirection::Outbound {
            if p.cmd != CHOOSE {
                return None;
            }
            if !matches!(self.phase, Phase::Armed) {
                return Some(self.stop("读取未完成或收到重复进化请求，监听结束"));
            }
            // PetEvoPanelClient.evoPet assigns ri, pi, ci and ch. Only observe
            // the game's outgoing choice. Never submit a claim or evolution.
            let Some(data) = object(p) else {
                return Some(self.stop("无法读取领取或进化请求，监听结束"));
            };
            let (Some(race), Some(pi), Some(change_id)) = (
                data.get("ri").and_then(id),
                data.get("pi").and_then(integer),
                data.get("ci").and_then(integer),
            ) else {
                return Some(self.stop("领取或进化缺少可验证编号，未设置精英"));
            };
            let source = data.get("pi").and_then(id);
            if !(-1..=u32::MAX as i64).contains(&pi)
                || !data.contains_key("evi")
                || data.get("ch").and_then(integer) != Some(i64::from(source.is_some()))
                || source.is_some_and(|x| !self.before.contains_key(&x))
            {
                return Some(self.stop("领取或进化参数无法核对，未设置精英"));
            }
            return Some(self.step(
                now,
                Phase::Waiting(Choice {
                    race,
                    source,
                    change_id,
                }),
                format!("已识别图鉴 #{race}，等待领取或进化结果"),
            ));
        }
        let phase = self.phase;
        if matches!(phase, Phase::Armed)
            && p.ext == "PJXExtension"
            && matches!(p.cmd.as_str(), "2_1_2" | "2_1_25")
        {
            return Some(self.stop("领取前背包或仓库已变化，请重新开始监听"));
        }
        let cmd = match phase {
            Phase::Pack(_) => PACK,
            Phase::Store(_) => STORE,
            Phase::Waiting(_) => CHOOSE,
            Phase::Checking(_) | Phase::Reading(_) => VIEW,
            Phase::Writing(_) => MARK,
            _ => return None,
        };
        if p.cmd != cmd || (cmd != CHOOSE && p.ext != "PJXExtension") {
            return None;
        }
        let data = object(p)?;
        if crate::daily::is_rejected(data) || data.get("r").is_some_and(|r| integer(r) != Some(1)) {
            return Some(self.stop("服务器拒绝操作或回执异常，监听结束"));
        }
        Some(match phase {
            Phase::Pack(choice) => {
                self.after.clear();
                if collect(&mut self.after, data, "pl", "r").is_none() {
                    return Some(self.stop("背包数据不完整，未设置精英"));
                }
                self.step(now, Phase::Store(choice), "正在核对普通、精英和放生仓库")
            }
            Phase::Store(choice) => {
                // Pwhv2Model separates ns (normal), es (elite), rb (released).
                // Excluding released pets from the baseline would let a restored
                // pet appear to be newly claimed.
                if ["ns", "es", "rb"]
                    .iter()
                    .any(|key| collect(&mut self.after, data, key, "ri").is_none())
                {
                    return Some(self.stop("仓库数据不完整或实例重复，未设置精英"));
                }
                let Some(choice) = choice else {
                    self.before = std::mem::take(&mut self.after);
                    return Some(self.step(
                        now,
                        Phase::Armed,
                        format!(
                            "已记录 {} 只。请在 15 分钟内选择领取或进化",
                            self.before.len()
                        ),
                    ));
                };
                let mut matches = self.after.iter().filter(|&(&instance, &race)| {
                    race == choice.race
                        && match self.before.get(&instance) {
                            None => true,
                            Some(&old) => old != race && choice.source == Some(instance),
                        }
                });
                let Some((&instance, _)) = matches.next() else {
                    return Some(self.stop("没有找到对应的新精灵，未设置精英"));
                };
                if matches.next().is_some()
                    || data["rb"]
                        .as_array()?
                        .iter()
                        .any(|p| id(&p["id"]) == Some(instance))
                {
                    return Some(self.stop("目标不唯一或已放生，未设置精英"));
                }
                self.step(
                    now,
                    Phase::Checking(Target {
                        race: choice.race,
                        id: instance,
                    }),
                    format!("正在核对实例 #{instance} 的精英状态"),
                )
            }
            Phase::Waiting(choice) => {
                if data
                    .get("ci")
                    .is_some_and(|v| integer(v) != Some(choice.change_id))
                {
                    return None;
                }
                if data.get("r").and_then(integer) != Some(1) {
                    return Some(self.stop("未确认领取或进化成功，未设置精英"));
                }
                self.step(now, Phase::Pack(Some(choice)), "正在读取领取或进化后的背包")
            }
            Phase::Checking(t) | Phase::Reading(t) => {
                let pet = data.get("p")?;
                if id(&pet["id"]) != Some(t.id) {
                    return None;
                }
                if id(&pet["r"]) != Some(t.race) {
                    return Some(self.stop("实例图鉴不匹配，已停止"));
                }
                match (integer(&pet["pr"]), phase) {
                    (Some(2), _) => {
                        *self = Self::default();
                        Step {
                            status: format!("已读回实例 #{}，确认为精英", t.id),
                            send: None,
                        }
                    }
                    (Some(0 | 1), Phase::Checking(_)) => self.step(
                        now,
                        Phase::Writing(t),
                        format!("正在将实例 #{} 设置为精英", t.id),
                    ),
                    _ => self.stop("未确认精英状态，已停止"),
                }
            }
            Phase::Writing(t) => {
                if data.get("pi").is_some_and(|v| id(v) != Some(t.id)) {
                    return None;
                }
                self.step(now, Phase::Reading(t), "正在读回精英标记")
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(cmd: &str, params: Value) -> XtPacket {
        XtPacket {
            direction: PacketDirection::Inbound,
            ext: aoqi_protocol::infer_extension_from_cmd(cmd).into(),
            cmd: cmd.into(),
            room_id: None,
            params,
            raw_preview: String::new(),
            timestamp_ms: 10,
        }
    }

    fn warehouse() -> Value {
        json!({"ns":[{"id":2,"ri":97}],"es":[],"rb":[{"id":3,"ri":97}]})
    }

    fn arm() -> EliteWatch {
        let mut w = EliteWatch::default();
        assert_eq!(w.start(10).send, Some((PACK, json!({}))));
        assert_eq!(
            w.observe(&reply(PACK, json!({"pl":[{"id":1,"r":96}]})), 10)
                .unwrap()
                .send,
            Some((STORE, json!({})))
        );
        assert!(w
            .observe(&reply(STORE, warehouse()), 10)
            .unwrap()
            .send
            .is_none());
        assert!(w.active());
        w
    }

    fn choose(w: &mut EliteWatch, pi: i32) {
        let mut pick = reply(
            CHOOSE,
            json!({"pi":pi,"ri":97,"ci":4,"evi":8,"ch":i32::from(pi>0)}),
        );
        pick.direction = PacketDirection::Outbound;
        assert!(w.observe(&pick, 10).unwrap().send.is_none());
        assert!(w
            .observe(&reply(CHOOSE, json!({"ci":7,"r":1})), 10)
            .is_none());
        assert_eq!(
            w.observe(&reply(CHOOSE, json!({"ci":4,"r":1})), 10)
                .unwrap()
                .send,
            Some((PACK, json!({})))
        );
    }

    fn after(w: &mut EliteWatch, pl: Value) -> Step {
        assert_eq!(
            w.observe(&reply(PACK, json!({"pl":pl})), 10).unwrap().send,
            Some((STORE, json!({})))
        );
        w.observe(&reply(STORE, warehouse()), 10).unwrap()
    }

    #[test]
    fn claims_and_in_place_evolution_require_a_matching_readback() {
        for (pi, instance) in [(0, 4), (1, 1), (-1, 7)] {
            let mut w = arm();
            choose(&mut w, pi);
            assert_eq!(
                after(&mut w, json!([{"id":instance,"r":97}])).send,
                Some((VIEW, json!({"pi":instance})))
            );
            let detail = |pr| reply(VIEW, json!({"p":{"id":instance,"r":97,"pr":pr}}));
            assert!(w
                .observe(&reply(VIEW, json!({"p":{"id":2,"r":97,"pr":0}})), 10)
                .is_none());
            assert_eq!(
                w.observe(&detail(1), 10).unwrap().send,
                Some((MARK, json!({"pi":instance,"e":true})))
            );
            assert!(w.observe(&detail(1), 10).is_none());
            assert_eq!(
                w.observe(&reply(MARK, json!({"r":1})), 10).unwrap().send,
                Some((VIEW, json!({"pi":instance})))
            );
            assert!(w.active());
            assert!(w
                .observe(&detail(2), 10)
                .unwrap()
                .status
                .contains("确认为精英"));
            assert!(!w.active());
        }
    }

    #[test]
    fn no_action_on_substitution_ambiguity_rejection_or_timeout() {
        for pl in [
            json!([]),
            json!([{"id":1,"r":97}]),
            json!([{"id":4,"r":97},{"id":5,"r":97}]),
        ] {
            let mut w = arm();
            choose(&mut w, 0);
            assert!(after(&mut w, pl).send.is_none());
            assert!(!w.active());
        }
        let mut w = arm();
        assert!(w
            .observe(&reply("2_1_2", json!({"pl":[]})), 10)
            .unwrap()
            .send
            .is_none());
        assert!(!w.active());
        let mut w = arm();
        assert!(w.expire(10 + WATCH_MS).unwrap().send.is_none());
        assert!(!w.active());
        let mut w = arm();
        let mut pick = reply(CHOOSE, json!({"pi":0,"ri":97,"ci":4,"evi":8,"ch":0}));
        pick.direction = PacketDirection::Outbound;
        w.observe(&pick, 10);
        assert!(w
            .observe(&reply(CHOOSE, json!({"r":0})), 10)
            .unwrap()
            .send
            .is_none());
        assert!(!w.active());
    }

    #[test]
    fn duplicate_warehouse_instance_and_existing_elite_are_not_written() {
        let mut w = arm();
        choose(&mut w, 0);
        assert!(after(&mut w, json!([{"id":2,"r":97}])).send.is_none());
        assert!(!w.active());
        let mut w = arm();
        choose(&mut w, 0);
        after(&mut w, json!([{"id":4,"r":97}]));
        let check = reply(VIEW, json!({"p":{"id":4,"r":97,"pr":2}}));
        assert!(w.observe(&check, 10).unwrap().send.is_none());
        assert!(!w.active());
    }
}
