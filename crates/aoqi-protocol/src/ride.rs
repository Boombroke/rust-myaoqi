//! Material-only RideV2 charging. One batch grants multiple battles.
//! An owned card id is never interchangeable with its material id.
use crate::WorldSnapshot;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipe {
    pub mount: u32,
    pub title: String,
    pub exp: u64,
    pub material: u32,
    pub cards: u32,
    pub battles: u32,
    pub ceiling: u32,
}

#[derive(Clone, Debug, Default)]
pub struct RideStock {
    pub materials: BTreeMap<u32, u32>,
    /// Only unused level-one cards may be sacrificed. Prefer lower own ids.
    pub unused: BTreeMap<u32, Vec<u32>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub id: u32,
    pub recipe: Recipe,
    pub units: u32,
    pub cards: Vec<u32>,
    pub exp_before: u64,
    pub before: u32,
    sample: (u64, u64),
}

impl Order {
    pub fn cost(&self) -> u64 {
        self.recipe.exp * u64::from(self.units)
    }

    pub fn after(&self) -> u32 {
        self.before + self.units * self.recipe.battles
    }

    pub fn params(&self) -> serde_json::Value {
        let ids = self
            .cards
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        serde_json::json!({"i":self.id, "n":self.units, "rc":ids})
    }

    /// A charge acknowledgement alone cannot prove the material debits.
    pub fn verified(&self, world: &WorldSnapshot, sent_ms: u64, now: u64) -> bool {
        world.rides_observed_ms > sent_ms
            && world.recent_ride_balance(self.id, now) == Some(self.after())
            && world.ride_exp.is_some_and(|(value, ts)| {
                ts > sent_ms && ts <= now && value == self.exp_before - self.cost()
            })
            && world.ride_stock.materials.get(&self.id) == Some(&self.recipe.mount)
            && self
                .cards
                .iter()
                .all(|id| !world.ride_stock.materials.contains_key(id))
    }
}

impl WorldSnapshot {
    pub fn ride_recipe(&self, id: u32) -> Option<&Recipe> {
        self.ride_recipes.get(self.ride_stock.materials.get(&id)?)
    }

    pub fn ride_order(&self, id: u32, units: u32, now: u64) -> Result<Order, &'static str> {
        let before = self
            .recent_ride_balance(id, now)
            .ok_or("请先刷新灵骑次数")?;
        let recipe = self
            .ride_recipe(id)
            .ok_or("请先在游戏中打开灵骑面板，并刷新官方配方")?;
        if units == 0
            || units > 50
            || recipe.exp == 0
            || recipe.cards == 0
            || recipe.cards > 10
            || recipe.ceiling > 500
            || recipe.battles == 0
            || units > recipe.ceiling.saturating_sub(before) / recipe.battles
        {
            return Err("充能份数无效或将超过上阵次数上限");
        }
        let (exp_before, ts) = self
            .ride_exp
            .filter(|(_, ts)| now.checked_sub(*ts).is_some_and(|age| age <= 30_000))
            .ok_or("请刷新经验池余额")?;
        let cost = recipe
            .exp
            .checked_mul(u64::from(units))
            .ok_or("充能费用无效")?;
        if exp_before < cost {
            return Err("经验池余额不足，未提交充能");
        }
        let need = (units * recipe.cards) as usize;
        let cards = self
            .ride_stock
            .unused
            .get(&recipe.material)
            .and_then(|ids| ids.get(..need))
            .filter(|ids| !ids.contains(&id))
            .ok_or("未培养的对应灵骑卡不足，未提交充能")?
            .to_vec();
        Ok(Order {
            id,
            units,
            cards,
            exp_before,
            before,
            recipe: recipe.clone(),
            sample: (self.rides_observed_ms, ts),
        })
    }
}
