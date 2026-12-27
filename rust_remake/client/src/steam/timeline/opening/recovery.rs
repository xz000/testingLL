//! Recovery after a verified opening. The outer Snapshot and Resync
//! still go through Lockstep. The original opening belongs to the receiver,
//! never to the peer asking to be assigned a slot.
use super::super::{Phase, Recovery};
use super::*;
use net::HostLockstep;
use net::{ClientLockstep, Peer, Transport};

pub(super) mod loss;

pub(super) struct LobbyView<'a> {
    pub lobby: u64,
    pub owner: u64,
    pub members: &'a [u64],
}

pub(super) fn check_view(
    view: &LobbyView<'_>,
    lobby: u64,
    owner: u64,
    me: u64,
) -> Result<(), FrameError> {
    if view.lobby != lobby
        || view.owner != owner
        || owner == me
        || !view.members.contains(&me)
        || !view.members.contains(&owner)
    {
        return Err(FrameError::InvalidRecovery);
    }
    Ok(())
}

pub(super) fn prepare_rejoin<T: Transport>(
    client: &mut ClientLockstep<T>,
    state: &Timeline,
    opening: &[u8],
    view: LobbyView<'_>,
) -> Result<u8, FrameError> {
    let record = Opening::decode(opening).ok_or(FrameError::InvalidSetup)?;
    let Peer::Steam { id: me, conn: None } = client.transport_ref().local() else {
        return Err(FrameError::InvalidSlot);
    };
    let owner = view.owner;
    check_view(&view, record.lobby, owner, me)?;
    if !matches!(client.host_peer(), Peer::Steam {id,conn:None} if id == owner)
        || !record.players.contains(&owner)
        || state.next_seq == 0
        || state.phase() == Phase::Finished
        || state.meta.config != record.rules
        || state.world.players.len() != record.players.len()
    {
        return Err(FrameError::InvalidRecovery);
    }
    let slot = record
        .players
        .iter()
        .position(|&id| id == me)
        .ok_or(FrameError::InvalidSlot)?;
    client.set_my_index(slot as u8);
    client.set_start_seq(state.next_seq);
    client
        .send_reconnect_req(me)
        .map_err(|_| FrameError::Transport)?;
    Ok(slot as u8)
}

#[cfg(test)]
/// The player left the lobby, kept the verified opening and local state, and
/// got a new transport on return. A one-shot Takeover may never have been
/// addressed to this player. Only allow normal forward recovery here.
pub(super) struct Rejoining<'a, T: Transport> {
    client: Option<ClientLockstep<T>>,
    state: &'a mut Timeline,
    opening: &'a [u8],
    lobby: u64,
    owner: u64,
    me: u64,
}

#[cfg(test)]
impl<'a, T: Transport> Rejoining<'a, T> {
    pub(super) fn begin(
        transport: T,
        state: &'a mut Timeline,
        opening: &'a [u8],
        view: loss::LobbyView<'_>,
    ) -> Result<Self, FrameError> {
        let owner = view.owner;
        let Peer::Steam { id: me, .. } = transport.local() else {
            return Err(FrameError::InvalidSlot);
        };
        let mut c = ClientLockstep::new(
            transport,
            0,
            Peer::Steam {
                id: owner,
                conn: None,
            },
        );
        let lobby = view.lobby;
        prepare_rejoin(&mut c, state, opening, view)?;
        Ok(Self {
            client: Some(c),
            state,
            opening,
            lobby,
            owner,
            me,
        })
    }

    pub(super) fn transport(&self) -> Option<&T> {
        self.client.as_ref().map(ClientLockstep::transport_ref)
    }

    pub(super) fn poll(
        &mut self,
        view: loss::LobbyView<'_>,
        buf: &mut [u8],
    ) -> Result<Option<ClientLockstep<T>>, FrameError> {
        let c = self.client.as_mut().ok_or(FrameError::InvalidRecovery)?;
        check_view(&view, self.lobby, self.owner, self.me)?;
        if self.state.poll_rejoin(c, self.opening, self.owner, buf)? {
            return Ok(self.client.take());
        }
        Ok(None)
    }
}

