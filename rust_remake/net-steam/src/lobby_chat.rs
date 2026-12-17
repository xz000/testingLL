//! Player text on the Steam lobby channel, separate from lockstep and probes.

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::sync::OnceLock;
use steamworks::{sys, ChatEntryType, LobbyChatMsg};

const PREFIX: &[u8] = b"CBTEXT\x01";
const ROUND_PREFIX: &[u8] = b"CBTEXT\x02";
pub const MAX_TEXT_CHARS: usize = 160;
pub(crate) const INBOX_LIMIT: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub struct LobbyText {
    pub sender: u64,
    pub text: String,
    pub round: Option<u32>,
}

#[derive(Default)]
pub(crate) struct LobbyTextFilter {
    initialized: OnceLock<bool>,
}

impl LobbyTextFilter {
    // The transport owns the live Steam client and calls this on the game thread.
    pub(crate) fn filter(&self, message: &LobbyText) -> Option<(String, usize, bool)> {
        let input = CString::new(message.text.as_str()).ok()?;
        // Allow for multibyte replacements as well as the original UTF-8 bytes.
        let mut output = vec![0xff; message.text.len() * 3 + 1];
        let (ready, replaced) = unsafe {
            let utils = sys::SteamAPI_SteamUtils_v010();
            if utils.is_null() {
                return None;
            }
            let ready = *self
                .initialized
                .get_or_init(|| sys::SteamAPI_ISteamUtils_InitFilterText(utils, 0));
            // The SDK can still supply passthrough output when dictionaries are unavailable.
            let replaced = sys::SteamAPI_ISteamUtils_FilterText(
                utils,
                sys::ETextFilteringContext::k_ETextFilteringContextChat,
                message.sender,
                input.as_ptr(),
                output.as_mut_ptr().cast(),
                output.len() as u32,
            );
            (ready, replaced)
        };
        decode_filtered_text(&output, replaced).map(|(text, count)| (text, count, ready))
    }
}

fn decode_filtered_text(output: &[u8], replaced: i32) -> Option<(String, usize)> {
    let text = CStr::from_bytes_until_nul(output).ok()?.to_str().ok()?;
    if text.is_empty() {
        return None;
    }
    Some((text.to_owned(), usize::try_from(replaced).ok()?))
}

#[derive(Default)]
pub(crate) struct LobbyTextInbox {
    lobby: Option<u64>,
    messages: VecDeque<LobbyText>,
    binary: Option<OneShot>,
}

struct OneShot {
    from: u64,
    prefix: Vec<u8>,
    packet: Option<Vec<u8>>,
}

impl LobbyTextInbox {
    pub(crate) fn set_lobby(&mut self, lobby: Option<u64>) {
        if self.lobby != lobby {
            self.messages.clear();
            self.binary = None;
            self.lobby = lobby;
        }
    }

    pub(crate) fn arm(&mut self, lobby: u64, from: u64, prefix: &[u8]) -> bool {
        if self.lobby != Some(lobby) || from == 0 || !(4..=64).contains(&prefix.len()) {
            return false;
        }
        self.binary = Some(OneShot {
            from,
            prefix: prefix.to_vec(),
            packet: None,
        });
        true
    }

    pub(crate) fn take_binary(&mut self) -> Option<Vec<u8>> {
        let packet = self.binary.as_mut()?.packet.take()?;
        self.binary = None;
        Some(packet)
    }

    pub(crate) fn receive_packet(&mut self, lobby: u64, sender: u64, bytes: &[u8]) {
        if self.lobby != Some(lobby) || bytes.len() > 4096 {
            return;
        }
        if let Some((round, text)) = decode_packet(bytes) {
            self.receive(
                lobby,
                LobbyText {
                    sender,
                    text: text.to_owned(),
                    round,
                },
            );
        } else if let Some(slot) = &mut self.binary {
            if slot.from == sender && slot.packet.is_none() && bytes.starts_with(&slot.prefix) {
                slot.packet = Some(bytes.to_vec());
            }
        }
    }

