//! Cooperative transfers with the original roster still present. This is
//! not a way to elect a successor when the old authority has disappeared.
use super::*;
use crate::steam::{elect_new_host, takeover_slot};

pub(super) enum Side<T: Transport> {
    Host(HostLockstep<T>),
    Client(ClientLockstep<T>),
}

fn peer(id: u64) -> Peer {
    Peer::Steam { id, conn: None }
}

impl<T: Transport> Side<T> {
    pub(super) fn transport(&self) -> &T {
        match self {
            Self::Host(h) => h.transport_ref(),
            Self::Client(c) => c.transport_ref(),
        }
    }
}

/// No code that emits or applies frames runs while this owns the transport.
/// Both clients must locally simulate the old final frame. The broadcast
/// checks those results byte-for-byte; it never replaces a divergent state.
pub(super) struct Handoff<'a, T: Transport> {
    side: Side<T>,
    state: &'a Timeline,
    record: Opening,
    slot: u8,
    previous_owner: u64,
    boundary: Vec<u8>,
    verified: bool,
}

impl<'a, T: Transport> Handoff<'a, T> {
    pub(super) fn begin(
        mut side: Side<T>,
        state: &'a Timeline,
        opening: &[u8],
        slot: u8,
    ) -> Result<Self, FrameError> {
        let record = Opening::decode(opening).ok_or(FrameError::InvalidSetup)?;
        let Peer::Steam { id, .. } = side.transport().local() else {
            return Err(FrameError::InvalidSetup);
        };
        let ids = &record.players;
        takeover_slot(ids, state.world.players.len(), id, slot).ok_or(FrameError::InvalidSlot)?;
        let seq = state.next_seq;
        let boundary = state.recovery_bytes(opening);
        // Opening fixes player slots, not the owner of every later frame.
        // Read the active authority before processing any takeover proposal.
        let previous_owner = match &mut side {
            Side::Host(h) if h.next_seq() == seq && h.participant_ids(id) == *ids => {
                h.broadcast_snapshot(boundary.clone(), seq, 0xff);
                id
            }
            Side::Client(c) if c.expect_seq() == seq => record.client_owner(c, id)?,
            _ => return Err(FrameError::InvalidRecovery),
        };
        Ok(Self {
            side,
            state,
            record,
            slot,
            previous_owner,
            boundary,
            verified: previous_owner == id,
        })
    }

    pub(super) fn transport(&self) -> &T {
        self.side.transport()
    }

    pub(super) fn poll_boundary(&mut self, buf: &mut [u8]) -> Result<bool, FrameError> {
        if !self.verified {
            let Side::Client(c) = &mut self.side else {
                return Err(FrameError::InvalidRecovery);
            };
            let Some((bytes, seq, index)) =
                c.recv_snapshot(buf).map_err(|_| FrameError::Transport)?
            else {
                return Ok(false);
            };
            if seq < self.state.next_seq {
                return Ok(false);
            }
            // takeover() compares cached seq with fallback, preferring the
            // cache on ties. Check exactly what it is about to inherit too.
            if seq != self.state.next_seq
                || index != 0xff
                || bytes != self.boundary
                || c.cached_snapshot() != Some((bytes, seq))
                || c.pending_len() != 0
            {
                return Err(FrameError::InvalidRecovery);
            }
            self.verified = true;
        }
        Ok(true)
    }

    /// owner and members come only from the current view of this Steam lobby.
    /// A Takeover packet is never sufficient. No participant is renumbered.
    pub(super) fn finish(
        self,
        lobby: u64,
        owner: u64,
        members: &[u64],
    ) -> Result<Side<T>, FrameError> {
        let ids = self.record.players;
        let seq = self.state.next_seq;
        if !self.verified
            || self.record.lobby != lobby
            || members.len() != ids.len()
            || !ids.iter().all(|id| members.contains(id))
            || elect_new_host(owner, self.previous_owner, &ids) == 0
        {
            return Err(FrameError::InvalidRecovery);
        }
        match self.side {
            Side::Host(h) => {
                let mut c = ClientLockstep::new(h.into_transport(), self.slot, peer(owner));
                c.set_start_seq(seq);
                Ok(Side::Client(c))
            }
            Side::Client(c) if ids[self.slot as usize] == owner => {
                let mut indices = Vec::new();
                let mut peers = Vec::new();
                let mut identities = Vec::new();
                for (i, &id) in ids.iter().enumerate() {
                    if id != owner {
                        indices.push(i as u8);
                        peers.push(Some(peer(id)));
                        identities.push(Some(id));
                    }
                }
                let mut h = HostLockstep::takeover(
                    c,
                    self.slot,
                    ids.len(),
                    indices,
                    peers,
                    vec![false; ids.len() - 1],
                    identities,
                    Some((self.boundary, seq)),
                );
                h.set_local_identity(owner);
                h.set_unified_input_phase(self.state.input_phase());
                if h.next_seq() != seq || h.participant_ids(owner) != ids {
                    return Err(FrameError::InvalidRecovery);
                }
                h.broadcast_takeover(seq, ids);
                Ok(Side::Host(h))
            }
            Side::Client(mut c) => {
                // New owner traffic can arrive before the lobby update. Retain
                // only its exact proposal, never the old inbox or pending frames.
                let early = c.take_latest_takeover();
                c.retarget_host(peer(owner));
                c.set_my_index(self.slot);
                if let Some((from, start, roster)) = early {
                    if from == peer(owner) && start == seq && roster == ids {
                        c.cache_takeover(from, start, roster);
                    }
                }
                Ok(Side::Client(c))
            }
        }
    }
}

/// Only the clients wait for this announcement. The successor does not
/// wait for acknowledgements to start publishing frames.
pub(super) fn announced<T: Transport>(
    client: &mut ClientLockstep<T>,
    players: &[u64],
    buf: &mut [u8],
) -> Result<bool, FrameError> {
    let proposal = client.take_latest_takeover();
    let proposal = match proposal {
        Some(p) => Some(p),
        None => client
            .recv_takeover(buf)
            .map_err(|_| FrameError::Transport)?,
    };
    Ok(proposal.is_some_and(|(from, seq, roster)| {
        from == client.host_peer() && seq == client.expect_seq() && roster == players
    }))
}
