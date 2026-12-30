//! Local v2 replay. Only applied frames and accepted state replacements are
//! observable here. No transport, lobby service, network repair or simulation timer.
use super::super::Timeline;
use super::*;
use crate::replay::{
    build_fingerprint, checkpoint_due, invalid, read_array, read_blob, read_number, write_blob,
    ChatCapture, UNIFIED_MAGIC,
};
use game_core::world_ser::state_hash_bytes;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

const OPEN: u8 = 0;
const RETURN: u8 = 1;
const STEP: u8 = 2;
const HANDOFF: u8 = 3;
const END: u8 = 4;
const LEFT: u8 = 5;
const QUIT: u8 = 6;

#[derive(Clone, Copy)]
pub(crate) enum SegmentEnd {
    Menu,
    Quit,
}

impl SegmentEnd {
    fn tag(self) -> u8 {
        match self {
            Self::Menu => LEFT,
            Self::Quit => QUIT,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Menu => "menu",
            Self::Quit => "quit",
        }
    }

    fn digest(self, position: u64, mut state: Vec<u8>) -> u64 {
        state.push(self.tag());
        state.extend(position.to_be_bytes());
        state_hash_bytes(&state)
    }
}

pub(super) struct Recording {
    out: BufWriter<File>,
    path: PathBuf,
    opening: Vec<u8>,
    next_seq: u64,
    phase: InputPhase,
    // Stable local playback position, including handoffs that rewind game seq.
    position: u64,
    chat: Option<ChatCapture>,
}

impl Recording {
    fn start(
        root: &Path,
        build: u64,
        run: &Running,
        world: &World,
        meta: &MatchState,
        returning: bool,
        chat: bool,
    ) -> io::Result<Self> {
        let mut setup = Opening::decode(&run.opening).ok_or_else(|| invalid("bad opening"))?;
        // Game commands use compact slots. Do not persist account IDs or names.
        setup.players = (1..=setup.players.len() as u64).collect();
        let opening = setup.encode();
        fs::create_dir_all(root)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = root.join(format!(
            "{}-{}-{nonce}.cbr",
            setup.match_id,
            std::process::id()
        ));
        let mut out = BufWriter::new(File::options().write(true).create_new(true).open(&path)?);
        out.write_all(UNIFIED_MAGIC)?;
        out.write_all(&build.to_be_bytes())?;
        write_blob(&mut out, &opening)?;
        let mut r = Self {
            out,
            path,
            opening,
            next_seq: run.clock.next_seq,
            phase: run.clock.input_phase(meta),
            position: 0,
            chat: chat.then(ChatCapture::default),
        };
        if !returning && run.clock.next_seq != 1 {
            return Err(invalid("missing opening tick"));
        }
        r.boundary(
            if returning { RETURN } else { OPEN },
            &run.clock,
            world,
            meta,
        )?;
        Ok(r)
    }

    fn boundary(
        &mut self,
        tag: u8,
        clock: &FrameClock,
        world: &World,
        meta: &MatchState,
    ) -> io::Result<()> {
        let bytes = clock.capture(world, meta).encode(&self.opening);
        self.out.write_all(&[tag])?;
        if tag != OPEN {
            write_blob(&mut self.out, &bytes)?;
        }
        self.out
            .write_all(&state_hash_bytes(&bytes).to_be_bytes())?;
        self.next_seq = clock.next_seq;
        self.phase = clock.input_phase(meta);
        if tag == HANDOFF {
            self.position += 1;
        }
        self.out.flush()
    }

    fn step(
        &mut self,
        clock: &FrameClock,
        world: &World,
        meta: &MatchState,
        seq: u64,
        frame: &FrameData,
    ) -> io::Result<()> {
        if seq != self.next_seq || seq.checked_add(1) != Some(clock.next_seq) {
            return Err(invalid(format!(
                "expected seq {}, got {seq}",
                self.next_seq
            )));
        }
        self.out.write_all(&[STEP])?;
        write_blob(
            &mut self.out,
            &net::Packet::Frame {
                seq,
                entries: frame.clone(),
            }
            .encode(),
        )?;
        self.next_seq = clock.next_seq;
        self.position += 1;
        let before = self.phase;
        self.phase = clock.input_phase(meta);
        if checkpoint_due(seq, before != self.phase) {
            let state = clock.capture(world, meta).encode(&self.opening);
            self.out
                .write_all(&state_hash_bytes(&state).to_be_bytes())?;
            self.out.flush()?;
        }
        Ok(())
    }

