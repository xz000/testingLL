//! Unified timeline. Frame zero is the first (idle) shop tick and
//! carries the one authoritative setup. No StartConfig or snapshot pairing.
use super::{FrameError, MatchConfig, Timeline};
use crate::STEAM_READY_COUNTDOWN_SECS;
use net::{ClientLockstep, FrameData, HostLockstep, Peer, Transport};

#[derive(Clone, Debug, PartialEq)]
struct Opening {
    lobby: u64,
    // A new start in the same lobby can have identical rules, roster and RNG seed.
    match_id: u64,
    seed: u64,
    players: Vec<u64>,
    rules: MatchConfig,
}

impl Opening {
    // Read this before retargeting. The opening roster fixes slots, while the
    // installed lockstep peer identifies the authority of the current chain.
    fn client_owner<T: Transport>(
        &self,
        client: &ClientLockstep<T>,
        me: u64,
    ) -> Result<u64, FrameError> {
        match client.host_peer() {
            Peer::Steam { id, conn: None } if id != me && self.players.contains(&id) => Ok(id),
            _ => Err(FrameError::InvalidRecovery),
        }
    }

    // The caller supplies a single fresh lobby view, owner first, then the
    // other members in SteamID order. No missing or unready member is compacted away.
    fn valid(&self) -> bool {
        let ids = &self.players;
        self.lobby != 0
            && self.match_id != 0
            && Timeline::validated_ticks(&self.rules, ids.len()).is_ok()
            && !ids.contains(&0)
            && !ids[1..].contains(&ids[0])
            && ids[1..].windows(2).all(|w| w[0] < w[1])
    }

    // Use the same canonical settings representation as lobby and snapshots.
    // The tag distinguishes the new record from a player input at seq zero.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = b"CBO2".to_vec();
        bytes.extend(self.lobby.to_be_bytes());
        bytes.extend(self.seed.to_be_bytes());
        bytes.push(self.players.len() as u8);
        for &id in &self.players {
            bytes.extend(id.to_be_bytes());
        }
        bytes.extend(self.match_id.to_be_bytes());
        bytes.extend(self.rules.to_meta_string().as_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if !bytes.starts_with(b"CBO2") || bytes.len() > 4096 {
            return None;
        }
        let lobby = u64::from_be_bytes(bytes.get(4..12)?.try_into().ok()?);
        let seed = u64::from_be_bytes(bytes.get(12..20)?.try_into().ok()?);
        let end = 21 + usize::from(*bytes.get(20)?) * 8;
        let players = bytes
            .get(21..end)?
            .chunks_exact(8)
            .map(|b| Some(u64::from_be_bytes(b.try_into().ok()?)))
            .collect::<Option<Vec<_>>>()?;
        let match_id = u64::from_be_bytes(bytes.get(end..end + 8)?.try_into().ok()?);
        let cfg = std::str::from_utf8(bytes.get(end + 8..)?).ok()?;
        let rules = MatchConfig::from_meta_string(cfg)?;
        let opening = Self {
            lobby,
            match_id,
            seed,
            players,
            rules,
        };
        (opening.valid() && opening.rules.to_meta_string() == cfg).then_some(opening)
    }
}

// A display clock on a client has no method for granting entry. Only the
// host binds its countdown to the roster, lobby, seed and exact rule values.
#[derive(Default)]
struct HostCountdown {
    // An underfull line-up that passed the same checks as a full room, but
    // still needs the host's confirmation. Mutually exclusive with pending.
    offered: Option<Opening>,
    pending: Option<Opening>,
    remaining: f64,
}

impl HostCountdown {
    fn tick<T: Transport>(
        &mut self,
        host: &mut HostLockstep<T>,
        current: &Opening,
        local_ready: bool,
        confirm_underfull: bool,
        dt: f64,
    ) -> Option<(u64, FrameData)> {
        if self.pending.as_ref().or(self.offered.as_ref()) != Some(current) {
            *self = Self::default();
        }
        if !local_ready || !current.valid() || !host.ready_for_opening(&current.players) {
            *self = Self::default();
            return None;
        }
        if self.pending.is_none() {
            if current.players.len() < host.expected_clients() + 1 && !confirm_underfull {
                self.offered.get_or_insert_with(|| current.clone());
                return None;
            }
            self.pending = Some(self.offered.take().unwrap_or_else(|| current.clone()));
            self.remaining = f64::from(STEAM_READY_COUNTDOWN_SECS);
        }
        self.remaining = (self.remaining - dt.clamp(0.0, 0.25)).max(0.0);
        if self.remaining > 0.0 {
            return None;
        }
        let frame = host.try_emit_opening(&current.players, current.encode())?;
        *self = Self::default();
        Some(frame)
    }
}

struct Started {
    timeline: Timeline,
    committed: Vec<u8>,
    players: Vec<u64>,
    slot: u8,
}

impl Started {
    // Both host and client interpret the committed bytes. No local preview
    // settings, provisional slot, roster countdown or ready flags are inputs.
    fn apply(
        lobby: u64,
        owner: u64,
        me: u64,
        seq: u64,
        entries: &FrameData,
    ) -> Result<Self, FrameError> {
        let [(0, bytes)] = entries.as_slice() else {
            return Err(FrameError::InvalidSetup);
        };
        let record = Opening::decode(bytes).ok_or(FrameError::InvalidSetup)?;
        if seq != 0 || lobby != record.lobby || owner != record.players[0] {
            return Err(FrameError::InvalidSetup);
        }
        let slot = record
            .players
            .iter()
            .position(|&id| id == me)
            .ok_or(FrameError::InvalidSetup)? as u8;
        let mut timeline = Timeline::start(record.rules, record.players.len(), record.seed)?;
        timeline.apply(seq, &[])?;
        Ok(Self {
            timeline,
            committed: bytes.clone(),
            players: record.players,
            slot,
        })
    }

    // A rejected start is a setup error, never permission to start on seq 1.
    fn poll<T: Transport>(
        client: &mut ClientLockstep<T>,
        lobby: u64,
        owner: u64,
        me: u64,
        buf: &mut [u8],
    ) -> Result<Option<Self>, FrameError> {
        if client.expect_seq() != 0 {
            return Ok(None);
        }
        if !matches!(client.host_peer(), Peer::Steam { id, .. } if id == owner)
            || !matches!(client.transport_ref().local(), Peer::Steam { id, .. } if id == me && me != owner)
        {
            return Err(FrameError::InvalidSetup);
        }
        let Some(entries) = client.step_frame(buf).map_err(|_| FrameError::Transport)? else {
            return Ok(None);
        };
        let started = Self::apply(lobby, owner, me, 0, &entries)?;
        client.set_my_index(started.slot);
        Ok(Some(started))
    }
}

#[cfg(test)]
mod handoff;
mod recovery;

#[cfg(feature = "unified-ffa")]
pub(crate) mod gui;

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod trial;
