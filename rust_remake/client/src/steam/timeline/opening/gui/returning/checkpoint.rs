//! One local comparison point per build family and account. Even a valid
//! file cannot install a World. Only Away::poll can accept the owner's reply.
use super::*;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAGIC: &[u8] = b"CBRJ1";
const LIMIT: usize = 512 * 1024;
const INTERVAL: Duration = Duration::from_secs(10);

fn path(me: u64) -> PathBuf {
    crate::local_settings::default_path()
        .with_file_name(format!("unified-rejoin-{}-{me}.bin", crate::appid::APP_ID))
}

pub(super) fn store(path: &Path, history: &RejoinSession, snapshot: &[u8]) -> io::Result<()> {
    let name = history.room_name.as_bytes();
    let len = u16::try_from(name.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut bytes = Vec::with_capacity(47 + name.len() + snapshot.len());
    bytes.extend(MAGIC);
    bytes.extend(crate::appid::APP_ID.to_be_bytes());
    bytes.extend(history.protocol_version.to_be_bytes());
    bytes.extend(history.my_steam_id.to_be_bytes());
    bytes.extend(history.host_id.to_be_bytes());
    bytes.extend(history.saved_at_unix.to_be_bytes());
    bytes.extend(len.to_be_bytes());
    bytes.extend(name);
    bytes.extend(snapshot);
    bytes.extend(state_hash_bytes(&bytes).to_be_bytes());
    if bytes.len() > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    crate::local_settings::replace_local_file(path, &bytes)
}

fn decode(bytes: &[u8], me: u64, now: u64, max_age: Option<u64>) -> Option<Away> {
    // Corruption check only. Identity comes from Steam and the live lobby.
    let (data, checksum) = bytes.split_at(bytes.len().checked_sub(8)?);
    if checksum != state_hash_bytes(data).to_be_bytes() {
        return None;
    }
    let data = data.strip_prefix(MAGIC)?;
    if data.get(..4)? != crate::appid::APP_ID.to_be_bytes()
        || data.get(4..8)? != game_core::PROTOCOL_VERSION.to_be_bytes()
        || data.get(8..16)? != me.to_be_bytes()
        || me == 0
    {
        return None;
    }
    let host_id = u64::from_be_bytes(data.get(16..24)?.try_into().ok()?);
    let saved_at_unix = u64::from_be_bytes(data.get(24..32)?.try_into().ok()?);
    let len = usize::from(u16::from_be_bytes(data.get(32..34)?.try_into().ok()?));
    let room_name = std::str::from_utf8(data.get(34..34 + len)?)
        .ok()?
        .to_owned();
    let (record, opening, state) = recovery::from_checkpoint(me, data.get(34 + len..)?)?;
    if !record.players.contains(&host_id) {
        return None;
    }
    let history = RejoinSession {
        lobby_id: record.lobby,
        match_key: net_steam::session::MATCH_VALUE.to_owned(),
        my_steam_id: me,
        participants: record.players,
        protocol_version: game_core::PROTOCOL_VERSION,
        saved_at_unix,
        ended: false,
        round: state.meta.round,
        host_id,
        room_name,
        in_match: true,
    };
    if !history.is_candidate(now, max_age, net_steam::session::MATCH_VALUE) {
        return None;
    }
    Some(Away {
        history,
        opening,
        state,
        last_request_elapsed: 0.0,
        buf: vec![0; 256 * 1024],
    })
}

pub(super) fn read(
    path: &Path,
    me: u64,
    now: u64,
    max_age: Option<u64>,
) -> io::Result<Option<Away>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Ok(None);
    }
    Ok(decode(&bytes, me, now, max_age))
}

pub(super) fn discard(me: u64) {
    if let Err(e) = std::fs::remove_file(path(me)) {
        if e.kind() != io::ErrorKind::NotFound {
            logging::log(&format!("[unified] checkpoint remove failed: {e}"));
        }
    }
}

impl Game {
    pub(crate) fn discard_unified_checkpoint(&self) {
        discard(self.steam_my_id);
    }

    pub(crate) fn load_unified_checkpoint(&mut self) {
        if self.unified.is_some()
            || self.unified_away.is_some()
            || self.steam_rejoin_target.is_some()
        {
            return;
        }
        let Some(session) = self.steam_sess.as_ref() else {
            return;
        };
        let me = session.transport.steam_id();
        match read(
            &path(me),
            me,
            crate::unix_now(),
            self.local_settings.rejoin_window.secs(),
        ) {
            Ok(Some(ticket)) => {
                logging::log(&format!(
                    "[unified] checkpoint loaded me={me} lobby={} next={}",
                    ticket.history.lobby_id, ticket.state.next_seq
                ));
                self.unified_away = Some(ticket);
                self.refresh_rejoin_prompt();
            }
            Ok(None) => logging::log("[unified] checkpoint expired or invalid"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => logging::log(&format!("[unified] checkpoint read failed: {e}")),
        }
    }

    pub(crate) fn save_unified_checkpoint(&mut self, force: bool) {
        let Some(run) = self.unified.as_mut() else {
            return;
        };
        if self.steam_migrating || self.steam_rejoin_handshaking {
            return;
        }
        let phase = run.clock.input_phase(&self.meta);
        if !force
            && run.last_checkpoint.is_some_and(|(time, old)| {
                old == phase && (phase == InputPhase::Finished || time.elapsed() < INTERVAL)
            })
        {
            return;
        }
        run.last_checkpoint = Some((Instant::now(), phase));
        if phase == InputPhase::Finished {
            discard(self.steam_my_id);
            return;
        }
        let Some(history) = self.unified_return_history() else {
            return;
        };
        let Some(run) = self.unified.as_ref() else {
            return;
        };
        let snapshot = run
            .clock
            .capture(&self.world, &self.meta)
            .encode(&run.opening);
        if let Err(e) = store(&path(history.my_steam_id), &history, &snapshot) {
            logging::log(&format!("[unified] checkpoint write failed: {e}"));
        }
    }
}
