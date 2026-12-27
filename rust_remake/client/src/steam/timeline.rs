//! Experimental unified FFA timeline. The frame-zero payload lives
//! in opening. Subsequent frames use the compact World slots assigned there.
use crate::{
    initial_steam_state, prepare_battle_world, settle_steam_round_frame, Fix64, MatchConfig,
    MatchPhase, MatchState, PlayerInput, World, STEAM_MAX_PLAYERS, STEAM_SHOP_TRANSITION_SECS,
    TICK,
};
use game_core::shop::ShopRejection;
use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
use net::unified::{Action, InputPhase};

mod opening;
#[cfg(feature = "unified-ffa")]
pub(crate) use opening::gui;

const HZ: u64 = 60;
const TRANSITION: u64 = (STEAM_SHOP_TRANSITION_SECS * HZ as f64) as u64;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Phase {
    Shopping { round: u32, left: u64 },
    Transition { left: u64 },
    Battle,
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
enum FrameError {
    InvalidSetup,
    Transport,
    InvalidRecovery,
    OutOfOrder { expected: u64 },
    WrongSlotCount,
    InvalidSlot,
    Finished,
    SequenceExhausted,
}

#[derive(Debug, PartialEq, Eq)]
enum Rejection {
    Shop(ShopRejection),
    WrongPhase,
    WrongRound,
}

// Snapshot bytes remain v116. Keep both cursors alongside them in memory.
// A bare World + Meta cannot distinguish the start and end of a frozen transition.
#[derive(Clone, PartialEq, Eq)]
struct Recovery {
    next_seq: u64,
    battle_seq: u64,
    packed: Vec<u8>,
}

// GUI owns the displayed World and Meta. Advancing a frame borrows those
// two values directly, with no local prediction or second copy of the world.
struct FrameClock {
    next_seq: u64,
    battle_seq: u64,
    between_ticks: u64,
}

struct Timeline {
    world: World,
    meta: MatchState,
    next_seq: u64,
    // First seq allowed to step physics in this round, inclusive.
    battle_seq: u64,
    between_ticks: u64,
}

fn shop_ticks(seconds: f64) -> Result<u64, FrameError> {
    // Room settings are whole seconds. Reject an invalid duration up front
    // rather than giving peers different rounding decisions at the deadline.
    if !(5.0..=180.0).contains(&seconds) || seconds.fract() != 0.0 {
        return Err(FrameError::InvalidSetup);
    }
    Ok(seconds as u64 * HZ)
}

impl Timeline {
    fn validated_ticks(cfg: &MatchConfig, players: usize) -> Result<(u64, u64), FrameError> {
        if !(2..=usize::from(STEAM_MAX_PLAYERS)).contains(&players)
            || cfg.game_mode != 1
            || cfg.team_count != 1
            || cfg.total_rounds == 0
            || ![
                cfg.base_regen,
                cfg.damage_mult,
                cfg.knockback_mult,
                cfg.lava_damage_mult,
                cfg.shrink_delay_secs,
                cfg.shrink_total_secs,
            ]
            .iter()
            .all(|v| v.is_finite())
        {
            return Err(FrameError::InvalidSetup);
        }
        let battle_seq = shop_ticks(cfg.first_round_time_secs)? + TRANSITION;
        let between_ticks = shop_ticks(cfg.between_rounds_time_secs)?;
        Ok((battle_seq, between_ticks))
    }

    // Called once after the roster and settings have been committed.
    fn start(cfg: MatchConfig, players: usize, seed: u64) -> Result<Self, FrameError> {
        let (battle_seq, between_ticks) = Self::validated_ticks(&cfg, players)?;
        let (world, mut meta) =
            initial_steam_state(players, seed, cfg.game_mode, cfg.base_regen, cfg);
        meta.begin_first_round_config();
        Ok(Self {
            world,
            meta,
            next_seq: 0,
            battle_seq,
            between_ticks,
        })
    }

    fn clock(&self) -> FrameClock {
        FrameClock {
            next_seq: self.next_seq,
            battle_seq: self.battle_seq,
            between_ticks: self.between_ticks,
        }
    }

    fn phase(&self) -> Phase {
        self.clock().phase(&self.meta)
    }

    fn input_phase(&self) -> InputPhase {
        self.clock().input_phase(&self.meta)
    }

    fn apply(&mut self, seq: u64, slots: &[Action]) -> Result<Vec<(u8, Rejection)>, FrameError> {
        let mut clock = self.clock();
        let result = clock.apply(&mut self.world, &mut self.meta, seq, slots)?;
        self.next_seq = clock.next_seq;
        self.battle_seq = clock.battle_seq;
        Ok(result)
    }

    fn apply_frame(
        &mut self,
        seq: u64,
        frame: &net::FrameData,
    ) -> Result<Vec<(u8, Rejection)>, FrameError> {
        let mut clock = self.clock();
        let result = clock.apply_frame(&mut self.world, &mut self.meta, seq, frame)?;
        self.next_seq = clock.next_seq;
        self.battle_seq = clock.battle_seq;
        Ok(result)
    }

    #[cfg(test)]
    fn apply_host_frame<T: net::Transport>(
        &mut self,
        host: &mut net::HostLockstep<T>,
        seq: u64,
        frame: &net::FrameData,
    ) -> Result<Vec<(u8, Rejection)>, FrameError> {
        let rejected = self.apply_frame(seq, frame)?;
        host.set_unified_input_phase(self.input_phase());
        Ok(rejected)
    }
}

impl FrameClock {
    /// Phase of the *next* frame, independent of render time or other peers.
    fn phase(&self, meta: &MatchState) -> Phase {
        if meta.phase == MatchPhase::Finished {
            return Phase::Finished;
        }
        match self.battle_seq.saturating_sub(self.next_seq) {
            0 => Phase::Battle,
            left if left <= TRANSITION => Phase::Transition { left },
            remaining => Phase::Shopping {
                round: meta.round + u32::from(!meta.is_first_config()),
                left: remaining - TRANSITION,
            },
        }
    }

    /// Authoritative frames are dense and in compact player order. Decode the
    /// whole frame before charging anyone, including when filling a gap.
    fn apply_frame(
        &mut self,
        world: &mut World,
        meta: &mut MatchState,
        seq: u64,
        frame: &net::FrameData,
    ) -> Result<Vec<(u8, Rejection)>, FrameError> {
        if frame.len() != world.players.len() {
            return Err(FrameError::WrongSlotCount);
        }
        let actions = frame
            .iter()
            .enumerate()
            .map(|(slot, (index, payload))| {
                if slot != usize::from(*index) {
                    return Err(FrameError::InvalidSlot);
                }
                Action::decode(payload).ok_or(FrameError::InvalidSlot)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.apply(world, meta, seq, &actions)
    }

    fn input_phase(&self, meta: &MatchState) -> InputPhase {
        match self.phase(meta) {
            Phase::Shopping { round, .. } => InputPhase::Shop(round),
            Phase::Battle => InputPhase::Battle(meta.round),
            Phase::Transition { .. } => InputPhase::Frozen,
            Phase::Finished => InputPhase::Finished,
        }
    }

    /// A malformed frame changes nothing. A legal frame can contain invalid
    /// individual actions: reject those slots and still consume the frame once.
    /// An empty slice is an authoritative idle tick, never a missing packet.
    fn apply(
        &mut self,
        world: &mut World,
        meta: &mut MatchState,
        seq: u64,
        slots: &[Action],
    ) -> Result<Vec<(u8, Rejection)>, FrameError> {
        if seq != self.next_seq {
            return Err(FrameError::OutOfOrder {
                expected: self.next_seq,
            });
        }
        if !slots.is_empty() && slots.len() != world.players.len() {
            return Err(FrameError::WrongSlotCount);
        }
        let phase = self.phase(meta);
        if phase == Phase::Finished {
            return Err(FrameError::Finished);
        }
        let next = seq.checked_add(1).ok_or(FrameError::SequenceExhausted)?;
        let next_battle = next
            .checked_add(self.between_ticks + TRANSITION)
            .ok_or(FrameError::SequenceExhausted)?;

        let mut rejected = Vec::new();
        let mut inputs = if phase == Phase::Battle {
            vec![PlayerInput::default(); world.players.len()]
        } else {
            Vec::new()
        };
        for (slot, action) in slots.iter().enumerate() {
            let result = match (phase, action) {
                (_, Action::Idle) => continue,
                (Phase::Shopping { .. }, Action::Shop { round, command }) => meta
                    .apply_shop_command(slot as u32, *round, *command)
                    .map_err(Rejection::Shop),
                (Phase::Battle, Action::Battle { round, input }) if *round == meta.round => {
                    inputs[slot] = input.clone();
                    Ok(())
                }
                (Phase::Battle, Action::Battle { .. }) => Err(Rejection::WrongRound),
                _ => Err(Rejection::WrongPhase),
            };
            if let Err(reason) = result {
                rejected.push((slot as u8, reason));
            }
        }

        match phase {
            Phase::Shopping { left: 1, .. } => {
                // The final order is included. Apply equipment and roll terrain
                // exactly once, then freeze the resulting world for 180 frames.
                meta.learn_remaining = 0.0;
                if meta.is_first_config() {
                    meta.finish_first_round_config();
                } else {
                    meta.start_next_round();
                }
                prepare_battle_world(world, meta);
            }
            Phase::Shopping { left, .. } => {
                meta.learn_remaining = (left - 1) as f64 / HZ as f64;
            }
            Phase::Transition { .. } => {}
            Phase::Battle => {
                world.step(inputs, Fix64::from_num(TICK));
                if settle_steam_round_frame(world, meta, seq) && meta.phase == MatchPhase::Learning
                {
                    self.battle_seq = next_battle;
                }
            }
            Phase::Finished => return Err(FrameError::Finished),
        }
        self.next_seq = next;
        Ok(rejected)
    }
}

impl FrameClock {
    fn capture(&self, world: &World, meta: &MatchState) -> Recovery {
        Recovery {
            next_seq: self.next_seq,
            battle_seq: self.battle_seq,
            packed: pack_snapshot(&world_to_bytes(world), meta),
        }
    }
}

impl Timeline {
    fn save(&self) -> Recovery {
        self.clock().capture(&self.world, &self.meta)
    }

    /// Restore an already committed state without running startup, rolling
    /// layouts, granting gold or replaying a terminal tick.
    fn restore(saved: &Recovery) -> Result<Self, FrameError> {
        let (world, meta) =
            snapshot_from_bytes(&saved.packed).ok_or(FrameError::InvalidRecovery)?;
        let first = shop_ticks(meta.config.first_round_time_secs)?;
        let between_ticks = shop_ticks(meta.config.between_rounds_time_secs)?;
        if world.mode != 1
            || meta.config.game_mode != 1
            || meta.config.team_count != 1
            || meta.round == 0
            || meta.round > meta.config.total_rounds
            || world.round_number != meta.round
            || world.players.len() != meta.profiles.len()
            || !(2..=usize::from(STEAM_MAX_PLAYERS)).contains(&world.players.len())
            || world
                .players
                .iter()
                .zip(&meta.profiles)
                .enumerate()
                .any(|(id, (p, profile))| p.id != id as u32 || p.id != profile.player_id)
        {
            return Err(FrameError::InvalidRecovery);
        }
        let state = Self {
            world,
            meta,
            next_seq: saved.next_seq,
            battle_seq: saved.battle_seq,
            between_ticks,
        };
        let meta = &state.meta;
        let completed = meta.round_placements.len();
        // World::step adds exactly one fixed tick, reset_round clears it.
        // During intermission World still belongs to the preceding round, so
        // the next round's battle_seq cannot be used to validate its time.
        if meta.phase != MatchPhase::Learning {
            let steps = state.next_seq.saturating_sub(state.battle_seq);
            let expected_time = i128::from(steps) * i128::from(Fix64::from_num(TICK).to_bits());
            if i128::from(state.world.time().to_bits()) != expected_time
                || (meta.round == 1 && state.battle_seq != first + TRANSITION)
            {
                return Err(FrameError::InvalidRecovery);
            }
        }
        let valid = match state.phase() {
            Phase::Shopping { left, .. } => {
                let limit = if meta.is_first_config() {
                    first
                } else {
                    between_ticks
                };
                meta.phase == MatchPhase::Learning
                    && left <= limit
                    && meta.learn_remaining == left as f64 / HZ as f64
                    && if meta.is_first_config() {
                        meta.round == 1 && completed == 0 && state.battle_seq == first + TRANSITION
                    } else {
                        meta.round < meta.config.total_rounds
                            && completed == meta.round as usize
                            && state.world.round_over()
                    }
            }
            Phase::Transition { .. } | Phase::Battle => {
                meta.phase == MatchPhase::Fighting
                    && !meta.is_first_config()
                    && completed + 1 == meta.round as usize
                    && !state.world.round_over()
            }
            Phase::Finished => {
                !meta.is_first_config()
                    && meta.round == meta.config.total_rounds
                    && completed == meta.round as usize
                    && state.world.round_over()
                    && state.next_seq > state.battle_seq
            }
        };
        valid.then_some(state).ok_or(FrameError::InvalidRecovery)
    }
}

#[cfg(test)]
mod tests;
