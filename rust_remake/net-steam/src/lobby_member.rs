//! Lobby membership is supplementary evidence. Only Steam's lobby owner
//! query selects a successor. Member data may disappear between any two calls.
use crate::SteamTransport;
use std::collections::VecDeque;
use std::ffi::{c_char, CStr, CString};
use std::time::{Duration, Instant};
use steamworks::sys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Left,
    Entered,
    Other(u32),
}

#[derive(Debug, Clone, Copy)]
pub struct MemberEvent {
    pub peer: u64,
    pub change: Change,
    pub at: Instant,
}

struct Update(u64, MemberEvent);

// SAFETY: use the generated callback id and layout. The field is a bitmask,
// and steamworks 0.13.1's LobbyChatUpdate panics on unknown combinations.
unsafe impl steamworks::Callback for Update {
    const ID: i32 = sys::LobbyChatUpdate_t_k_iCallback as i32;

    unsafe fn from_raw(p: *mut std::ffi::c_void) -> Self {
        use sys::EChatMemberStateChange::*;
        let raw = unsafe { p.cast::<sys::LobbyChatUpdate_t>().read_unaligned() };
        let change = match raw.m_rgfChatMemberStateChange {
            x if x == k_EChatMemberStateChangeLeft as u32 => Change::Left,
            x if x == k_EChatMemberStateChangeEntered as u32 => Change::Entered,
            flags => Change::Other(flags),
        };
        Self(
            raw.m_ulSteamIDLobby,
            MemberEvent {
                peer: raw.m_ulSteamIDUserChanged,
                change,
                at: Instant::now(),
            },
        )
    }
}

const LIMIT: usize = 64;

#[derive(Default)]
pub(crate) struct MemberHistory {
    lobby: Option<u64>,
    events: VecDeque<MemberEvent>,
}

impl MemberHistory {
    pub(crate) fn reset(&mut self, lobby: Option<u64>) {
        self.lobby = lobby;
        self.clear();
    }

    pub(crate) fn clear(&mut self) {
        self.events.clear();
    }

    fn record(&mut self, Update(lobby, event): Update) {
        if self.lobby != Some(lobby) || lobby == 0 || event.peer == 0 {
            return;
        }
        if self.events.len() >= LIMIT {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn returned(&self, lobby: u64, peer: u64, now: Instant, window: Duration) -> bool {
        if self.lobby != Some(lobby) {
            return false;
        }
        let mut latest = self.events.iter().rev().filter(|e| e.peer == peer);
        match (latest.next(), latest.next()) {
            (Some(back), Some(out)) => {
                out.change == Change::Left
                    && back.change == Change::Entered
                    && out.at <= back.at
                    && back.at <= now
                    && now.duration_since(out.at) < window
            }
            _ => false,
        }
    }
}

impl SteamTransport {
    pub(crate) fn install_member_callback(&mut self) {
        let history = self.member_history.clone();
        self.register_callback(move |update: Update| {
            if let Ok(mut h) = history.lock() {
                h.record(update);
            }
        });
    }

    /// Scoped to one installed authority. Timestamps are local dispatch times.
    pub fn clear_member_history(&self) {
        if let Ok(mut h) = self.member_history.lock() {
            h.clear();
        }
    }

    pub fn recent_lobby_return(&self, lobby: u64, peer: u64, window: Duration) -> bool {
        self.servers_online()
            && self
                .member_history
                .lock()
                .is_ok_and(|h| h.returned(lobby, peer, Instant::now(), window))
    }

    /// Non-consuming snapshot for the lobby diagnostic. Never reads P2P.
    pub fn lobby_member_events(&self) -> Vec<MemberEvent> {
        self.member_history
            .lock()
            .map(|h| h.events.iter().copied().collect())
            .unwrap_or_default()
    }

    /// steamworks 0.13.1 passes a potentially null reply to CStr::from_ptr.
    /// An absent member is different from a present member with an unset key.
    pub fn lobby_member_data(&self, lobby: u64, peer: u64, key: &str) -> Option<String> {
        if lobby == 0 || peer == 0 {
            return None;
        }
        let key = CString::new(key).ok()?;
        // SAFETY: self keeps the SDK live. Use the generated accessor and read
        // the borrowed reply immediately, before any other matchmaking call.
        unsafe {
            let mm = sys::SteamAPI_SteamMatchmaking_v009();
            if mm.is_null() {
                return None;
            }
            copy_reply(sys::SteamAPI_ISteamMatchmaking_GetLobbyMemberData(
                mm,
                lobby,
                peer,
                key.as_ptr(),
            ))
        }
    }
}

/// SAFETY: a non-null SDK reply must be a live NUL-terminated string.
unsafe fn copy_reply(reply: *const c_char) -> Option<String> {
    if reply.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(reply) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_flags_cannot_become_a_departure_or_panic() {
        use steamworks::Callback;
        let mut raw = sys::LobbyChatUpdate_t {
            m_ulSteamIDLobby: 90,
            m_ulSteamIDUserChanged: 100,
            m_ulSteamIDMakingChange: 200,
            m_rgfChatMemberStateChange: 3,
        };
        // SAFETY: a live generated callback record.
        let Update(lobby, e) = unsafe { Update::from_raw(std::ptr::addr_of_mut!(raw).cast()) };
        assert_eq!((lobby, e.peer, e.change), (90, 100, Change::Other(3)));
    }

    #[test]
    fn only_a_recent_ordered_pair_from_this_lobby_and_peer_counts() {
        let t = Instant::now();
        let event = |id, change| {
            Update(
                90,
                MemberEvent {
                    peer: id,
                    change,
                    at: t,
                },
            )
        };
        let mut h = MemberHistory::default();
        let within = Duration::from_secs(25);
        let ok = |h: &MemberHistory| h.returned(90, 1, t, within);
        h.reset(Some(90));
        h.record(event(1, Change::Entered));
        h.record(event(1, Change::Left));
        h.record(event(2, Change::Entered));
        h.record(Update(91, event(1, Change::Entered).1));
        assert!(!ok(&h));
        h.record(event(1, Change::Entered));
        assert!(ok(&h)); // both callbacks in one pump, possibly the same Instant
        assert!(!h.returned(91, 1, t, within));
        assert!(!h.returned(90, 1, t + within, within));
        h.record(event(1, Change::Entered));
        assert!(!ok(&h));
        for flags in [4, 8, 16, 3] {
            h.record(event(1, Change::Left));
            h.record(event(1, Change::Other(flags)));
            h.record(event(1, Change::Entered));
            assert!(!ok(&h));
        }
        for scope in [Some(90), None, Some(91)] {
            h.reset(Some(90));
            h.record(event(1, Change::Left));
            h.record(event(1, Change::Entered));
            h.reset(scope);
            assert!(!ok(&h));
        }
        h.reset(Some(90));
        h.record(event(1, Change::Left));
        for _ in 0..LIMIT {
            h.record(event(2, Change::Entered));
        }
        h.record(event(1, Change::Entered));
        assert_eq!(h.events.len(), LIMIT);
        assert!(!ok(&h));
    }

    #[test]
    fn member_vanished_unset_acknowledged_and_malformed_are_distinct() {
        // SAFETY: only null and static C strings.
        unsafe {
            assert_eq!(copy_reply(std::ptr::null()), None);
            assert_eq!(copy_reply(c"".as_ptr()).as_deref(), Some(""));
            assert_eq!(copy_reply(c"1".as_ptr()).as_deref(), Some("1"));
            assert_eq!(copy_reply(c"\xff".as_ptr()), None);
        }
    }
}