    pub(crate) fn receive(&mut self, lobby: u64, text: LobbyText) {
        if self.lobby != Some(lobby) {
            return;
        }
        if self.messages.len() == INBOX_LIMIT {
            self.messages.pop_front();
        }
        self.messages.push_back(text);
    }

    pub(crate) fn drain(&mut self) -> Vec<LobbyText> {
        self.messages.drain(..).collect()
    }
}

pub(crate) fn encode(text: &str, round: Option<u32>) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.is_empty()
        || text.chars().count() > MAX_TEXT_CHARS
        || text.chars().any(char::is_control)
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(PREFIX.len() + text.len() + round.map_or(0, |_| 4));
    if let Some(round) = round {
        bytes.extend_from_slice(ROUND_PREFIX);
        bytes.extend_from_slice(&round.to_be_bytes());
    } else {
        bytes.extend_from_slice(PREFIX);
    }
    bytes.extend_from_slice(text.as_bytes());
    Some(bytes)
}

fn decode(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.trim().is_empty()
        || text.chars().count() > MAX_TEXT_CHARS
        || text.chars().any(char::is_control)
    {
        return None;
    }
    Some(text)
}

fn decode_packet(bytes: &[u8]) -> Option<(Option<u32>, &str)> {
    if let Some(body) = bytes.strip_prefix(PREFIX) {
        return Some((None, decode(body)?));
    }
    let (round, body) = bytes.strip_prefix(ROUND_PREFIX)?.split_at_checked(4)?;
    Some((
        Some(u32::from_be_bytes(round.try_into().ok()?)),
        decode(body)?,
    ))
}

