use super::{fingerprint, invalid, read_array, read_number, MAGIC as REPLAY_MAGIC};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"CBCHAT01";
// V2 positions count local playback records. A handoff may rewind the game
// sequence and even the round, but cannot rewind this position.
const UNIFIED: &[u8; 8] = b"CBCHAT02";
const MESSAGE: u8 = 1;
const END: u8 = 0;
const MAX_TEXT_CHARS: usize = 160;
const MAX_TEXT_BYTES: usize = MAX_TEXT_CHARS * 4;
const MAX_CAPTURED_MESSAGES: usize = 2048;

pub(crate) struct RecordedMessage {
    pub round: u32,
    pub phase: u8,
    pub slot: u8,
    pub frame: u64,
    pub phase_ms: u64,
    pub text: String,
}

#[derive(Default)]
pub(crate) struct ChatCapture {
    messages: Vec<RecordedMessage>,
    omitted: usize,
}

impl ChatCapture {
    /// Called only after the game recorder has opened successfully.
    pub fn start(enabled: bool, notice_published: bool) -> Option<Self> {
        (enabled && notice_published).then(Self::default)
    }

    pub fn push(&mut self, message: RecordedMessage) {
        if self.messages.len() == MAX_CAPTURED_MESSAGES || !valid_text(&message.text) {
            self.omitted = self.omitted.saturating_add(1);
        } else {
            self.messages.push(message);
        }
    }

    pub fn finish(&self, replay: &Path) -> io::Result<(usize, usize)> {
        if self.messages.is_empty() {
            return Ok((0, self.omitted));
        }
        let destination = replay.with_extension("cbchat");
        let temporary = replay.with_extension("cbchat.tmp");
        let (identity, version) = replay_fingerprint(replay)?;
        if destination.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "chat file already exists",
            ));
        }
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        let result = (|| {
            let mut out = BufWriter::new(file);
            self.write(&mut out, identity, version)?;
            out.flush()?;
            out.get_ref().sync_all()?;
            drop(out);
            fs::rename(&temporary, &destination)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map(|()| (self.messages.len(), self.omitted))
    }

    fn write(&self, out: &mut impl Write, replay_id: u64, version: &[u8; 8]) -> io::Result<()> {
        out.write_all(version)?;
        out.write_all(&replay_id.to_be_bytes())?;
        for message in &self.messages {
            out.write_all(&[MESSAGE])?;
            out.write_all(&message.round.to_be_bytes())?;
            out.write_all(&[message.phase, message.slot])?;
            out.write_all(&message.frame.to_be_bytes())?;
            out.write_all(&message.phase_ms.to_be_bytes())?;
            out.write_all(&(message.text.len() as u16).to_be_bytes())?;
            out.write_all(message.text.as_bytes())?;
        }
        out.write_all(&[END])?;
        out.write_all(&(self.messages.len() as u64).to_be_bytes())
    }
}

fn valid_text(body: &str) -> bool {
    !body.trim().is_empty()
        && body.len() <= MAX_TEXT_BYTES
        && body.chars().count() <= MAX_TEXT_CHARS
        && !body.chars().any(char::is_control)
}

fn replay_fingerprint(replay_path: &Path) -> io::Result<(u64, &'static [u8; 8])> {
    let mut replay = BufReader::new(File::open(replay_path)?);
    let magic = read_array::<8>(&mut replay)?;
    let version = match &magic {
        REPLAY_MAGIC => MAGIC,
        #[cfg(feature = "unified-ffa")]
        super::UNIFIED_MAGIC => UNIFIED,
        _ => return Err(invalid("invalid replay header")),
    };
    Ok((fingerprint(magic.as_slice().chain(replay))?, version))
}

pub(crate) fn verify_chat_file(replay_path: &Path) -> io::Result<String> {
    let (replay_id, version) = replay_fingerprint(replay_path)?;
    let chat_path = replay_path.with_extension("cbchat");
    let count = verify_version(&mut BufReader::new(File::open(chat_path)?), replay_id, version)?;
    Ok(format!("PASS chat matched replay, {count} message(s)"))
}

