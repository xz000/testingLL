//! Per-slot payloads after the unified opening. Input and Frame carry the
//! same bytes. Slot identity belongs to Lockstep, never to a client order.
use game_core::{
    item::ItemId,
    netcode::{decode_player_input, encode_player_input},
    shop::{MasteryKind, ShopCommand},
    skill::SkillId,
    world::PlayerInput,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputPhase {
    Shop(u32),
    Frozen,
    Battle(u32),
    // Results still serve snapshots and cached frames, but never emit new ticks.
    Finished,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Action {
    #[default]
    Idle,
    Shop {
        round: u32,
        command: ShopCommand,
    },
    Battle {
        round: u32,
        input: PlayerInput,
    },
}

impl Action {
    pub fn encode(&self) -> Vec<u8> {
        use ShopCommand::*;
        let (round, command) = match *self {
            Self::Idle => return encode_player_input(&PlayerInput::default()),
            Self::Battle { round, ref input } => {
                return battle_bytes(round, encode_player_input(input));
            }
            Self::Shop { round, command } => (round, command),
        };
        let (op, id, from) = match command {
            Learn(s) => (1, s.as_u32(), 0),
            Upgrade { skill, from_level } => (2, skill.as_u32(), from_level),
            BreakCap { skill, from_breaks } => (3, skill.as_u32(), from_breaks.into()),
            SetForm { skill, alternate } => (4, skill.as_u32(), alternate.into()),
            Research { kind, from_level } => (
                5,
                match kind {
                    MasteryKind::Life => 0,
                    MasteryKind::Area => 1,
                    MasteryKind::Range => 2,
                    MasteryKind::Backpack => 3,
                },
                from_level.into(),
            ),
            BuyItem(i) => (6, i.as_u32(), 0),
            SellItem(i) => (7, i.as_u32(), 0),
        };
        let mut out = Vec::with_capacity(14);
        out.extend([b'S', op]);
        out.extend(round.to_be_bytes());
        out.extend(id.to_be_bytes());
        out.extend(from.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        use ShopCommand::*;
        let word = |offset| {
            Some(u32::from_be_bytes(
                bytes.get(offset..offset + 4)?.try_into().ok()?,
            ))
        };
        match bytes.first()? {
            b'S' if bytes.len() == 14 => {
                let round = word(2)?;
                if round == 0 {
                    return None;
                }
                let id = word(6)?;
                let from = word(10)?;
                let skill = || {
                    let s = SkillId::from_u32(id);
                    (s != SkillId::_Reserved && s.as_u32() == id).then_some(s)
                };
                let command = match bytes[1] {
                    1 if from == 0 => Learn(skill()?),
                    2 => Upgrade {
                        skill: skill()?,
                        from_level: from,
                    },
                    3 => BreakCap {
                        skill: skill()?,
                        from_breaks: from.try_into().ok()?,
                    },
                    4 if from <= 1 => SetForm {
                        skill: skill()?,
                        alternate: from == 1,
                    },
                    5 => Research {
                        kind: match id {
                            0 => MasteryKind::Life,
                            1 => MasteryKind::Area,
                            2 => MasteryKind::Range,
                            3 => MasteryKind::Backpack,
                            _ => return None,
                        },
                        from_level: from.try_into().ok()?,
                    },
                    6 if from == 0 => BuyItem(ItemId::from_u32(id)?),
                    7 if from == 0 => SellItem(ItemId::from_u32(id)?),
                    _ => return None,
                };
                Some(Self::Shop { round, command })
            }
            b'B' => {
                let round = word(1)?;
                let input = decode_player_input(&bytes[5..]).ok()?;
                let action = Self::Battle { round, input };
                (round != 0 && action.encode() == bytes).then_some(action)
            }
            // Keep the ordinary idle placeholder for silent/dropped peers.
            0 if bytes == Self::Idle.encode() => Some(Self::Idle),
            _ => None,
        }
    }
}

pub(crate) fn battle_bytes(round: u32, bytes: Vec<u8>) -> Vec<u8> {
    if bytes == encode_player_input(&PlayerInput::default()) {
        return bytes;
    }
    let mut out = Vec::with_capacity(5 + bytes.len());
    out.push(b'B');
    out.extend(round.to_be_bytes());
    out.extend(bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ShopCommand::*;
    use SkillId::S008;
    #[test]
    fn every_order_has_one_encoding_and_no_player_field() {
        for command in [
            Learn(S008),
            Upgrade {
                skill: S008,
                from_level: 2,
            },
            BreakCap {
                skill: S008,
                from_breaks: 1,
            },
            SetForm {
                skill: S008,
                alternate: true,
            },
            Research {
                kind: MasteryKind::Backpack,
                from_level: 0,
            },
            BuyItem(ItemId::Boots1),
            SellItem(ItemId::Boots2),
        ] {
            let order = Action::Shop { round: 77, command };
            let mut bytes = order.encode();
            assert_eq!(Action::decode(&bytes), Some(order));
            for end in 0..bytes.len() {
                assert_eq!(Action::decode(&bytes[..end]), None);
            }
            let original = bytes.clone();
            bytes[6..10].fill(255);
            assert_eq!(Action::decode(&bytes), None);
            bytes = original;
            bytes.push(0);
            assert_eq!(Action::decode(&bytes), None);
        }
    }

    #[test]
    fn noncanonical_and_cross_format_inputs_rejected() {
        let mut form = Action::Shop {
            round: 1,
            command: SetForm {
                skill: S008,
                alternate: false,
            },
        }
        .encode();
        form[13] = 2;
        assert!(Action::decode(&form).is_none());
        let stop = PlayerInput {
            stop_move: true,
            ..Default::default()
        };
        assert!(Action::decode(&encode_player_input(&stop)).is_none());
        let battle = Action::Battle {
            round: 7,
            input: stop,
        };
        let mut bytes = battle.encode();
        assert_eq!(Action::decode(&bytes), Some(battle));
        bytes.push(0);
        assert!(Action::decode(&bytes).is_none());
    }
}