    // Only an explicit local departure can seal a segment. A dropped writer,
    // failed simulation or failed write must remain distinguishable from it.
    fn seal(mut self, reason: SegmentEnd, clock: &FrameClock, world: &World, meta: &MatchState) -> io::Result<()> {
        if self.next_seq != clock.next_seq || self.phase != clock.input_phase(meta)
            || self.phase == InputPhase::Finished
        {
            return Err(invalid("recording does not match departure state"));
        }
        let state = clock.capture(world, meta).encode(&self.opening);
        let digest = reason.digest(self.position, state);
        self.out.write_all(&[reason.tag()])?;
        self.out.write_all(&self.position.to_be_bytes())?;
        self.out.write_all(&digest.to_be_bytes())?;
        self.out.flush()?;
        logging::log(&format!(
            "[replay] segment end={} next={} position={}",
            reason.name(), self.next_seq, self.position
        ));
        // Preserve the existing policy of publishing chat only on settlement.
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.out.write_all(&[END])?;
        self.out.write_all(&self.position.to_be_bytes())?;
        self.out.flush()?;
        logging::log(&format!(
            "[replay] complete next={} position={}",
            self.next_seq, self.position
        ));
        if let Some(chat) = self.chat {
            match chat.finish(&self.path) {
                Ok((messages, omitted)) => {
                    eprintln!("[replay-chat] finished messages={messages} omitted={omitted}")
                }
                Err(e) => eprintln!("[replay-chat] could not write chat file: {e}"),
            }
        }
        Ok(())
    }
}

impl Running {
    pub(crate) fn end_segment(&mut self, reason: SegmentEnd, world: &World, meta: &MatchState) {
        let Some(r) = self.recording.take() else { return };
        if let Err(e) = r.seal(reason, &self.clock, world, meta) {
            logging::log(&format!("[replay] partial: {e}"));
        }
    }

    pub(super) fn begin_recording(
        &mut self,
        world: &World,
        meta: &MatchState,
        returning: bool,
        chat: bool,
    ) {
        let result = build_fingerprint().and_then(|build| {
            Recording::start(
                Path::new("logs/replays"),
                build,
                self,
                world,
                meta,
                returning,
                chat,
            )
        });
        match result {
            Ok(r) => {
                logging::log(&format!(
                    "[replay] unified returning={returning} chat={chat} path={}",
                    r.path.display()
                ));
                self.recording = Some(r);
                after_write(&mut self.recording, Ok(()), meta);
            }
            Err(e) => logging::log(&format!("[replay] could not start: {e}")),
        }
    }

    pub(crate) fn recorded_chat(&mut self) -> Option<(u64, &mut ChatCapture)> {
        let r = self.recording.as_mut()?;
        Some((r.position, r.chat.as_mut()?))
    }

    pub(super) fn record_handoff(&mut self, state: &Timeline) {
        let Some(r) = &mut self.recording else { return };
        let result = r.boundary(HANDOFF, &state.clock(), &state.world, &state.meta);
        after_write(&mut self.recording, result, &state.meta);
    }
}

// Both paths have applied a real frame: the normal GUI tick, or draining
// already queued frames from the previous owner before taking over.
pub(super) fn applied(
    recording: &mut Option<Recording>,
    clock: &FrameClock,
    world: &World,
    meta: &MatchState,
    seq: u64,
    frame: &FrameData,
) {
    let Some(r) = recording else { return };
    let result = r.step(clock, world, meta, seq, frame);
    after_write(recording, result, meta);
}

fn after_write(recording: &mut Option<Recording>, result: io::Result<()>, meta: &MatchState) {
    let result = result.and_then(|()| {
        if meta.phase == crate::MatchPhase::Finished {
            if let Some(r) = recording.take() {
                return r.finish();
            }
        }
        Ok(())
    });
    if let Err(e) = result {
        *recording = None;
        logging::log(&format!("[replay] partial: {e}"));
    }
}

fn check(input: &mut impl Read, state: &Timeline, opening: &[u8]) -> io::Result<()> {
    if read_number(input)? != state_hash_bytes(&state.recovery_bytes(opening)) {
        return Err(invalid(format!(
            "state mismatch after seq {}",
            state.next_seq - 1
        )));
    }
    Ok(())
}

// Validate each explicitly marked anchor against the initial setup. This is
// local playback, never a replacement for live owner checks or a proof of
// what happened while the recorder was away.
fn anchor(input: &mut impl Read, opening: &[u8], initial: &Timeline) -> io::Result<Timeline> {
    let bytes = read_blob(input)?;
    initial
        .replay_anchor(opening, &bytes)
        .ok_or_else(|| invalid("bad replay anchor"))
}