fn verify_version(input: &mut impl Read, replay_id: u64, version: &[u8; 8]) -> io::Result<u64> {
    if &read_array::<8>(input)? != version {
        return Err(invalid("unsupported replay chat format"));
    }
    if read_number(input)? != replay_id {
        return Err(invalid("chat belongs to a different replay"));
    }
    let mut count = 0u64;
    let mut last_round_frame = None;
    let mut text = [0; MAX_TEXT_BYTES];
    loop {
        match read_array::<1>(input)?[0] {
            END => {
                if read_number(input)? != count || input.read(&mut [0])? != 0 {
                    return Err(invalid("invalid replay chat end record"));
                }
                return Ok(count);
            }
            MESSAGE => {
                let round = u32::from_be_bytes(read_array(input)?);
                let [phase, _slot] = read_array(input)?;
                let frame = read_number(input)?;
                let _phase_ms = read_number(input)?;
                let size = usize::from(u16::from_be_bytes(read_array(input)?));
                if phase > 3
                    || last_round_frame.is_some_and(|(last_round, last_frame)| {
                        (version == MAGIC && round < last_round) || frame < last_frame
                    })
                {
                    return Err(invalid("invalid replay chat position"));
                }
                last_round_frame = Some((round, frame));
                let bytes = text
                    .get_mut(..size)
                    .ok_or_else(|| invalid("chat text too large"))?;
                input.read_exact(bytes)?;
                let body = std::str::from_utf8(bytes).map_err(|_| invalid("invalid chat UTF-8"))?;
                if !valid_text(body) {
                    return Err(invalid("invalid chat text"));
                }
                count = count
                    .checked_add(1)
                    .ok_or_else(|| invalid("chat message count overflow"))?;
            }
            _ => return Err(invalid("unknown replay chat record")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify(input: &mut impl Read, replay_id: u64) -> io::Result<u64> {
        verify_version(input, replay_id, MAGIC)
    }

    fn message(bytes: &mut Vec<u8>, frame: u64, phase_ms: u64, text: &[u8]) {
        bytes.push(MESSAGE);
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&[0, 1]); // shop, slot 1
        bytes.extend_from_slice(&frame.to_be_bytes());
        bytes.extend_from_slice(&phase_ms.to_be_bytes());
        bytes.extend_from_slice(&(text.len() as u16).to_be_bytes());
        bytes.extend_from_slice(text);
    }

    fn fixture(second_frame: u64, second_text: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&7u64.to_be_bytes());
        message(&mut bytes, 60, 5, "准备好了".as_bytes());
        message(&mut bytes, second_frame, 17, second_text);
        bytes.push(END);
        bytes.extend_from_slice(&2u64.to_be_bytes());
        bytes
    }

    #[test]
    fn chat_requires_host_opt_in_and_published_notice_only() {
        assert!(ChatCapture::start(false, false).is_none());
        assert!(ChatCapture::start(false, true).is_none());
        assert!(ChatCapture::start(true, false).is_none());
        assert!(ChatCapture::start(true, true).is_some());
    }

    #[test]
    fn verifies_multiple_shop_messages_on_the_same_frame() {
        assert_eq!(verify(&mut fixture(60, b"OK").as_slice(), 7).unwrap(), 2);
    }

    #[test]
    fn capture_writes_bounded_records_accepted_by_the_reader() {
        let mut capture = ChatCapture::default();
        for seq in 0..=MAX_CAPTURED_MESSAGES as u64 {
            capture.push(RecordedMessage {
                round: 1,
                phase: 1,
                slot: 2,
                frame: seq,
                phase_ms: seq * 16,
                text: "中文 test".to_owned(),
            });
        }
        let mut bytes = Vec::new();
        capture.write(&mut bytes, 7, MAGIC).unwrap();
        assert_eq!(
            verify(&mut bytes.as_slice(), 7).unwrap(),
            MAX_CAPTURED_MESSAGES as u64
        );
        assert_eq!(capture.omitted, 1);
        assert!(verify(&mut bytes.as_slice(), 8).is_err());
    }

    #[test]
    fn rejects_mismatch_truncation_corruption_and_trailing_bytes() {
        let mut valid = fixture(60, b"OK");
        assert!(verify(&mut valid.as_slice(), 8).is_err());
        for end in 0..valid.len() {
            assert!(
                verify(&mut &valid[..end], 7).is_err(),
                "prefix ending at {end}"
            );
        }
        assert!(verify(&mut fixture(59, b"OK").as_slice(), 7).is_err());
        assert!(verify(&mut fixture(60, b"\xff").as_slice(), 7).is_err());
        assert!(verify(&mut fixture(60, &[b'x'; MAX_TEXT_BYTES + 1]).as_slice(), 7).is_err());
        valid.push(0);
        assert!(verify(&mut valid.as_slice(), 7).is_err());
    }
}
