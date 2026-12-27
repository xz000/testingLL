//! Voluntary leave or restart and Y to return. The retained
//! state only validates the host response. It never supplies a profile to it.
use super::super::{recovery, Timeline};
use super::*;
use crate::rejoin::RejoinSession;
use game_core::world_ser::state_hash_bytes;

mod checkpoint;

// Only the returning player's own Steam member data. No host ID, slot,
// snapshot or game command is accepted from this field.
pub(super) const REJOIN_KEY: &str = "cb_rejoining";

pub(super) fn notice_for(opening: &[u8], lobby: u64) -> Option<String> {
    let record = Opening::decode(opening)?;
    (record.lobby == lobby).then(|| format!("v1:{}", record.match_id))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReturnNotice {
    Waiting,
    Restored,
}

pub(super) fn member_value(notice: &str, waiting: bool) -> String {
    // Member data is a latest value. A follower may miss Waiting entirely.
    if waiting { notice.to_owned() } else { format!("restored:{notice}") }
}

pub(super) fn read_notice(opening: &[u8], lobby: u64, value: &str) -> Option<ReturnNotice> {
    let (state, value) = match value.strip_prefix("restored:") {
        Some(v) => (ReturnNotice::Restored, v),
        None => (ReturnNotice::Waiting, value),
    };
    if !value.starts_with("v1:") || value != notice_for(opening, lobby)? {
        return None;
    }
    Some(state)
}

pub(super) fn clear_on_promotion(t: &net_steam::SteamTransport, lobby: u64) {
    // A restored player may become owner in a later election of this match.
    t.matchmaking().set_lobby_member_data(
        net_steam::steamworks::LobbyId::from_raw(lobby),
        REJOIN_KEY,
        "0",
    );
}

fn publish_return(t: &net_steam::SteamTransport, ticket: &Away, waiting: bool) {
    let history = &ticket.history;
    if history.host_id != history.my_steam_id || history.my_steam_id != t.steam_id() {
        return;
    }
    let Some(value) = notice_for(&ticket.opening, history.lobby_id) else { return };
    t.matchmaking().set_lobby_member_data(
        net_steam::steamworks::LobbyId::from_raw(history.lobby_id),
        REJOIN_KEY,
        &member_value(&value, waiting),
    );
    // The binding returns void. This records a local call, not delivery.
    logging::log(&format!("[unified] former host rejoin notice submitted waiting={waiting}"));
}

#[cfg(test)]
mod tests {
    use super::super::tests::setup_nodes;
    use super::*;
    use game_core::item::ItemId::Boots1;
    use net::Peer;

    fn view(owner: u64) -> recovery::LobbyView<'static> {
        recovery::LobbyView {
            lobby: 900,
            owner,
            members: &[100, 200, 300],
        }
    }

    fn former_owner(a_start: Started) -> Away {
        let old = RejoinSession {
            lobby_id: 900,
            match_key: net_steam::session::MATCH_VALUE.to_owned(),
            my_steam_id: 100,
            participants: a_start.players,
            protocol_version: game_core::PROTOCOL_VERSION,
            saved_at_unix: 1,
            ended: false,
            round: 1,
            host_id: 100,
            room_name: String::new(),
            in_match: true,
        };
        Away {
            history: old,
            opening: a_start.committed,
            state: a_start.timeline,
            last_request_elapsed: 0.0,
            buf: vec![0; 256 * 1024],
        }
    }

    fn restart_file(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("unified-{label}-{}.bin", std::process::id()))
    }

    #[test]
    fn restart_validates_identity_format_expiry_and_corruption() {
        let (_, _, [a, ..]) = setup_nodes();
        let mut away = former_owner(a);
        let path = restart_file("validate");
        let snapshot = away.state.save().encode(&away.opening);
        away.history.room_name = "房间名".into();
        checkpoint::store(&path, &away.history, &snapshot).unwrap();
        let read = |me, now| checkpoint::read(&path, me, now, Some(10)).unwrap();
        assert_eq!(read(100, 11).unwrap().history.room_name, "房间名");
        assert!(read(100, 12).is_none());
        assert!(read(100, 0).is_none());
        assert!(read(200, 2).is_none());
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[8] ^= 1; // wrong AppID with valid checksum
        let end = bytes.len() - 8;
        let checksum = state_hash_bytes(&bytes[..end]);
        bytes[end..].copy_from_slice(&checksum.to_be_bytes());
        std::fs::write(&path, &bytes).unwrap();
        assert!(read(100, 2).is_none());
        bytes[8] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(read(100, 2).is_none());
        std::fs::write(&path, &bytes[..5]).unwrap();
        assert!(read(100, 2).is_none());
        let current = away.history.protocol_version;
        // Even a valid snapshot/checksum cannot upgrade an old match.
        for other in [current - 1, 115, 118, 10_119] {
            away.history.protocol_version = other;
            checkpoint::store(&path, &away.history, &snapshot).unwrap();
            assert!(read(100, 2).is_none(), "accepted checkpoint v{other}");
        }
        away.history.protocol_version = current;
        away.history.host_id = 777;
        checkpoint::store(&path, &away.history, &snapshot).unwrap();
        assert!(read(100, 2).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn restart_cannot_promote_self_or_install_a_different_match() {
        let (mut host, [mut cli, _], [a, b, _]) = setup_nodes();
        let path = restart_file("identity");
        let mut prev = former_owner(b);
        prev.history.my_steam_id = 200;
        checkpoint::store(&path, &prev.history, &prev.state.save().encode(&prev.opening)).unwrap();
        let mut ticket = checkpoint::read(&path, 200, 1, None).unwrap().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(ticket.prepare(&mut cli, &prev.history, view(200)).is_err());
        assert_eq!(ticket.prepare(&mut cli, &prev.history, view(100)), Ok(1));
        assert!(!ticket.poll(&mut cli, view(100), 0.0).unwrap());
        let mut wrong = Opening::decode(&a.committed).unwrap();
        wrong.match_id += 1;
        let other = wrong.encode();
        host.poll_with_recovery_snapshot(&mut ticket.buf, || a.timeline.save().encode(&other));
        assert!(!ticket.poll(&mut cli, view(100), 0.1).unwrap());
        assert_eq!(ticket.state.next_seq, 1);
    }

    #[test]
    fn return_request_before_successor_finishes_promotion() {
        let (mut a, [mut b, _], [a_start, b_start, _]) = setup_nodes();
        let mut ticket = former_owner(a_start);
        let history = ticket.history.clone();
        let mut state = b_start.timeline;
        a.broadcast_leave(100);
        // Steam has elected B, but its game loop is still a client.
        let owner = Peer::Steam { id: 200, conn: None };
        let mut cli = ClientLockstep::new(a.into_transport(), 0, owner);
        let mail = cli.transport_ref().mail.clone();
        let queued = || {
            mail.borrow().get(&owner).into_iter().flatten()
                .filter(|(_, bytes)| matches!(net::Packet::decode(bytes),
                    Some(net::Packet::ReconnectReq { identity: 100, last_known_seq: 1 })))
                .count()
        };
        assert_eq!(ticket.prepare(&mut cli, &history, view(200)), Ok(0));
        assert_eq!(queued(), 1);
        b.pump_learning(&mut ticket.buf).unwrap();
        assert_eq!(queued(), 0);
        let election = recovery::loss::Election {
            view: view(200),
            leave: b.take_host_left(),
            returned: Some(100),
            rejoining: None,
        };
        let (mut host, _) = recovery::loss::promote_observed(
            b, &mut state, &ticket.opening, election, &mut ticket.buf, None, |_, _, _| {},
        ).unwrap();
        for i in 0..1200 {
            assert!(!ticket.poll(&mut cli, view(200), i as f64 / 1200.0).unwrap());
        }
        assert!(ticket.poll(&mut cli, view(300), 1.0).is_err());
        assert_eq!(queued(), 0);
        assert_eq!(host.online_ids(200), [200, 300]);
        assert!(!ticket.poll(&mut cli, view(200), 1.0).unwrap());
        assert!(!ticket.poll(&mut cli, view(200), 1.01).unwrap());
        assert_eq!(queued(), 1);
        state.poll_host(&mut host, &ticket.opening, &mut ticket.buf).unwrap();
        assert!(ticket.poll(&mut cli, view(200), 2.1).unwrap());
        assert_eq!(queued(), 0); // the paired snapshot takes priority, even if late
        assert!(ticket.state.save() == state.save());
        assert_eq!(host.online_ids(200), [100, 200, 300]);
    }

    #[test]
    fn no_request_burst_after_stall_or_new_request_at_deadline() {
        let (a, _, [a_start, _, _]) = setup_nodes();
        let mut ticket = former_owner(a_start);
        let old = ticket.history.clone();
        let peer = Peer::Steam { id: 200, conn: None };
        let mut cli = ClientLockstep::new(a.into_transport(), 0, peer);
        ticket.prepare(&mut cli, &old, view(200)).unwrap();
        let mail = cli.transport_ref().mail.clone();
        let initial = mail.borrow()[&peer].len();
        for elapsed in [9.0, 9.0, 9.8, crate::STEAM_REJOIN_TIMEOUT_SECS] {
            assert!(!ticket.poll(&mut cli, view(200), elapsed).unwrap());
        }
        assert_eq!(mail.borrow()[&peer].len(), initial + 1);
    }

    #[test]
    fn former_owner_can_return_to_slot_zero_only_under_the_verified_successor() {
        let (a, [b, _], [a_start, b_start, _]) = setup_nodes();
        let mut ticket = former_owner(a_start);
        let old = ticket.history.clone();
        let mut state = b_start.timeline;
        let mut host = recovery::loss::promote(
            b,
            &mut state,
            &ticket.opening,
            recovery::LobbyView {
                owner: 200,
                members: &[200, 300],
                lobby: 900,
            },
            &mut ticket.buf,
        )
        .unwrap();
        let mut cli = ClientLockstep::new(
            a.into_transport(),
            2,
            Peer::Steam {
                id: 200,
                conn: None,
            },
        );
        assert!(ticket.prepare(&mut cli, &old, view(100)).is_err());
        assert!(ticket.prepare(&mut cli, &old, view(300)).is_err());
        for _ in 0..500 {
            let (seq, frame) = host.try_emit().unwrap();
            state.apply_host_frame(&mut host, seq, &frame).unwrap();
        }
        assert_eq!(ticket.prepare(&mut cli, &old, view(200)), Ok(0));
        state
            .poll_host(&mut host, &ticket.opening, &mut ticket.buf)
            .unwrap();
        assert!(ticket.poll(&mut cli, view(300), 0.1).is_err());
        assert_eq!(ticket.state.next_seq, 1);
        assert!(ticket.poll(&mut cli, view(200), 0.2).unwrap());
        assert!(ticket.state.save() == state.save());
        assert_eq!(host.participant_ids(200), [100, 200, 300]);
        assert_eq!(host.online_ids(200), [100, 200, 300]);
    }

    #[test]
    fn y_return_verifies_both_views_and_continues_across_cutoff_without_rebuying() {
        return_across_cutoff(false);
    }

    #[test]
    fn restart_after_purchase_uses_current_owner_snapshot_across_cutoff() {
        return_across_cutoff(true);
    }

    fn return_across_cutoff(restart: bool) {
        for resume in [75, 300, 479, 480, 500] {
            let (mut host, [mut b, _c], [a, bs, _]) = setup_nodes();
            let (mut h, mut hw, mut hm, players, _) = Running::from_start(a);
            let (mut r, mut w, mut meta, _, slot) = Running::from_start(bs);
            send(
                None,
                Some(&mut b),
                Action::Shop {
                    round: 1,
                    command: ShopCommand::BuyItem(Boots1),
                },
            )
            .unwrap();
            h.serve(&mut host, &hw, &hm);
            let (seq, frame) = host.try_emit().unwrap();
            h.apply(&mut hw, &mut hm, 0, seq, &frame).unwrap();
            let received = b.step_frame(&mut r.buf).unwrap().unwrap();
            assert_eq!(
                r.apply(&mut w, &mut meta, slot, seq, &received).unwrap(),
                Some((ShopCommand::BuyItem(Boots1), Ok(())))
            );
            let paid = meta.profiles[1].gold;
            let history = RejoinSession {
                lobby_id: 900,
                match_key: net_steam::session::MATCH_VALUE.to_owned(),
                my_steam_id: 200,
                participants: players,
                protocol_version: game_core::PROTOCOL_VERSION,
                saved_at_unix: 1,
                ended: false,
                round: 1,
                host_id: 100,
                room_name: String::new(),
                in_match: true,
            };
            let state = Timeline::restore(&r.clock.capture(&w, &meta)).unwrap();
            let mut ticket = Away {
                history: history.clone(),
                opening: r.opening,
                state,
                last_request_elapsed: 0.0,
                buf: r.buf,
            };
            if restart {
                let path = restart_file("shop");
                checkpoint::store(&path, &history, &ticket.state.save().encode(&ticket.opening)).unwrap();
                drop(ticket);
                ticket = checkpoint::read(&path, 200, 2, None).unwrap().unwrap();
                std::fs::remove_file(path).unwrap();
            }
            b.send_leave(200).unwrap();
            h.serve(&mut host, &hw, &hm);
            assert!(!host.online_ids(100).contains(&200));
            while host.next_seq() < resume {
                let (seq, frame) = host.try_emit().unwrap();
                h.apply(&mut hw, &mut hm, 0, seq, &frame).unwrap();
                host.set_unified_input_phase(h.clock.input_phase(&hm));
            }
            let mut c = ClientLockstep::new(
                b.into_transport(),
                2,
                Peer::Steam {
                    id: 100,
                    conn: None,
                },
            );
            assert!(ticket.prepare(&mut c, &history, view(300)).is_err());
            let mut wrong = history.clone();
            wrong.participants.swap(1, 2);
            assert!(ticket.prepare(&mut c, &wrong, view(100)).is_err());
            assert_eq!(c.expect_seq(), 0);
            assert_eq!(ticket.prepare(&mut c, &history, view(100)), Ok(1));
            assert_eq!(c.expect_seq(), 2);
            // With the same host, the existing one-shot path is unchanged.
            let peer = c.host_peer();
            let mail = c.transport_ref().mail.clone();
            let before = mail.borrow()[&peer].len();
            assert!(!ticket.poll(&mut c, view(100), 1.5).unwrap());
            assert_eq!(mail.borrow()[&peer].len(), before);
            h.serve(&mut host, &hw, &hm);
            assert!(host.online_ids(100).contains(&200));
            assert!(ticket.poll(&mut c, view(300), 1.6).is_err());
            assert_eq!(c.expect_seq(), 2);
            assert!(ticket.poll(&mut c, view(100), 1.7).unwrap());
            assert_eq!(c.expect_seq(), resume);
            assert_eq!(ticket.state.meta.profiles[1].gold, paid);
            assert!(ticket.state.save() == h.clock.capture(&hw, &hm));
            let (seq, frame) = host.try_emit().unwrap();
            assert_eq!(seq, resume);
            h.apply(&mut hw, &mut hm, 0, seq, &frame).unwrap();
            let actual = c.step_frame(&mut ticket.buf).unwrap().unwrap();
            ticket.state.apply_frame(seq, &actual).unwrap();
            assert!(ticket.state.save() == h.clock.capture(&hw, &hm));
        }
    }
}

impl Running {
    pub(super) fn serve<T: Transport>(
        &mut self,
        host: &mut HostLockstep<T>,
        world: &World,
        meta: &MatchState,
    ) {
        let seq = host.next_seq();
        if seq != self.clock.next_seq {
            logging::log(&format!(
                "[unified] snapshot blocked host={seq} applied={}",
                self.clock.next_seq
            ));
            host.poll(&mut self.buf);
            return;
        }
        host.poll_with_recovery_snapshot(&mut self.buf, || {
            let bytes = self.clock.capture(world, meta).encode(&self.opening);
            logging::log(&format!(
                "[unified] snapshot next={seq} bytes_hash={:016x}",
                state_hash_bytes(&bytes)
            ));
            bytes
        });
    }
}

pub(crate) struct Away {
    pub(crate) history: RejoinSession,
    opening: Vec<u8>,
    state: Timeline,
    last_request_elapsed: f64,
    buf: Vec<u8>,
}

impl Away {
    fn prepare<T: Transport>(
        &mut self,
        cli: &mut ClientLockstep<T>,
        history: &RejoinSession,
        view: recovery::LobbyView<'_>,
    ) -> Result<u8, FrameError> {
        let record = Opening::decode(&self.opening).ok_or(FrameError::InvalidSetup)?;
        let me = history.my_steam_id;
        if history != &self.history
            || record.lobby != history.lobby_id
            || record.players != history.participants
            || !record.players.contains(&history.host_id)
            || !matches!(cli.transport_ref().local(), net::Peer::Steam{id,conn:None} if id==me)
            || history.recovery_host(view.owner, view.members) != Some(view.owner)
            || !matches!(cli.host_peer(), net::Peer::Steam{id,conn:None} if id==view.owner)
        {
            return Err(FrameError::InvalidRecovery);
        }
        // The saved host can be us, or a player who left in our absence.
        // Pin the *current* Steam owner via the installed lockstep peer.
        recovery::check_view(&view, history.lobby_id, view.owner, me)?;
        let slot = recovery::prepare_rejoin(cli, &self.state, &self.opening, view)?;
        self.last_request_elapsed = 0.0;
        Ok(slot)
    }

    fn poll<T: Transport>(
        &mut self,
        cli: &mut ClientLockstep<T>,
        view: recovery::LobbyView<'_>,
        elapsed: f64,
    ) -> Result<bool, FrameError> {
        let net::Peer::Steam {
            id: owner,
            conn: None,
        } = cli.host_peer()
        else {
            return Err(FrameError::InvalidRecovery);
        };
        recovery::check_view(
            &view,
            self.history.lobby_id,
            owner,
            self.history.my_steam_id,
        )?;
        if self.state.poll_rejoin(cli, &self.opening, owner, &mut self.buf)? {
            return Ok(true);
        }
        // Steam can elect a successor before its game loop has switched
        // from ClientLockstep to HostLockstep. A reliable request received
        // in that interval has no host to answer it. Only ask the pinned
        // successor again, at most once a second within the original wait.
        if owner != self.history.host_id
            && elapsed < crate::STEAM_REJOIN_TIMEOUT_SECS
            && elapsed >= self.last_request_elapsed + 1.0
        {
            self.last_request_elapsed = elapsed;
            cli.send_reconnect_req(self.history.my_steam_id)
                .map_err(|_| FrameError::Transport)?;
            logging::log(&format!(
                "[unified] rejoin snapshot requested again owner={owner} elapsed={elapsed:.3}"
            ));
        }
        Ok(false)
    }
}

impl Game {
    fn unified_return_history(&self) -> Option<RejoinSession> {
        let run = self.unified.as_ref()?;
        if self.steam_migrating || run.clock.phase(&self.meta) == Phase::Finished {
            return None;
        }
        let host_id = match (&self.steam_host_ls, &self.steam_cli_ls) {
            (Some(h), None) if h.next_seq() == run.clock.next_seq => self.steam_my_id,
            (None, Some(c)) if c.expect_seq() == run.clock.next_seq => {
                let net::Peer::Steam { id, conn: None } = c.host_peer() else {
                    return None;
                };
                id
            }
            _ => return None,
        };
        Some(RejoinSession {
            lobby_id: self.steam_lobby_id?,
            match_key: net_steam::session::MATCH_VALUE.to_owned(),
            my_steam_id: self.steam_my_id,
            participants: self.steam_participants.clone(),
            protocol_version: game_core::PROTOCOL_VERSION,
            saved_at_unix: crate::unix_now(),
            ended: false,
            round: self.meta.round,
            host_id,
            room_name: self.steam_current_room_info().0,
            in_match: true,
        })
    }

    pub(crate) fn remember_unified_return(&self) -> Option<Away> {
        let history = self.unified_return_history()?;
        let run = self.unified.as_ref()?;
        let state = Timeline::restore(&run.clock.capture(&self.world, &self.meta)).ok()?;
        logging::log(&format!(
            "[unified] left next={} slot={}",
            state.next_seq, self.steam_my_index
        ));
        Some(Away {
            history,
            opening: run.opening.clone(),
            state,
            last_request_elapsed: 0.0,
            buf: vec![0; 256 * 1024],
        })
    }

    pub(crate) fn forget_unified_return(&mut self, lobby: u64) {
        if let Some(a) = self.unified_away.as_ref().filter(|a| a.history.lobby_id == lobby) {
            checkpoint::discard(a.history.my_steam_id);
            self.unified_away = None;
        }
    }

    pub(crate) fn begin_unified_return(&mut self, history: &RejoinSession, now: f64) {
        self.steam_rejoin_started_at = now;
        let (Some(lobby), Some(ticket), Some(cli)) = (
            self.steam_lobby_id,
            self.unified_away.as_mut(),
            self.steam_cli_ls.as_mut(),
        ) else {
            self.fail_unified("缺少归队资料");
            return;
        };
        let members = lobby_member_ids(cli.transport_ref(), lobby);
        let owner = lobby_owner(cli.transport_ref(), lobby);
        match ticket.prepare(
            cli,
            history,
            recovery::LobbyView {
                lobby,
                owner,
                members: &members,
            },
        ) {
            Ok(slot) => {
                self.steam_my_index = slot;
                publish_return(cli.transport_ref(), ticket, true);
            }
            Err(e) => self.fail_unified(&format!("归队身份或房主不匹配 {e:?}")),
        }
    }

    pub(crate) fn poll_unified_return(&mut self, ctx: &Context) {
        let now = ctx.time.time_since_start().as_secs_f64();
        self.accumulator = 0.0;
        if now - self.steam_rejoin_started_at >= crate::STEAM_REJOIN_TIMEOUT_SECS {
            logging::log(&format!(
                "[unified] rejoin timeout elapsed={:.3} last_request_elapsed={:.3}",
                now - self.steam_rejoin_started_at,
                self.unified_away.as_ref().map_or(0.0, |t| t.last_request_elapsed)
            ));
            self.reset_to_main_menu(true);
            self.menu_hint = "等待统一帧归队快照超时".to_owned();
            return;
        }
        let (Some(lobby), Some(mut ticket), Some(cli)) = (
            self.steam_lobby_id,
            self.unified_away.take(),
            self.steam_cli_ls.as_mut(),
        ) else {
            self.fail_unified("归队会话中断");
            return;
        };
        let members = lobby_member_ids(cli.transport_ref(), lobby);
        let owner = lobby_owner(cli.transport_ref(), lobby);
        match ticket.poll(
            cli,
            recovery::LobbyView {
                lobby,
                owner,
                members: &members,
            },
            now - self.steam_rejoin_started_at,
        ) {
            Ok(false) => self.unified_away = Some(ticket),
            Ok(true) => {
                publish_return(cli.transport_ref(), &ticket, false);
                let slot = self.steam_my_index;
                let bytes = ticket.state.save().encode(&ticket.opening);
                logging::log(&format!("[unified] restored next={} slot={slot} bytes_hash={:016x} phase={:?} gold={:?}",
                    ticket.state.next_seq,state_hash_bytes(&bytes),ticket.state.phase(),
                    ticket.state.meta.profiles.iter().map(|p|p.gold).collect::<Vec<_>>()));
                self.install_unified(
                    Started {
                        timeline: ticket.state,
                        committed: ticket.opening,
                        players: ticket.history.participants,
                        slot,
                    },
                    now,
                );
            }
            Err(e) => self.fail_unified(&format!("无法核实归队快照 {e:?}")),
        }
    }
}
