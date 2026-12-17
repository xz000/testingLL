//! One redundant final input, only in the unified timeline experiment.
//! The lobby callback verifies the original sender. Hashes detect drift,
//! they do not confer authority on a participant or transmit a score.
use super::*;
use game_core::world_ser::state_hash_bytes as digest;
use net::Packet;

pub fn prefix(match_id: u64) -> Vec<u8> {
    let mut bytes = b"CBEND\x01".to_vec();
    bytes.extend(match_id.to_be_bytes());
    bytes
}

pub fn encode(t: &Timeline, opening: &[u8], frame: &FrameData) -> Result<Vec<u8>, FrameError> {
    let record = Opening::decode(opening).ok_or(FrameError::InvalidSetup)?;
    if t.phase() != Phase::Finished {
        return Err(FrameError::InvalidRecovery);
    }
    let mut bytes = prefix(record.match_id);
    bytes.extend(digest(opening).to_be_bytes());
    bytes.extend(digest(&t.recovery_bytes(opening)).to_be_bytes());
    let seq = t
        .next_seq
        .checked_sub(1)
        .ok_or(FrameError::InvalidRecovery)?;
    bytes.extend(
        Packet::Frame {
            seq,
            entries: frame.clone(),
        }
        .encode(),
    );
    if bytes.len() > 4096 {
        return Err(FrameError::InvalidRecovery);
    }
    Ok(bytes)
}

// Recompute on a private copy. Re-encoding checks the exact match, final
// state, seq and canonical wire format (including any trailing bytes).
pub fn replay(
    t: &Timeline,
    opening: &[u8],
    bytes: &[u8],
) -> Result<(Timeline, FrameData), FrameError> {
    let record = Opening::decode(opening).ok_or(FrameError::InvalidSetup)?;
    let mut header = prefix(record.match_id);
    header.extend(digest(opening).to_be_bytes());
    if t.phase() != Phase::Battle || bytes.len() > 4096 || !bytes.starts_with(&header) {
        return Err(FrameError::InvalidRecovery);
    }
    let tail = bytes
        .get(header.len() + 8..)
        .ok_or(FrameError::InvalidRecovery)?;
    let Some(Packet::Frame { seq, entries }) = Packet::decode(tail) else {
        return Err(FrameError::InvalidRecovery);
    };
    if seq != t.next_seq {
        return Err(FrameError::InvalidRecovery);
    }
    let mut candidate = Timeline::restore(&t.save())?;
    candidate.apply_frame(seq, &entries)?;
    if encode(&candidate, opening, &entries)? != bytes {
        return Err(FrameError::InvalidRecovery);
    }
    Ok((candidate, entries))
}
