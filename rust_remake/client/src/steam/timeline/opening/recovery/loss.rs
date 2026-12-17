//! Unannounced loss of the installed owner. Only a finished match
//! can have an additional terminal notice in the lobby.
//! Once the owner is verified, only that peer can supply the new baseline.
use super::*;
use crate::steam::timeline::TRANSITION;
use crate::steam::{elect_new_host, takeover_slot};
use game_core::progress::PlayerConfig;

// Experimental bound on discarded history, NOT the time to detect a disconnect.
const MAX_ROLLBACK: u64 = 60;

pub(in crate::steam::timeline::opening) mod terminal;

fn peer(id: u64) -> Peer {
    Peer::Steam { id, conn: None }
}

pub(in crate::steam::timeline::opening) struct LobbyView<'a> {
    pub lobby: u64,
    pub owner: u64,
    pub members: &'a [u64],
}

impl LobbyView<'_> {
    fn permits(&self, record: &Opening, me: u64, old: u64) -> bool {
        self.lobby == record.lobby
            && !self.members.contains(&old)
            && self.members.contains(&me)
            && self.members.contains(&self.owner)
            && elect_new_host(self.owner, old, &record.players) != 0
    }
}

fn verify<T: Transport>(
    c: &ClientLockstep<T>,
    state: &Timeline,
    opening: &[u8],
    view: &LobbyView<'_>,
) -> Result<(Opening, u64, u8, u64), FrameError> {
    let record = Opening::decode(opening).ok_or(FrameError::InvalidSetup)?;
    let Peer::Steam { id, .. } = c.transport_ref().local() else {
        return Err(FrameError::InvalidSlot);
    };
    let slot = record
        .players
        .iter()
        .position(|&p| p == id)
        .ok_or(FrameError::InvalidSlot)? as u8;
    takeover_slot(&record.players, state.world.players.len(), id, slot)
        .ok_or(FrameError::InvalidSlot)?;
    let previous = record.client_owner(c, id)?;
    if !view.permits(&record, id, previous)
        || state.next_seq == 0
        || c.expect_seq() != state.next_seq
        || (state.phase() == Phase::Finished && id != view.owner)
    {
        return Err(FrameError::InvalidRecovery);
    }
    Ok((record, id, slot, previous))
}

fn permitted_fork(state: &Timeline, start: u64) -> bool {
    start > 0
        && start != u64::MAX
        && state.phase() != Phase::Finished
        && state.next_seq.saturating_sub(start) <= MAX_ROLLBACK
}

// During intermission the World clock still measures the preceding battle.
// The history limit is shorter than the shortest shop. At most one outcome
// can be unsettled and only if the elected owner actually missed its tick.
fn shop_start(t: &Timeline) -> Option<u64> {
    if !matches!(t.phase(), Phase::Shopping { .. }) || t.meta.is_first_config() {
        return None;
    }
    t.battle_seq.checked_sub(TRANSITION + t.between_ticks)
}

fn battle_start(t: &Timeline) -> Option<u64> {
    if let Some(end) = shop_start(t) {
        let elapsed = t.world.time().to_bits();
        let tick = crate::Fix64::from_num(crate::TICK).to_bits();
        if elapsed <= 0 || elapsed % tick != 0 {
            return None;
        }
        end.checked_sub((elapsed / tick) as u64)
    } else {
        Some(t.battle_seq)
    }
}

fn replaces_settlement(t: &Timeline, fork: u64) -> bool {
    shop_start(t).is_some_and(|end| fork < end)
}