pub(crate) fn verify(input: &mut impl Read, build: u64) -> io::Result<String> {
    replay(input, build, Expected::Settlement)
}

pub(crate) fn verify_segment(input: &mut impl Read, build: u64) -> io::Result<String> {
    replay(input, build, Expected::Segment)
}

enum Expected {
    Settlement,
    Segment,
}

fn replay(input: &mut impl Read, build: u64, expected: Expected) -> io::Result<String> {
    if &read_array::<8>(input)? != UNIFIED_MAGIC || read_number(input)? != build {
        return Err(invalid("unified replay requires the recording build"));
    }
    let opening = read_blob(input)?;
    let setup = Opening::decode(&opening).ok_or_else(|| invalid("invalid opening"))?;
    let first = || {
        Started::apply(setup.lobby, 1, 1, 0, &vec![(0, opening.clone())])
            .map(|s| s.timeline)
            .map_err(|_| invalid("invalid frame zero"))
    };
    let start = read_array::<1>(input)?[0];
    let mut state = match start {
        OPEN => first()?,
        RETURN => anchor(input, &opening, &first()?)?,
        _ => return Err(invalid("missing initial replay record")),
    };
    check(input, &state, &opening)?;
    let first_seq = state.next_seq - 1;
    let mut frames = u64::from(start == OPEN);
    let mut handoffs = 0u64;
    let mut position = 0u64;
    let mut checked_seq = first_seq;
    let origin = if start == OPEN { "opening" } else { "rejoin" };
    loop {
        // A checkpoint may trail the last decoded frame. Never credit a
        // partially read step or handoff, even if the simulation advanced.
        let last = state.next_seq - 1;
        let describe = |e: io::Error| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                invalid(format!(
                    "incomplete replay: position={position} last_record_seq={last} checked_seq={checked_seq}"
                ))
            } else {
                e
            }
        };
        let tag = read_array::<1>(input).map_err(describe)?[0];
        if state.phase() == Phase::Finished {
            if tag != END || read_number(input).map_err(describe)? != position || input.read(&mut [0])? != 0 {
                return Err(invalid("invalid replay end record"));
            }
            if matches!(expected, Expected::Segment) {
                return Err(invalid("settled replay: use --verify-replay"));
            }
            return Ok(format!("PASS unified start={origin} first_seq={first_seq} frames={frames} handoffs={handoffs} last_seq={last} rounds={}", state.meta.round));
        }
        match tag {
            LEFT | QUIT => {
                let reason = if tag == LEFT { SegmentEnd::Menu } else { SegmentEnd::Quit };
                if read_number(input).map_err(describe)? != position
                    || read_number(input).map_err(describe)? != reason.digest(position, state.recovery_bytes(&opening))
                    || input.read(&mut [0])? != 0
                {
                    return Err(invalid("invalid replay segment end record"));
                }
                let summary = format!("segment start={origin} first_seq={first_seq} frames={frames} handoffs={handoffs} last_seq={last} end={} settled=false", reason.name());
                return match expected {
                    Expected::Settlement => Err(invalid(format!("incomplete match: {summary}, use --verify-replay-segment"))),
                    Expected::Segment => Ok(format!("PASS {summary}")),
                };
            }
            STEP => {
                let bytes = read_blob(input).map_err(describe)?;
                let packet =
                    net::Packet::decode(&bytes).ok_or_else(|| invalid("invalid packet"))?;
                if packet.encode() != bytes {
                    return Err(invalid("noncanonical frame"));
                }
                let net::Packet::Frame { seq, entries } = packet else {
                    return Err(invalid("expected frame"));
                };
                let before = state.input_phase();
                state
                    .apply_frame(seq, &entries)
                    .map_err(|e| invalid(format!("frame {seq}: {e:?}")))?;
                if checkpoint_due(seq, before != state.input_phase()) {
                    check(input, &state, &opening).map_err(describe)?;
                    checked_seq = seq;
                }
                frames += 1;
            }
            HANDOFF => {
                state = anchor(input, &opening, &first()?).map_err(describe)?;
                check(input, &state, &opening).map_err(describe)?;
                checked_seq = state.next_seq - 1;
                handoffs += 1;
            }
            _ => return Err(invalid("expected frame or handoff before settlement")),
        }
        position += 1;
    }
}

#[cfg(test)]
pub(super) mod tests;
