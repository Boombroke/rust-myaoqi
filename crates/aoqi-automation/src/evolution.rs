//! Two explicit reads can prove a lineup change, never its cause. The caller
//! must ask the player to verify the exact mapping before applying this plan.
use aoqi_protocol::{BagCodePreset, FormationSpec, XtPacket};
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct ActiveTeam {
    spec: FormationSpec,
    observed_ms: u64,
}

#[derive(Debug)]
pub struct Replacement {
    pub previous_id: u32,
    pub current_id: u32,
    pub previous_slot: u8,
    pub current_slot: u8,
    pub restored: FormationSpec,
}

impl ActiveTeam {
    pub fn from_reply(packet: &XtPacket) -> Option<Self> {
        let spec = crate::world::formation_from_reply(packet)?;
        let unique = spec.slots.iter().map(|s| s.pet_id).collect::<BTreeSet<_>>();
        if unique.len() != spec.slots.len() || !crate::world::explicit_positions(packet, &spec) {
            return None;
        }
        Some(Self {
            spec,
            observed_ms: packet.timestamp_ms,
        })
    }

    pub fn summary(&self) -> String {
        self.spec
            .slots
            .iter()
            .map(|s| format!("{} 位 #{}", s.slot_index, s.pet_id))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    pub fn replacement(&self, next: &Self) -> Result<Replacement, &'static str> {
        if next.observed_ms <= self.observed_ms || next.observed_ms - self.observed_ms > 900_000 {
            return Err("记录已过期或回包乱序，请重新记录进化前阵容");
        }
        if self.spec.name != next.spec.name || self.spec.slots.len() != next.spec.slots.len() {
            return Err("阵型或出战数量已改变，请核对当前阵容");
        }
        let old = &self.spec.slots;
        let new = &next.spec.slots;
        let removed: Vec<_> = old
            .iter()
            .filter(|s| !new.iter().any(|p| p.pet_id == s.pet_id))
            .collect();
        let added: Vec<_> = new
            .iter()
            .filter(|s| !old.iter().any(|p| p.pet_id == s.pet_id))
            .collect();
        let ([before], [after]) = (removed.as_slice(), added.as_slice()) else {
            return Err("需恰好一只精灵更换编号，未修改本地背包码");
        };
        if old.iter().any(|s| {
            s.pet_id != before.pet_id
                && !new
                    .iter()
                    .any(|p| p.pet_id == s.pet_id && p.slot_index == s.slot_index)
        }) {
            return Err("其他精灵也移动了站位，请先恢复其余站位");
        }
        let mut restored = next.spec.clone();
        restored.name = format!("回位预览 · {}", self.spec.tag);
        let slot = restored
            .slots
            .iter_mut()
            .find(|s| s.pet_id == after.pet_id)
            .ok_or("未找到目标精灵")?;
        slot.slot_index = before.slot_index;
        aoqi_protocol::validate_lineup(&restored.slots).map_err(|_| "回位后站位冲突")?;
        Ok(Replacement {
            previous_id: before.pet_id,
            current_id: after.pet_id,
            previous_slot: before.slot_index,
            current_slot: after.slot_index,
            restored,
        })
    }
}