impl Timeline {
    #[cfg(test)]
    pub(in crate::steam::timeline) fn publish_result<T: Transport>(
        &self,
        host: &mut HostLockstep<T>,
        opening: &[u8],
    ) -> Result<(), FrameError> {
        if self.phase() != Phase::Finished || self.next_seq != host.next_seq() {
            return Err(FrameError::InvalidRecovery);
        }
        host.broadcast_snapshot(self.recovery_bytes(opening), self.next_seq, 0xff);
        Ok(())
    }

    pub(in crate::steam::timeline) fn recovery_bytes(&self, opening: &[u8]) -> Vec<u8> {
        self.save().encode(opening)
    }
}

impl Recovery {
    pub(super) fn encode(self, opening: &[u8]) -> Vec<u8> {
        let saved = self;
        let mut bytes = Vec::with_capacity(22 + opening.len() + saved.packed.len());
        bytes.extend(b"CBU1");
        bytes.extend(saved.next_seq.to_be_bytes());
        bytes.extend(saved.battle_seq.to_be_bytes());
        bytes.extend((opening.len() as u16).to_be_bytes());
        bytes.extend(opening);
        bytes.extend(saved.packed);
        bytes
    }
}

fn split_snapshot(bytes: &[u8]) -> Option<(u64, u64, &[u8], &[u8])> {
    let data = bytes.strip_prefix(b"CBU1")?;
    let next = u64::from_be_bytes(data.get(..8)?.try_into().ok()?);
    let battle = u64::from_be_bytes(data.get(8..16)?.try_into().ok()?);
    let len = usize::from(u16::from_be_bytes(data.get(16..18)?.try_into().ok()?));
    Some((next, battle, data.get(18..18 + len)?, data.get(18 + len..)?))
}

// Reconstruct only the receiver's previous validation baseline. No transport,
// live World, authority or permission to roll back is created from disk.
pub(super) fn from_checkpoint(me: u64, bytes: &[u8]) -> Option<(Opening, Vec<u8>, Timeline)> {
    let (seq, _, opening, _) = split_snapshot(bytes)?;
    let record = Opening::decode(opening)?;
    if !record.players.contains(&me) {
        return None;
    }
    let mut baseline = Timeline::start(record.rules.clone(), record.players.len(), record.seed).ok()?;
    baseline.apply(0, &[]).ok()?;
    let state = baseline.decode_recovery(opening, bytes, seq)?;
    (state.phase() != Phase::Finished).then(|| (record, opening.to_vec(), state))
}

impl Timeline {
    #[cfg(feature = "unified-ffa")]
    pub(super) fn replay_anchor(&self, opening: &[u8], bytes: &[u8]) -> Option<Self> {
        let (seq, ..) = split_snapshot(bytes)?;
        self.decode_recovery(opening, bytes, seq)
    }

    fn decode_recovery(&self, opening: &[u8], bytes: &[u8], seq: u64) -> Option<Self> {
        self.decode_snapshot(opening, bytes, seq, None)
    }

