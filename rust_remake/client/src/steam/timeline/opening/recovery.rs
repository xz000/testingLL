//! Recovery after a verified opening. The outer Snapshot and Resync
//! still go through Lockstep. The original opening belongs to the receiver,
//! never to the peer asking to be assigned a slot.
use super::super::{Phase, Recovery};
use super::*;
use net::{ClientLockstep, HostLockstep, Peer, Transport};

pub(super) mod loss;

impl Timeline {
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
        let saved = self.save();
        let mut bytes = Vec::with_capacity(22 + opening.len() + saved.packed.len());
        bytes.extend(b"CBU1");
        bytes.extend(saved.next_seq.to_be_bytes());
        bytes.extend(saved.battle_seq.to_be_bytes());
        bytes.extend((opening.len() as u16).to_be_bytes());
        bytes.extend(opening);
        bytes.extend(saved.packed);
        bytes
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
        let mut data = bytes.strip_prefix(b"CBU1")?;
        let next_seq = u64::from_be_bytes(data.get(..8)?.try_into().ok()?);
        let battle_seq = u64::from_be_bytes(data.get(8..16)?.try_into().ok()?);
        let len = usize::from(u16::from_be_bytes(data.get(16..18)?.try_into().ok()?));
        if seq != next_seq
            || seq < fork.unwrap_or(self.next_seq)
            || seq == u64::MAX
            || data.get(18..18 + len)? != opening
        {
            return None;
        }
        data = &data[18 + len..];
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