impl Replacement {
    /// Build a new list, leaving the caller's list untouched on any conflict.
    pub fn updated_bags(
        &self,
        original: &[BagCodePreset],
        now: u64,
    ) -> Result<(Vec<BagCodePreset>, Vec<String>), String> {
        let mut bags = original.to_vec();
        let mut changed = Vec::new();
        for bag in &mut bags {
            if !bag.pet_ids.contains(&self.previous_id) {
                continue;
            }
            let invalid = || format!("背包「{}」编号重复、冲突或码值异常，未做更改", bag.name);
            if bag
                .pet_ids
                .iter()
                .filter(|&&id| id == self.previous_id)
                .count()
                != 1
                || bag.pet_ids.contains(&self.current_id)
                || BagCodePreset::from_pets(&bag.name, bag.pet_ids.clone(), bag.updated_at_ms)
                    .as_ref()
                    != Some(bag)
            {
                return Err(invalid());
            }
            let updated = bag
                .pet_ids
                .iter()
                .map(|&id| {
                    if id == self.previous_id {
                        self.current_id
                    } else {
                        id
                    }
                })
                .collect();
            *bag = BagCodePreset::from_pets(&bag.name, updated, now).ok_or_else(invalid)?;
            changed.push(bag.name.clone());
        }
        Ok((bags, changed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aoqi_protocol::PacketDirection;
    use serde_json::json;

    fn read(ps: &str, timestamp_ms: u64) -> XtPacket {
        XtPacket {
            ext: "PJXExtension".into(),
            cmd: "2_2_10".into(),
            direction: PacketDirection::Inbound,
            room_id: None,
            params: json!({"fis":{"cfid":2,"fl":[{"id":1,"ps":"4#5","p":900},{"id":2,"ps":ps}]}}),
            raw_preview: String::new(),
            timestamp_ms,
        }
    }

    #[test]
    fn single_change_rebuilds_codes_preserving_order_and_previews_return() {
        let old = ActiveTeam::from_reply(&read("-1#10#30", 100)).unwrap();
        let new = ActiveTeam::from_reply(&read("20#-1#30", 200)).unwrap();
        let change = old.replacement(&new).unwrap();
        assert_eq!(change.restored.slots[0].slot_index, 2);
        assert_eq!(change.restored.slots[0].pet_id, 20);
        let bag = |name, ids| BagCodePreset::from_pets(name, ids, 1).unwrap();
        let mut original = vec![
            bag("一", vec![30, 10]),
            bag("二", vec![10]),
            bag("三", vec![100]),
        ];
        let (updated, names) = change.updated_bags(&original, 222).unwrap();
        assert_eq!(names, ["一", "二"]);
        assert_eq!(updated[0].code, "AOQI-BAG|一|30,20");
        assert_eq!(updated[1].pet_ids, [20]);
        assert_eq!(updated[1].updated_at_ms, 222);
        assert_eq!(updated[2], original[2]);
        original.push(bag("冲突", vec![10, 20]));
        assert!(change.updated_bags(&original, 333).is_err());
        assert_eq!(original[0].pet_ids, [30, 10]);
        original.pop();
        original[1].code = "edited".into();
        assert!(change.updated_bags(&original, 334).is_err());
    }

    #[test]
    fn stale_ambiguous_or_failed_reads_do_not_generate_changes() {
        let old = ActiveTeam::from_reply(&read("10#30", 100)).unwrap();
        for (ps, ts) in [
            ("20#30", 100),
            ("20#30", 900_101),
            ("20#40", 300),
            ("30#20", 300),
            ("10#30", 300),
            ("20", 300),
        ] {
            assert!(old
                .replacement(&ActiveTeam::from_reply(&read(ps, ts)).unwrap())
                .is_err());
        }
        assert!(ActiveTeam::from_reply(&read("20#20", 500)).is_none());
        let mut p = read("20#30", 500);
        p.direction = PacketDirection::Outbound;
        assert!(ActiveTeam::from_reply(&p).is_none());
        p.direction = PacketDirection::Inbound;
        p.params["success"] = json!(false);
        assert!(ActiveTeam::from_reply(&p).is_none());
        p.params = json!({"fis":{"cfid":2,"fl":[{"id":2,"ps":"10#20"},{"id":"2","ps":"10#30"}]}});
        assert!(ActiveTeam::from_reply(&p).is_none());
        p.params = json!({"formId":2,"pets":[{"petId":10},{"petId":20}]});
        assert!(ActiveTeam::from_reply(&p).is_none());
        p.params = json!({"formId":2,"pets":[{"pos":1,"petId":10},{"pos":2,"petId":20}]});
        assert!(ActiveTeam::from_reply(&p).is_some());
    }
}