/// Read within the callback: chat_id expires when it returns. Query the borrowed
/// SDK interface here so the callback never owns a Client or keeps the SDK alive.
pub(crate) fn read_callback(event: LobbyChatMsg, bytes: &mut [u8; 4096]) -> Option<(u64, &[u8])> {
    if !matches!(event.chat_entry_type, ChatEntryType::ChatMsg) {
        return None;
    }
    let mut sender = sys::CSteamID {
        m_steamid: sys::CSteamID_SteamID_t { m_unAll64Bits: 0 },
    };
    let mut kind = sys::EChatEntryType::k_EChatEntryTypeInvalid;
    // The callback is dispatched by the live Steam client. The output pointers
    // remain valid for the call, and the returned byte count is checked below.
    let (size, sender) = unsafe {
        let matchmaking = sys::SteamAPI_SteamMatchmaking_v009();
        if matchmaking.is_null() {
            return None;
        }
        let size = sys::SteamAPI_ISteamMatchmaking_GetLobbyChatEntry(
            matchmaking,
            event.lobby.raw(),
            event.chat_id,
            &mut sender,
            bytes.as_mut_ptr().cast(),
            bytes.len() as i32,
            &mut kind,
        );
        (size, sender.m_steamid.m_unAll64Bits)
    };
    if sender == 0
        || sender != event.user.raw()
        || kind != sys::EChatEntryType::k_EChatEntryTypeChatMsg
    {
        return None;
    }
    Some((sender, bytes.get(..usize::try_from(size).ok()?)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_binary_is_one_shot_scoped_and_separate_from_text() {
        let mut q = LobbyTextInbox::default();
        q.set_lobby(Some(9));
        assert!(q.arm(9, 100, b"CBEND1"));
        q.receive_packet(9, 200, b"CBEND1-other");
        q.receive_packet(8, 100, b"CBEND1-lobby");
        q.receive_packet(9, 100, b"CBEND2-match");
        assert_eq!(q.take_binary(), None);
        q.receive_packet(9, 100, b"CBEND1-good");
        q.receive_packet(9, 100, b"CBEND1-duplicate");
        q.receive_packet(9, 200, &encode("hello", Some(1)).unwrap());
        assert_eq!(
            q.drain(),
            [LobbyText {
                sender: 200,
                text: "hello".into(),
                round: Some(1)
            }]
        );
        assert_eq!(q.take_binary().unwrap(), b"CBEND1-good");
        q.receive_packet(9, 100, b"CBEND1-late");
        assert_eq!(q.take_binary(), None);
        assert!(q.arm(9, 100, b"CBEND1"));
        q.receive_packet(9, 100, b"CBEND1-stale");
        q.set_lobby(None);
        q.set_lobby(Some(9));
        assert_eq!(q.take_binary(), None);
    }

    #[test]
    fn steam_filter_output_uses_utf8_and_character_count() {
        assert_eq!(
            decode_filtered_text("中文\0".as_bytes(), 0),
            Some(("中文".into(), 0))
        );
        assert_eq!(
            decode_filtered_text("♥♥\0".as_bytes(), 2),
            Some(("♥♥".into(), 2))
        );
        assert_eq!(decode_filtered_text(b"missing terminator", 0), None);
        assert_eq!(decode_filtered_text(b"\xff\0", 0), None);
        assert_eq!(decode_filtered_text(b"\0", 0), None);
        assert_eq!(decode_filtered_text(b"text\0", -1), None);
    }

    #[test]
    fn inbox_keeps_only_current_room_and_caps_history() {
        let mut inbox = LobbyTextInbox::default();
        let entry = |id: usize| LobbyText {
            sender: 123,
            text: id.to_string(),
            round: None,
        };
        inbox.set_lobby(Some(1));
        for id in 0..=INBOX_LIMIT {
            inbox.receive(1, entry(id));
        }
        inbox.receive(2, entry(0));
        assert_eq!(
            inbox.drain(),
            (1..=INBOX_LIMIT).map(entry).collect::<Vec<_>>()
        );
        inbox.receive(1, entry(1));
        inbox.set_lobby(Some(2));
        inbox.receive(1, entry(1));
        inbox.receive(2, entry(2));
        assert_eq!(inbox.drain(), vec![entry(2)]);
        inbox.set_lobby(None);
        inbox.receive(2, entry(2));
        assert!(inbox.drain().is_empty());
    }

    #[test]
    fn reentering_same_room_does_not_replay_old_inbox() {
        let mut inbox = LobbyTextInbox::default();
        let message = |text: &str| LobbyText {
            sender: 123,
            text: text.to_owned(),
            round: None,
        };
        inbox.set_lobby(Some(1));
        inbox.receive(1, message("before leaving"));
        inbox.set_lobby(None);
        inbox.receive(1, message("while outside"));
        inbox.set_lobby(Some(1));
        inbox.receive(1, message("after rejoining"));
        assert_eq!(inbox.drain(), vec![message("after rejoining")]);
    }

    #[test]
    fn lobby_text_round_trips_utf8_and_rejects_other_payloads() {
        assert_eq!(
            decode_packet(&encode("  中文 hello!  ", None).unwrap()),
            Some((None, "中文 hello!"))
        );
        assert_eq!(decode_packet(b"[CB1]diag from=123"), None);
        assert_eq!(decode_packet(&[PREFIX, &[0xff]].concat()), None);
        assert_eq!(decode_packet(&[PREFIX, b"a\nb"].concat()), None);
    }

    #[test]
    fn round_text_carries_its_own_scope_and_rejects_truncated_headers() {
        let packet = encode("本轮", Some(257)).unwrap();
        assert_eq!(decode_packet(&packet), Some((Some(257), "本轮")));
        for end in 0..=ROUND_PREFIX.len() + 4 {
            assert_eq!(decode_packet(&packet[..end]), None);
        }
    }

    #[test]
    fn lobby_text_limits_count_characters() {
        let limit = "好".repeat(MAX_TEXT_CHARS);
        assert_eq!(
            decode_packet(&encode(&limit, None).unwrap()),
            Some((None, limit.as_str()))
        );
        let oversized = format!("{limit}好");
        assert!(encode(&oversized, None).is_none());
        assert!(decode_packet(&[PREFIX, oversized.as_bytes()].concat()).is_none());
        assert!(encode("  ", None).is_none());
    }
}
