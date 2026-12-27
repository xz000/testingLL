//! Deterministic shop operations on match profiles. The caller supplies the
//! authenticated player's id and the shop round from the authoritative frame.
//! No local selection, price, client timer, or predicted next action is consulted.
//! A precondition prevents a second press from buying a different offer. It
//! does not deduplicate a command replayed after a sell and repurchase.

use crate::item::ItemId;
use crate::meta::{MatchPhase, MatchState, PlayerProfile};
use crate::skill::{CastKey, DefTable, SkillId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasteryKind {
    Life,
    Area,
    Range,
    Backpack,
}

impl MasteryKind {
    // Same order as Mastery::COSTS and the growth page.
    pub const ALL: [Self; 4] = [Self::Life, Self::Area, Self::Range, Self::Backpack];

    pub fn index(self) -> usize {
        match self {
            Self::Life => 0,
            Self::Area => 1,
            Self::Range => 2,
            Self::Backpack => 3,
        }
    }

    pub fn level(self, profile: &PlayerProfile) -> u8 {
        profile.mastery.at(self.index())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShopCommand {
    Learn(SkillId),
    Upgrade { skill: SkillId, from_level: u32 },
    BreakCap { skill: SkillId, from_breaks: u8 },
    SetForm { skill: SkillId, alternate: bool },
    Research { kind: MasteryKind, from_level: u8 },
    BuyItem(ItemId),
    SellItem(ItemId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShopRejection {
    Closed,
    WrongRound,
    UnknownPlayer,
    StaleOffer,
    Unavailable,
}

impl MatchState {
    /// Between rounds, the scoreboard still names the round just settled.
    pub fn shop_round(&self) -> Option<u32> {
        if self.phase != MatchPhase::Learning {
            return None;
        }
        self.round.checked_add(u32::from(!self.is_first_config()))
    }

    /// Apply exactly one action. During the first shop, round is already 1.
    /// Subsequent shops still carry the number of the round just settled.
    pub fn apply_shop_command(
        &mut self,
        player_id: u32,
        shop_round: u32,
        command: ShopCommand,
    ) -> Result<(), ShopRejection> {
        if self.phase != MatchPhase::Learning {
            return Err(ShopRejection::Closed);
        }
        if self.shop_round() != Some(shop_round) {
            return Err(ShopRejection::WrongRound);
        }
        let profile = self
            .profiles
            .iter_mut()
            .find(|p| p.player_id == player_id)
            .ok_or(ShopRejection::UnknownPlayer)?;
        command.apply(profile)
    }
}

fn shop_key(skill: SkillId) -> Result<CastKey, ShopRejection> {
    PlayerProfile::key_of_skill(skill)
        .filter(|key| key.tree().is_purchasable())
        .ok_or(ShopRejection::Unavailable)
}

impl ShopCommand {
    fn apply(self, profile: &mut PlayerProfile) -> Result<(), ShopRejection> {
        use ShopRejection::{StaleOffer, Unavailable};

        let changed = match self {
            Self::Learn(skill) => {
                let key = shop_key(skill)?;
                if skill.as_u32() as usize >= profile.skill_levels.len() {
                    return Err(Unavailable);
                }
                if profile.bound_skill(key).is_some() {
                    return Err(StaleOffer);
                }
                profile.purchase_skill(key, skill)
            }
            Self::Upgrade { skill, from_level } => {
                // Profiles initialize every level to 1, including unowned spells.
                if from_level == 0
                    || profile.bound_skill(shop_key(skill)?) != Some(skill)
                    || profile.skill_levels.get(skill.as_u32() as usize) != Some(&from_level)
                {
                    return Err(StaleOffer);
                }
                let cost = profile.upgrade_cost_escalated(skill);
                profile.upgrade_skill(skill, cost)
            }
            Self::BreakCap { skill, from_breaks } => {
                let key = shop_key(skill)?;
                if profile.bound_skill(key) != Some(skill)
                    || profile.jordan_breaks_for(key) != from_breaks
                {
                    return Err(StaleOffer);
                }
                // Match the shop button: only offer a breakthrough at the cap.
                let cap = DefTable::max_level(skill) + profile.cap_bonus_for(key);
                if from_breaks == u8::MAX
                    || profile.skill_levels.get(skill.as_u32() as usize) != Some(&cap)
                {
                    return Err(Unavailable);
                }
                profile.break_cap_for(skill)
            }
            Self::SetForm { skill, alternate } => {
                // The shop permits selecting a form before buying the spell.
                shop_key(skill)?;
                if !DefTable::has_alt(skill) {
                    return Err(Unavailable);
                }
                let form = profile
                    .forms
                    .get_mut(skill.as_u32() as usize)
                    .ok_or(Unavailable)?;
                if *form == alternate {
                    return Err(StaleOffer);
                }
                *form = alternate;
                true
            }
            Self::Research { kind, from_level } => {
                let index = kind.index();
                if kind.level(profile) != from_level {
                    return Err(StaleOffer);
                }
                profile.buy_mastery(index)
            }
            // The exact tier is part of the item id. Never infer "buy next"
            // or "sell whatever is in this family" at execution time.
            Self::BuyItem(item) => profile.buy_item(item),
            Self::SellItem(item) => profile.sell_item(item),
        };
        changed.then_some(()).ok_or(Unavailable)
    }
}

#[cfg(test)]
mod tests;
