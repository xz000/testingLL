//! Development replay for a fresh Steam FFA match.
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use game_core::meta::{MatchPhase, MatchState};
use game_core::progress::PlayerConfig;
use game_core::world::World;
use game_core::world_ser::{
    pack_snapshot, snapshot_from_bytes, state_hash, state_hash_bytes, world_to_bytes,
};
use net::proto::{FrameData, Packet};

use crate::{match_identity::MatchId, Fix64, TICK};

mod chat;
pub(crate) use chat::{verify_chat_file, ChatCapture, RecordedMessage};

const MAGIC: &[u8; 8] = b"CBRPLY01";
#[cfg(feature = "unified-ffa")]
pub(crate) const UNIFIED_MAGIC: &[u8; 8] = b"CBRPLY02";
const SHOP: u8 = 1;
const FRAME: u8 = 2;
const END: u8 = 3;
const MAX_BLOB: usize = 1024 * 1024;
const CHECK_EVERY: u64 = 60;
static CAPTURE_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static CHAT_CAPTURE_ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
pub(crate) const CHAT_CAPTURE_LOBBY_KEY: &str = "cb_chat_capture";

pub(crate) fn set_chat_capture_enabled(enabled: bool) {
    let _ = CHAT_CAPTURE_ENABLED.set(enabled);
}

pub(crate) fn chat_capture_enabled() -> bool {
    CHAT_CAPTURE_ENABLED.get().copied().unwrap_or(false)
}

pub(crate) fn set_capture_enabled(enabled: bool) {
    let _ = CAPTURE_ENABLED.set(enabled);
}

pub(crate) fn capture_enabled() -> bool {
    CAPTURE_ENABLED.get().copied().unwrap_or(false)
}

pub(crate) fn checkpoint_due(seq: u64, terminal: bool) -> bool {
    terminal || seq % CHECK_EVERY == 0
}