fn valid_round_tail(old: &Timeline, new: &Timeline, start: u64) -> bool {
    let Some(battle) = battle_start(old) else {
        return false;
    };
    let prior = match old.phase() {
        Phase::Battle => old.meta.round_placements.as_slice(),
        Phase::Shopping { .. } => {
            let Some((_, prior)) = old.meta.round_placements.split_last() else {
                return false;
            };
            prior
        }
        _ => return false,
    };
    if start < battle
        || battle_start(new) != Some(battle)
        || new.meta.round != old.meta.round
        || !new.meta.round_placements.starts_with(prior)
        || new.meta.is_first_config()
    {
        return false;
    }
    match new.phase() {
        Phase::Battle => true,
        Phase::Shopping { .. } | Phase::Finished => {
            let end = shop_start(new).unwrap_or(new.next_seq);
            if end <= start || new.meta.round_placements.last() != Some(&new.world.placement()) {
                return false;
            }
            // On identical terminal worlds, a balance-only change with an
            // unchanged loadout needs at least two shop ticks (buy and sell).
            // Do not infer balances from gear once a trade cycle is possible.
            if shop_start(old) == Some(end)
                && old.next_seq.max(new.next_seq) - end < 2
                && game_core::world_ser::world_to_bytes(&old.world)
                    == game_core::world_ser::world_to_bytes(&new.world)
            {
                for (a, b) in old.meta.profiles.iter().zip(&new.meta.profiles) {
                    if a.gold != b.gold {
                        let mut loadout = PlayerConfig::from_profile(a);
                        loadout.gold = i64::from(b.gold);
                        if loadout == PlayerConfig::from_profile(b) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        Phase::Transition { .. } => false,
    }
}

pub(super) fn valid_replacement(old: &Timeline, new: &Timeline, start: u64) -> bool {
    if !permitted_fork(old, start) {
        return false;
    }
    // A follower can also be just BEFORE settlement when the successor's
    // answer already includes it. Keep all the follower's prior rounds.
    if replaces_settlement(old, start)
        || (old.phase() == Phase::Battle
            && (shop_start(new).is_some() || new.phase() == Phase::Finished))
    {
        return valid_round_tail(old, new, start);
    }
    if old.battle_seq != new.battle_seq
        || old.meta.round_placements != new.meta.round_placements
        || old.meta.first_blood_taken != new.meta.first_blood_taken
    {
        return false;
    }
    let shop = start < old.battle_seq.saturating_sub(TRANSITION);
    // Losing only frozen ticks cannot explain a change to terrain, HP or gear.
    if !shop && old.next_seq <= old.battle_seq && new.next_seq <= old.battle_seq {
        return old.save().packed == new.save().packed;
    }
    old.meta
        .profiles
        .iter()
        .zip(&new.meta.profiles)
        .all(|(before, after)| {
            if before == after {
                return true;
            }
            if !shop {
                return false;
            }
            // Strip only the known shop fields for comparison. Never apply a
            // client's own profile on top of the elected owner's actual World.
            let mut copy = before.clone();
            PlayerConfig::from_profile(after).apply_to(&mut copy);
            copy == *after
        })
}

/// The elected player consumes already delivered, contiguous old frames first.
/// A fresh role never inherits pending input, hashes or a speculative cache.
pub(in crate::steam::timeline::opening) fn promote<T: Transport>(
    c: ClientLockstep<T>,
    state: &mut Timeline,
    opening: &[u8],
    view: LobbyView<'_>,
    buf: &mut [u8],
) -> Result<HostLockstep<T>, FrameError> {
    promote_with_terminal(c, state, opening, view, buf, None).map(|(h, _)| h)
}

pub(in crate::steam::timeline::opening) fn promote_with_terminal<T: Transport>(
    mut c: ClientLockstep<T>,
    state: &mut Timeline,
    opening: &[u8],
    view: LobbyView<'_>,
    buf: &mut [u8],
    from_old_owner: Option<&[u8]>,
) -> Result<(HostLockstep<T>, Option<FrameData>), FrameError> {
    let (record, me, slot, previous) = verify(&c, state, opening, &view)?;
    if view.owner != me {
        return Err(FrameError::InvalidSlot);
    }
    // The optional lobby notice experiment only authenticates the opening owner.
    if from_old_owner.is_some() && previous != record.players[0] {
        return Err(FrameError::InvalidRecovery);
    }
    c.pump_frames(buf).map_err(|_| FrameError::Transport)?;
    for _ in 0..c.pending_len() {
        if state.phase() == Phase::Finished {
            break;
        }
        let Some(frame) = c.step_frame(buf).map_err(|_| FrameError::Transport)? else {
            break;
        };
        state.apply_frame(state.next_seq, &frame)?;
    }
    if c.expect_seq() != state.next_seq {
        return Err(FrameError::InvalidRecovery);
    }
    // The old authority can deliver its final checkpoint without the last
    // Frame. Accept only a complete, same-match result. Never import a newer
    // speculative combat/shop snapshot or overwrite an existing result.
    if let Some((data, n)) = c.cached_snapshot().filter(|(_, n)| *n > state.next_seq) {
        let result = state
            .decode_recovery(opening, &data, n)
            .filter(|t| t.phase() == Phase::Finished)
            .ok_or(FrameError::InvalidRecovery)?;
        *state = result;
    }
    let mut recovered = None;
    if let Some(notice) = from_old_owner.filter(|_| state.phase() != Phase::Finished) {
        let (final_state, entries) = terminal::replay(state, opening, notice)?;
        *state = final_state;
        recovered = Some(entries);
    }
    let seq = state.next_seq;
    let boundary = state.recovery_bytes(opening);
    // HostLockstep::takeover prefers a cached snapshot on ties. A cache we
    // have not applied is not authority to skip or replace our last tick.
    if c.cached_snapshot()
        .is_some_and(|(data, n)| n == seq && data != boundary)
    {
        return Err(FrameError::InvalidRecovery);
    }
    let ids = record.players;
    let mut indices = Vec::new();
    let mut peers = Vec::new();
    let mut dropped = Vec::new();
    let mut identities = Vec::new();
    for (i, &id) in ids.iter().enumerate() {
        if id == me {
            continue;
        }
        let present = view.members.contains(&id);
        indices.push(i as u8);
        peers.push(present.then_some(peer(id)));
        dropped.push(!present);
        identities.push(Some(id));
    }
    let mut h = HostLockstep::takeover(
        c,
        slot,
        ids.len(),
        indices,
        peers,
        dropped,
        identities,
        Some((boundary, seq)),
    );
    h.set_local_identity(me);
    h.set_unified_input_phase(state.input_phase());
    if h.next_seq() != seq || h.participant_ids(me) != ids {
        return Err(FrameError::InvalidRecovery);
    }
    h.broadcast_takeover(seq, ids);
    Ok((h, recovered))
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::steam::timeline::opening) struct Restored {
    pub fork: u64,
    pub discarded: u64,
    pub shop_changed: bool,
    pub replaced_settlement: bool,
}

#[derive(Clone, Copy)]
enum Awaiting {
    Takeover,
    Snapshot(u64),
    Closed,
}
/// Keep normal frame consumption inaccessible until Snapshot + Resync commit.
/// The caller's migration deadline bounds the wait.
pub(in crate::steam::timeline::opening) struct Waiting<'a, T: Transport> {
    client: Option<ClientLockstep<T>>,
    state: &'a mut Timeline,
    opening: &'a [u8],
    record: Opening,
    slot: u8,
    owner: u64,
    previous_owner: u64,
    awaiting: Awaiting,
}

impl<'a, T: Transport> Waiting<'a, T> {
    pub fn begin(
        mut c: ClientLockstep<T>,
        state: &'a mut Timeline,
        opening: &'a [u8],
        view: LobbyView<'_>,
    ) -> Result<Self, FrameError> {
        let (record, me, slot, previous_owner) = verify(&c, state, opening, &view)?;
        if me == view.owner {
            return Err(FrameError::InvalidSlot);
        }
        let early = c.take_latest_takeover();
        c.retarget_host(peer(view.owner));
        if let Some((from, seq, ids)) = early {
            if from == c.host_peer() && ids == record.players {
                c.cache_takeover(from, seq, ids);
            }
        }
        Ok(Self {
            client: Some(c),
            state,
            opening,
            record,
            slot,
            owner: view.owner,
            previous_owner,
            awaiting: Awaiting::Takeover,
        })
    }

    pub fn transport(&self) -> Option<&T> {
        self.client.as_ref().map(ClientLockstep::transport_ref)
    }

    pub fn poll(
        &mut self,
        view: LobbyView<'_>,
        buf: &mut [u8],
    ) -> Result<Option<(ClientLockstep<T>, Restored)>, FrameError> {
        let me = self.record.players[self.slot as usize];
        if view.owner != self.owner || !view.permits(&self.record, me, self.previous_owner) {
            return Err(FrameError::InvalidRecovery);
        }
        let c = self.client.as_mut().ok_or(FrameError::InvalidRecovery)?;
        if matches!(self.awaiting, Awaiting::Takeover) {
            let proposal = match c.take_latest_takeover() {
                Some(p) => Some(p),
                None => c.recv_takeover(buf).map_err(|_| FrameError::Transport)?,
            };
            let Some((from, seq, ids)) = proposal else {
                return Ok(None);
            };
            if from != peer(self.owner) {
                return Ok(None);
            }
            if ids != self.record.players || !permitted_fork(self.state, seq) {
                return Err(FrameError::InvalidRecovery);
            }
            c.send_reconnect_req(me)
                .map_err(|_| FrameError::Transport)?;
            self.awaiting = Awaiting::Snapshot(seq);
            return Ok(None);
        }
        let Awaiting::Snapshot(fork) = self.awaiting else {
            return Err(FrameError::InvalidRecovery);
        };
        let mut error = None;
        let candidate = c
            .recv_rejoined_with(buf, |bytes, seq, slot, uplink| {
                let restored = self
                    .state
                    .decode_snapshot(self.opening, bytes, seq, Some(fork))
                    .filter(|_| self.slot == slot && slot == uplink);
                if restored.is_none() {
                    error = Some(FrameError::InvalidRecovery);
                }
                restored
            })
            .map_err(|_| FrameError::Transport)?;
        if let Some(reason) = error {
            self.awaiting = Awaiting::Closed;
            return Err(reason);
        }
        let Some(next) = candidate else {
            return Ok(None);
        };
        let discarded = self.state.next_seq.saturating_sub(fork);
        let replaced_settlement = replaces_settlement(self.state, fork);
        let slot = self.slot as usize;
        let mut before = PlayerConfig::from_profile(&self.state.meta.profiles[slot]);
        let after = PlayerConfig::from_profile(&next.meta.profiles[slot]);
        if replaced_settlement {
            // A revoked award alone is not a lost purchase.
            before.gold = after.gold;
        }
        let touched_shop =
            replaced_settlement || fork < self.state.battle_seq.saturating_sub(TRANSITION);
        let shop_changed = discarded > 0 && touched_shop && before != after;
        *self.state = next;
        let client = self.client.take().ok_or(FrameError::InvalidRecovery)?;
        Ok(Some((
            client,
            Restored {
                fork,
                discarded,
                shop_changed,
                replaced_settlement,
            },
        )))
    }
}
