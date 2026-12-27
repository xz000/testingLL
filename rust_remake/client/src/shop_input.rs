//! Bind a shop button to what it actually showed. Key presses build the same
//! orders from the current profile. Nothing here predicts a purchase.
use crate::{audio::AudioCue, Game, MatchState, SkillId};
use game_core::meta::PlayerProfile;
use game_core::shop::{MasteryKind, ShopCommand, ShopRejection};
use game_core::skill::DefTable;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShopOrder {
    // Local guard only. The wire gets its player identity from lockstep.
    player: u32,
    round: u32,
    command: ShopCommand,
}

#[derive(Clone, Copy)]
pub(crate) struct Offers<'a> {
    profile: &'a PlayerProfile,
    round: u32,
}

impl<'a> Offers<'a> {
    pub(crate) fn for_player(meta: &'a MatchState, player: u32) -> Option<Self> {
        Some(Self {
            round: meta.shop_round()?,
            profile: meta.profiles.iter().find(|p| p.player_id == player)?,
        })
    }

    pub(crate) fn order(self, command: ShopCommand) -> ShopOrder {
        ShopOrder {
            player: self.profile.player_id,
            round: self.round,
            command,
        }
    }

    pub(crate) fn skill(self, skill: SkillId) -> Option<ShopOrder> {
        let key = PlayerProfile::key_of_skill(skill)?;
        if !key.tree().is_purchasable() {
            return None;
        }
        let p = self.profile;
        let command = match p.bound_skill(key) {
            None => ShopCommand::Learn(skill),
            Some(other) if other != skill => return None,
            Some(_) => {
                let from_level = p.skill_level(skill);
                let cap = DefTable::max_level(skill) + p.cap_bonus_for(key);
                if from_level < cap {
                    ShopCommand::Upgrade { skill, from_level }
                } else {
                    ShopCommand::BreakCap {
                        skill,
                        from_breaks: p.jordan_breaks_for(key),
                    }
                }
            }
        };
        Some(self.order(command))
    }

    pub(crate) fn form(self, skill: SkillId) -> Option<ShopOrder> {
        let alternate = !*self.profile.forms.get(skill.as_u32() as usize)?;
        DefTable::has_alt(skill).then(|| self.order(ShopCommand::SetForm { skill, alternate }))
    }

    pub(crate) fn research(self, index: usize) -> Option<ShopOrder> {
        let kind = *MasteryKind::ALL.get(index)?;
        Some(self.order(ShopCommand::Research {
            kind,
            from_level: kind.level(self.profile),
        }))
    }
}

impl ShopOrder {
    pub(crate) fn resolve(self, player: u32) -> Option<(u32, ShopCommand)> {
        (player == self.player).then_some((self.round, self.command))
    }

    /// Local play still previews changes on the inactive character. Only
    /// the profile is authoritative. The unified simulation builds the
    /// character from that profile once, when shopping ends.
    pub(crate) fn apply_local(
        self,
        me: u32,
        meta: &mut MatchState,
        world: &mut crate::World,
    ) -> Result<(), ShopRejection> {
        let (round, command) = self.resolve(me).ok_or(ShopRejection::UnknownPlayer)?;
        meta.apply_shop_command(me, round, command)?;
        if let (Some(p), Some(wp)) = (
            meta.profiles.iter().find(|p| p.player_id == me),
            world.players.get_mut(me as usize).filter(|wp| wp.id == me),
        ) {
            match command {
                ShopCommand::SetForm { skill, alternate } => {
                    if let Some(form) = wp.forms.get_mut(skill.as_u32() as usize) {
                        *form = alternate;
                    }
                }
                ShopCommand::Research { .. } => {
                    wp.mastery = [p.mastery.life, p.mastery.range, p.mastery.time];
                }
                ShopCommand::BuyItem(_) | ShopCommand::SellItem(_) => {
                    wp.set_items(&p.items);
                    wp.refresh_derived();
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Game {
    /// Only the authoritative frame can change profiles in the unified room.
    pub(crate) fn submit_shop_order(&mut self, order: ShopOrder) {
        use ShopCommand::*;
        let me = self.self_index();
        if order.player != me || self.meta.shop_round() != Some(order.round) {
            return;
        }
        let command = order.command;
        if let BuyItem(id) | SellItem(id) = command {
            // Preserve the existing guard against buy + sell in one update.
            if self.shop_trade_frame == Some(self.frame) {
                return;
            }
            self.shop_trade_frame = Some(self.frame);
            self.learn_shop_sel = Some(id);
        }
        #[cfg(feature = "unified-ffa")]
        if self.unified.is_some() {
            self.submit_unified_order(order.round, command);
            return;
        }
        let result = order.apply_local(me, &mut self.meta, &mut self.world);
        self.shop_feedback(command, result);
    }

    pub(crate) fn shop_feedback(
        &mut self,
        command: ShopCommand,
        result: Result<(), ShopRejection>,
    ) {
        use ShopCommand::*;
        let me = self.self_index();
        if matches!(result, Err(ShopRejection::StaleOffer)) {
            return;
        }
        let Some(p) = self.meta.profiles.iter().find(|p| p.player_id == me) else {
            return;
        };
        let ok = result.is_ok();
        match command {
            Learn(_) | Upgrade { .. } | BreakCap { .. } if ok => {
                if let BreakCap { skill, .. } = command {
                    eprintln!("[learn] 乔丹之石：{skill:?} 所在槽上限 +2（金 {}）", p.gold);
                }
                self.audio.play(AudioCue::AnnResearch);
            }
            SetForm { skill, alternate } if ok => {
                eprintln!(
                    "[learn] 形态切换 -> {}",
                    DefTable::def_for(skill, alternate).name
                );
            }
            Research { kind, .. } => {
                let index = kind.index();
                if ok {
                    eprintln!("[learn] 精通 {index} 已升级");
                } else {
                    eprintln!(
                        "[learn] 精通 {index} 需要 {} 金或已达上限 {}",
                        p.mastery_cost(index),
                        game_core::meta::Mastery::CAPS[index]
                    );
                }
                self.audio.play(if ok {
                    AudioCue::ShopUpgrade
                } else {
                    AudioCue::UiError
                });
            }
            BuyItem(id) | SellItem(id) if ok => {
                if matches!(command, SellItem(_)) {
                    eprintln!(
                        "[shop] 卖出 {}（+{} 金，余 {}）",
                        id.def().name,
                        id.def().sell,
                        p.gold
                    );
                    self.audio.play(AudioCue::ShopSell);
                } else {
                    eprintln!(
                        "[shop] 购买 {}（-{} 金，余 {}）",
                        id.def().name,
                        id.def().cost,
                        p.gold
                    );
                    self.audio.play(AudioCue::ShopBuy);
                }
            }
            BuyItem(id) => {
                let slots = p.inventory_slots();
                if p.items.len() >= slots
                    && !p.items.iter().any(|it| it.def().family == id.def().family)
                {
                    eprintln!("[shop] 物品格已满（{slots}，背包研究可扩容）");
                } else {
                    eprintln!(
                        "[shop] {} 不可购买（需 {} 金，现有 {}）",
                        id.def().name,
                        id.def().cost,
                        p.gold
                    );
                }
                self.audio.play(AudioCue::UiError);
            }
            _ => {}
        }
    }
}