pub(crate) fn meta_hash(meta: &MatchState) -> u64 {
    let mut normalized = meta.clone();
    // Shop time is a local countdown. The replay uses the accepted transition.
    normalized.learn_remaining = 0.0;
    state_hash_bytes(&normalized.to_bytes())
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn build_fingerprint() -> io::Result<u64> {
    fingerprint(File::open(std::env::current_exe()?)?)
}

fn fingerprint(mut input: impl Read) -> io::Result<u64> {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let count = input.read(&mut chunk)?;
        if count == 0 {
            return Ok(hash);
        }
        for &byte in &chunk[..count] {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

pub(crate) fn write_blob(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_BLOB {
        return Err(invalid("replay record exceeds size limit"));
    }
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(bytes)
}

pub(crate) fn read_array<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn read_number(input: &mut impl Read) -> io::Result<u64> {
    Ok(u64::from_be_bytes(read_array(input)?))
}

pub(crate) fn read_blob(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let length = u32::from_be_bytes(read_array(input)?) as usize;
    if length > MAX_BLOB {
        return Err(invalid("replay record exceeds size limit"));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) struct Recorder {
    out: BufWriter<File>,
    next_seq: u64,
}

impl Recorder {
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    pub(crate) fn start(
        root: &Path,
        id: MatchId,
        seed: u64,
        seq: u64,
        world: &World,
        meta: &MatchState,
    ) -> io::Result<(Self, PathBuf)> {
        let build = build_fingerprint()?;
        std::fs::create_dir_all(root)?;
        let path = root.join(format!("{id}-{}.cbr", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let mut recorder = Self {
            out: BufWriter::new(file),
            next_seq: seq,
        };
        recorder.header(build, id, seed, world, meta)?;
        Ok((recorder, path))
    }

    fn header(
        &mut self,
        build: u64,
        id: MatchId,
        seed: u64,
        world: &World,
        meta: &MatchState,
    ) -> io::Result<()> {
        self.out.write_all(MAGIC)?;
        for value in [build, u64::from(id.app), id.lobby, seed, self.next_seq] {
            self.out.write_all(&value.to_be_bytes())?;
        }
        write_blob(&mut self.out, &pack_snapshot(&world_to_bytes(world), meta))
    }

    pub(crate) fn shop(
        &mut self,
        seq: u64,
        entries: FrameData,
        world: &World,
        meta: &MatchState,
    ) -> io::Result<()> {
        if seq != self.next_seq {
            return Err(invalid(format!(
                "shop boundary expected seq {}, got {seq}",
                self.next_seq
            )));
        }
        let packet = Packet::PlayerCfgAll {
            round: meta.round,
            entries,
            participants: Vec::new(),
        };
        self.out.write_all(&[SHOP])?;
        write_blob(&mut self.out, &packet.encode())?;
        self.write_checkpoint(world, meta)?;
        self.out.flush()
    }

    /// Returns true when the match is complete and its end marker has been flushed.
    pub(crate) fn frame(
        &mut self,
        seq: u64,
        entries: FrameData,
        world: &World,
        meta: &MatchState,
        terminal: bool,
    ) -> io::Result<bool> {
        if seq != self.next_seq {
            return Err(invalid(format!(
                "expected seq {}, got {seq}",
                self.next_seq
            )));
        }
        self.next_seq = seq
            .checked_add(1)
            .ok_or_else(|| invalid("frame seq overflow"))?;
        self.out.write_all(&[FRAME, u8::from(terminal)])?;
        write_blob(&mut self.out, &Packet::Frame { seq, entries }.encode())?;
        if checkpoint_due(seq, terminal) {
            self.write_checkpoint(world, meta)?;
        }
        let finished = meta.phase == MatchPhase::Finished;
        if finished {
            self.out.write_all(&[END])?;
        }
        if checkpoint_due(seq, terminal) {
            self.out.flush()?;
        }
        Ok(finished)
    }

    fn write_checkpoint(&mut self, world: &World, meta: &MatchState) -> io::Result<()> {
        self.out.write_all(&state_hash(world).to_be_bytes())?;
        self.out.write_all(&meta_hash(meta).to_be_bytes())
    }
}

fn check_checkpoint(
    input: &mut impl Read,
    world: &World,
    meta: &MatchState,
    at: &str,
) -> io::Result<()> {
    for (name, actual) in [
        ("World", state_hash(world)),
        ("MatchState", meta_hash(meta)),
    ] {
        let expected = read_number(input)?;
        if expected != actual {
            return Err(invalid(format!(
                "{at}: {name} expected {expected:016x}, got {actual:016x}"
            )));
        }
    }
    Ok(())
}

pub(crate) fn verify_segment_file(path: &Path) -> io::Result<String> {
    #[cfg(feature = "unified-ffa")]
    {
        let mut input = BufReader::new(File::open(path)?);
        crate::steam::timeline::gui::recording::verify_segment(&mut input, build_fingerprint()?)
    }
    #[cfg(not(feature = "unified-ffa"))]
    {
        let _ = path;
        Err(invalid("segment verification requires unified-ffa"))
    }
}

pub(crate) fn verify_file(path: &Path) -> io::Result<String> {
    let mut input = BufReader::new(File::open(path)?);
    let build = build_fingerprint()?;
    #[cfg(feature = "unified-ffa")]
    {
        use std::io::BufRead;
        if input.fill_buf()?.starts_with(UNIFIED_MAGIC) {
            return crate::steam::timeline::gui::recording::verify(&mut input, build);
        }
    }
    verify(&mut input, build)
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_core::fix::Vec2;
    use game_core::meta::MatchConfig;
    use game_core::netcode::encode_player_input;
    use game_core::world::PlayerInput;

    fn recorded_match() -> (Vec<u8>, usize) {
        record_two_rounds(false)
    }

    fn record_two_rounds(change_winner: bool) -> (Vec<u8>, usize) {
        let path = std::env::temp_dir().join(format!(
            "circle-brawl-replay-{}-{}.cbr",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let mut config = MatchConfig::default();
        config.total_rounds = 2;
        config.team_count = 1;
        let mut world = World::new(3, 41);
        world.configure_mode(1);
        world.configure_shrink(0.0, 9.0);
        let mut meta = MatchState::new(config, &[0, 1, 2], 8);
        let start_seq = 17;
        let id = MatchId {
            app: 908660,
            lobby: 9,
        };
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let mut recorder = Recorder {
            out: BufWriter::new(file),
            next_seq: start_seq,
        };
        recorder.header(42, id, 41, &world, &meta).unwrap();
        let mut seq = start_seq;
        let mut first_shop_checkpoint = 0;
        for round in 1..=2 {
            assert_eq!(meta.round, round);
            meta.profiles[0].mastery.life = round as u8;
            meta.profiles[0].gold -= round as i32;
            let configs = meta
                .profiles
                .iter()
                .map(|p| (p.player_id as u8, PlayerConfig::from_profile(p).encode()))
                .collect();
            crate::prepare_battle_world(&mut world, &meta);
            recorder.shop(seq, configs, &world, &meta).unwrap();
            if round == 1 {
                first_shop_checkpoint = std::fs::metadata(&path).unwrap().len() as usize - 16;
            }
            let mut targets = [0, 1500, -1500];
            if change_winner && round == 2 {
                targets.swap(0, 1);
            }
            for offset in 0..3000 {
                let entries: FrameData = (0..3)
                    .map(|slot| {
                        let input = PlayerInput {
                            set_target: (offset == 0).then(|| {
                                Vec2::new(
                                    Fix64::from_num(targets[slot as usize]),
                                    Fix64::ZERO,
                                )
                            }),
                            ..PlayerInput::default()
                        };
                        (slot, encode_player_input(&input))
                    })
                    .collect();
                world.step(
                    crate::authority_inputs(3, entries.clone()),
                    Fix64::from_num(TICK),
                );
                let terminal = crate::settle_steam_round_frame(&mut world, &mut meta, seq);
                assert_eq!(
                    recorder
                        .frame(seq, entries, &world, &meta, terminal)
                        .unwrap(),
                    meta.phase == MatchPhase::Finished
                );
                seq += 1;
                if terminal {
                    break;
                }
            }
            if round == 1 {
                assert_eq!(meta.phase, MatchPhase::Learning);
                assert!(meta.tick_learning(meta.learn_remaining + 0.25));
            } else {
                assert_eq!(meta.phase, MatchPhase::Finished);
                assert_eq!(meta.top_score_tied(), change_winner);
            }
        }
        drop(recorder);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        (bytes, first_shop_checkpoint)
    }

    #[test]
    fn replay_verifies_a_draw_without_a_third_shop() {
        let (bytes, _) = record_two_rounds(true);
        let summary = verify(&mut bytes.as_slice(), 42).unwrap();
        assert!(summary.contains("rounds=2"));
    }

    #[test]
    fn replay_recomputes_two_rounds_and_rejects_version_mismatch() {
        let (bytes, _) = recorded_match();
        let summary = verify(&mut bytes.as_slice(), 42).unwrap();
        assert!(summary.contains("PASS match_id=908660-9"));
        assert!(summary.contains("rounds=2"));
        assert!(verify(&mut bytes.as_slice(), 43)
            .unwrap_err()
            .to_string()
            .contains("same executable"));
    }

    #[test]
    fn invalid_idle_input_and_invalid_slots_fail_verification() {
        let idle = encode_player_input(&PlayerInput::default());
        assert!(replay_inputs(2, vec![(1, idle.clone()), (0, idle.clone())]).is_ok());
        for entries in [
            vec![(0, idle.clone())],
            vec![(0, idle.clone()), (0, idle.clone())],
            vec![(0, idle.clone()), (2, idle.clone())],
            vec![(0, idle.clone()), (1, vec![])],
            vec![(0, idle.clone()), (1, [idle.as_slice(), &[0]].concat())],
        ] {
            assert!(replay_inputs(2, entries).is_err());
        }
        let (mut bytes, checkpoint) = recorded_match();
        // Skip the shop checkpoint and first frame (with movement). The next
        // frame contains only idle players and has no state checkpoint.
        let first = checkpoint + 16;
        let size = u32::from_be_bytes(bytes[first + 2..first + 6].try_into().unwrap()) as usize;
        let second = first + 6 + size;
        assert_eq!(bytes[second], FRAME);
        let mut padded = bytes.clone();
        let length = u32::from_be_bytes(padded[second + 2..second + 6].try_into().unwrap());
        padded.insert(second + 6 + length as usize, 0xff);
        padded[second + 2..second + 6].copy_from_slice(&(length + 1).to_be_bytes());
        assert!(verify(&mut padded.as_slice(), 42).unwrap_err().to_string().contains("noncanonical frame"));
        let mut entries = (0..3).map(|slot| (slot, idle.clone())).collect::<FrameData>();
        entries[0].1[0] = 255;
        let bad = Packet::Frame { seq: 18, entries }.encode();
        bytes[second + 6..second + 6 + bad.len()].copy_from_slice(&bad);
        assert!(verify(&mut bytes.as_slice(), 42).unwrap_err().to_string().contains("frame slot 0"));
    }

    #[test]
    fn shop_record_rejects_unexpected_participant_mapping() {
        let (mut bytes, _) = recorded_match();
        let mut cursor = std::io::Cursor::new(&bytes);
        cursor.set_position((MAGIC.len() + 5 * 8) as u64);
        read_blob(&mut cursor).unwrap(); // initial snapshot
        assert_eq!(read_array::<1>(&mut cursor).unwrap(), [SHOP]);
        let start = cursor.position() as usize;
        let packet = Packet::decode(&read_blob(&mut cursor).unwrap()).unwrap();
        let end = cursor.position() as usize;
        let Packet::PlayerCfgAll { round, entries, .. } = packet else { panic!("expected shop") };
        let changed = Packet::PlayerCfgAll { round, entries, participants: vec![255] };
        let mut replacement = Vec::new();
        write_blob(&mut replacement, &changed.encode()).unwrap();
        bytes.splice(start..end, replacement);
        assert!(verify(&mut bytes.as_slice(), 42).unwrap_err().to_string()
            .contains("unexpected shop participant mapping"));
    }

    #[test]
    fn replay_reports_first_bad_checkpoint_and_missing_end_marker() {
        let (mut bytes, checkpoint) = recorded_match();
        let incomplete = &bytes[..bytes.len() - 1];
        let error = verify(&mut &*incomplete, 42).unwrap_err().to_string();
        assert!(
            error.contains("incomplete replay") && error.contains("end marker"),
            "{error}"
        );
        bytes[checkpoint] ^= 1;
        let error = verify(&mut bytes.as_slice(), 42).unwrap_err().to_string();
        assert!(
            error.contains("shop round 1, next seq 17: World"),
            "{error}"
        );
    }
}

fn replay_inputs(count: usize, entries: FrameData) -> io::Result<Vec<game_core::world::PlayerInput>> {
    if entries.len() != count {
        return Err(invalid("frame slot count mismatch"));
    }
    let mut slots = vec![None; count];
    for (slot, bytes) in entries {
        let entry = slots.get_mut(usize::from(slot)).ok_or_else(|| invalid(format!("unknown frame slot {slot}")))?;
        if entry.is_some() {
            return Err(invalid(format!("duplicate frame slot {slot}")));
        }
        let input = game_core::netcode::decode_player_input(&bytes)
            .map_err(|e| invalid(format!("frame slot {slot}: {e}")))?;
        if game_core::netcode::encode_player_input(&input) != bytes {
            return Err(invalid(format!("noncanonical input for slot {slot}")));
        }
        *entry = Some(input);
    }
    Ok(slots.into_iter().flatten().collect())
}

fn verify(input: &mut impl Read, build: u64) -> io::Result<String> {
    if &read_array::<8>(input)? != MAGIC {
        return Err(invalid("unsupported replay format"));
    }
    if read_number(input)? != build {
        return Err(invalid(
            "replay requires the same executable that recorded it",
        ));
    }
    let app = u32::try_from(read_number(input)?).map_err(|_| invalid("invalid AppID"))?;
    let id = MatchId {
        app,
        lobby: read_number(input)?,
    };
    let seed = read_number(input)?;
    let start_seq = read_number(input)?;
    let (mut world, mut meta) = snapshot_from_bytes(&read_blob(input)?)
        .ok_or_else(|| invalid("invalid initial snapshot"))?;
    if !crate::uses_steam_ffa_boundary(true, &world, &meta)
        || meta.round != 1
        || meta.phase != MatchPhase::Fighting
    {
        return Err(invalid("expected pre-battle FFA baseline"));
    }
    let mut next_seq = start_seq;
    let mut need_shop = true;
    loop {
        let result = (|| -> io::Result<bool> {
            match read_array::<1>(input)?[0] {
                SHOP if need_shop && meta.phase != MatchPhase::Finished => {
                    let (round, entries) = match Packet::decode(&read_blob(input)?) {
                        Some(Packet::PlayerCfgAll { round, entries, participants }) => {
                            // Recorder::shop writes the already assigned world slots.
                            if !participants.is_empty() {
                                return Err(invalid("unexpected shop participant mapping"));
                            }
                            (round, entries)
                        }
                        _ => return Err(invalid("invalid shop record")),
                    };
                    if next_seq != start_seq && !meta.tick_learning(meta.learn_remaining.max(0.0)) {
                        return Err(invalid("shop boundary outside Learning"));
                    }
                    if round != meta.round {
                        return Err(invalid(format!(
                            "shop expected round {}, got {round}",
                            meta.round
                        )));
                    }
                    for (slot, bytes) in &entries {
                        let profile = meta
                            .profiles
                            .iter_mut()
                            .find(|p| p.player_id == u32::from(*slot))
                            .ok_or_else(|| invalid(format!("unknown shop slot {slot}")))?;
                        PlayerConfig::decode(bytes)
                            .ok_or_else(|| invalid("invalid player config"))?
                            .apply_to(profile);
                    }
                    if !crate::shop_configs_match(&meta, &entries) {
                        return Err(invalid(
                            "missing, duplicated or mismatched shop configuration",
                        ));
                    }
                    crate::prepare_battle_world(&mut world, &meta);
                    check_checkpoint(
                        input,
                        &world,
                        &meta,
                        &format!("shop round {round}, next seq {next_seq}"),
                    )?;
                    need_shop = false;
                }
                FRAME if !need_shop && meta.phase == MatchPhase::Fighting => {
                    let recorded_terminal = match read_array::<1>(input)?[0] {
                        0 => false,
                        1 => true,
                        _ => return Err(invalid("invalid terminal flag")),
                    };
                    let bytes = read_blob(input)?;
                    let packet = Packet::decode(&bytes);
                    if let Some(frame @ Packet::Frame { .. }) = &packet {
                        if frame.encode() != bytes {
                            return Err(invalid("noncanonical frame encoding"));
                        }
                    }
                    let (seq, entries) = match packet {
                        Some(Packet::Frame { seq, entries }) if seq == next_seq => (seq, entries),
                        _ => return Err(invalid("invalid or out-of-order frame")),
                    };
                    let inputs = replay_inputs(world.players.len(), entries)?;
                    world.step(inputs, Fix64::from_num(TICK));
                    let terminal = crate::settle_steam_round_frame(&mut world, &mut meta, seq);
                    if recorded_terminal != terminal {
                        return Err(invalid(format!("frame {seq}: round-end decision differs")));
                    }
                    if checkpoint_due(seq, recorded_terminal) {
                        check_checkpoint(input, &world, &meta, &format!("frame {seq}"))?;
                    }
                    next_seq = seq
                        .checked_add(1)
                        .ok_or_else(|| invalid("frame seq overflow"))?;
                    need_shop = terminal;
                }
                END if meta.phase == MatchPhase::Finished => {
                    if input.read(&mut [0; 1])? != 0 {
                        return Err(invalid("trailing data after end of match"));
                    }
                    return Ok(true);
                }
                _ => return Err(invalid("unexpected replay record in current phase")),
            }
            Ok(false)
        })();
        match result {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(invalid(format!(
                    "incomplete replay (round {}, next seq {next_seq}): missing data or end marker",
                    meta.round
                )));
            }
            Err(error) => {
                return Err(invalid(format!(
                    "round {}, next seq {next_seq}: {error}",
                    meta.round
                )));
            }
        }
    }
    let players: Vec<_> = meta
        .profiles
        .iter()
        .map(|p| (p.player_id, p.total_kills, p.rounds_survived))
        .collect();
    Ok(format!("PASS match_id={id} seed={seed} frames={} rounds={} ranking(id, score)={:?} round_placements={:?} players(id, kills, survived)={players:?}",
        next_seq - start_seq, meta.round, meta.final_ranking(), meta.round_placements))
}