    // Only the one-shot owner-loss receiver may supply the verified fork.
    // Ordinary reconnects must never acquire rollback rights from a packet.
    fn decode_snapshot(
        &self,
        opening: &[u8],
        bytes: &[u8],
        seq: u64,
        fork: Option<u64>,
    ) -> Option<Self> {
        let record = Opening::decode(opening)?;
        let rollback = fork.filter(|&start| start < self.next_seq);
        let (next_seq, battle_seq, committed, data) = split_snapshot(bytes)?;
        if seq != next_seq
            || seq < fork.unwrap_or(self.next_seq)
            || seq == u64::MAX
            || committed != opening
        {
            return None;
        }
        let saved = Recovery {
            next_seq,
            battle_seq,
            packed: data.to_vec(),
        };
        let t = Self::restore(&saved).ok()?;
        let m = &t.meta;
        let number = if m.is_first_config() { 0 } else { m.round };
        if t.world.players.len() != record.players.len()
            || t.world.round_seed != record.seed.wrapping_add(u64::from(number))
            || m.config != record.rules
            || (t.phase() == Phase::Finished
                && m.round_placements.last() != Some(&t.world.placement()))
            || (self.phase() == Phase::Finished && self.save() != saved)
            || (rollback.is_none() && seq == self.next_seq && self.save() != saved)
            || t.save() != saved
        {
            return None;
        }
        if let Some(start) = rollback {
            return loss::valid_replacement(self, &t, start).then_some(t);
        }
        if !m.round_placements.starts_with(&self.meta.round_placements) {
            return None;
        }
        let round = |s: &Self| match s.phase() {
            Phase::Shopping { round, .. } => round,
            _ => s.meta.round,
        };
        // If the receiver already saw this round start, it knows the exact cutoff.
        // For a later round even a fully valid frozen World can't tell how many
        // transition ticks elapsed. Require a new, strictly later start cursor.
        let previous = round(self);
        let incoming = round(&t);
        if incoming < previous
            || (incoming == previous && t.battle_seq != self.battle_seq)
            || (incoming > previous && t.battle_seq <= self.battle_seq)
        {
            return None;
        }

        // After the local cutoff, a later cursor alone cannot prove that a
        // successor included the same purchases. In unified FFA the profiles
        // are committed until settlement. Physics may change only the World,
        // and even that stays frozen before the first battle step.
        if self.meta.phase == crate::MatchPhase::Fighting
            && m.phase == crate::MatchPhase::Fighting
            && self.meta.round == m.round
        {
            if self.meta.profiles != m.profiles {
                return None;
            }
            if seq <= self.battle_seq && self.save().packed != saved.packed {
                return None;
            }
        }
        Some(t)
    }

    /// Caller supplies the already committed local seq-zero bytes. With the
    /// fixed opening roster, uplink and World slots must coincide, even when
    /// the elected host occupies a non-zero slot.
    pub(in crate::steam::timeline) fn poll_rejoin<T: Transport>(
        &mut self,
        client: &mut ClientLockstep<T>,
        opening: &[u8],
        // From the committed authority or verified Steam owner, never the packet.
        owner: u64,
        buf: &mut [u8],
    ) -> Result<bool, FrameError> {
        let record = Opening::decode(opening).ok_or(FrameError::InvalidSetup)?;
        let Peer::Steam { id: me, .. } = client.transport_ref().local() else {
            return Err(FrameError::InvalidSetup);
        };
        if !record.players.contains(&owner)
            || !matches!(client.host_peer(), Peer::Steam{id,..} if id==owner && id!=me)
            || self.next_seq != client.expect_seq()
        {
            return Err(FrameError::InvalidRecovery);
        }
        let candidate = client
            .recv_rejoined_with(buf, |bytes, seq, index, uplink| {
                if uplink != index || record.players.get(usize::from(index)) != Some(&me) {
                    return None;
                }
                self.decode_recovery(opening, bytes, seq)
            })
            .map_err(|_| FrameError::Transport)?;
        let Some(restored) = candidate else {
            return Ok(false);
        };
        *self = restored;
        Ok(true)
    }

    #[cfg(test)]
    pub(in crate::steam::timeline) fn poll_host<T: Transport>(
        &self,
        host: &mut HostLockstep<T>,
        opening: &[u8],
        buf: &mut [u8],
    ) -> Result<(), FrameError> {
        if self.next_seq != host.next_seq() {
            return Err(FrameError::InvalidRecovery);
        }
        host.poll_with_recovery_snapshot(buf, || self.recovery_bytes(opening));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
