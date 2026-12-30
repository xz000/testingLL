//! Voluntary leave or restart, followed by Y or a normal join of the same lobby. Only the opening
//! identifies the match. All playable state comes from the verified current host.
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

    fn former_owner(a_start: &Started) -> Away {
        opening_ticket(a_start, 100)
    }

    fn opening_ticket(start: &Started, me: u64) -> Away {
        let old = RejoinSession {
            lobby_id: 900,
            match_key: net_steam::session::MATCH_VALUE.to_owned(),
            my_steam_id: me,
            participants: start.players.clone(),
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
            opening: start.committed.clone(),
            last_request_elapsed: 0.0,
            yielded_from: None,
            buf: vec![0; 256 * 1024],
        }
    }

    #[test]
    fn normal_join_only_selects_a_current_ticket_for_this_lobby_and_account() {
        let (_, _, [a, _, _]) = setup_nodes();
        let mut ticket = former_owner(&a);
        assert_eq!(ticket.history_for_join(900, 100, 11, Some(10)), Some(&ticket.history));
        assert!(ticket.history_for_join(901, 100, 2, None).is_none());
        assert!(ticket.history_for_join(900, 200, 2, None).is_none());
        assert!(ticket.history_for_join(900, 0, 2, None).is_none());
        assert!(ticket.history_for_join(900, 100, 12, Some(10)).is_none());
        assert!(ticket.history_for_join(900, 100, 0, None).is_none());
        ticket.history.ended = true;
        assert!(ticket.history_for_join(900, 100, 2, None).is_none());
        ticket.history.ended = false;
        ticket.history.protocol_version += 1;
        assert!(ticket.history_for_join(900, 100, 2, None).is_none());
    }

    fn restart_file(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("unified-{label}-{}.bin", std::process::id()))
    }

    #[test]
    fn leaving_during_handoff_only_recovers_the_departing_match_ticket() {
        let (_, _, [a, ..]) = setup_nodes();
        let mut away = former_owner(&a);
        away.history.my_steam_id = 200;
        let file = restart_file("leave-handoff");
        checkpoint::store(&file, &away.history, &away.opening).unwrap();
        let load = |me, lobby, opening: &[u8], now| {
            checkpoint::read_departing(&file, me, lobby, opening, now, Some(10)).unwrap()
        };
        let restored = load(200, 900, &away.opening, 11).unwrap();
        assert_eq!(restored.history, away.history);
        assert_eq!(restored.opening, away.opening);
        assert!(load(300, 900, &away.opening, 2).is_none());
        assert!(load(200, 901, &away.opening, 2).is_none());
        assert!(load(200, 900, &away.opening, 12).is_none());
        let mut another = Opening::decode(&away.opening).unwrap();
        another.match_id += 1;
        assert!(load(200, 900, &another.encode(), 2).is_none());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn restart_validates_identity_format_expiry_and_corruption() {
        let (_, _, [a, ..]) = setup_nodes();
        let mut away = former_owner(&a);
        let path = restart_file("validate");
        away.history.room_name = "房间名".into();
        checkpoint::store(&path, &away.history, &away.opening).unwrap();
        let read = |me, now| checkpoint::read(&path, me, now, Some(10)).unwrap();
        assert_eq!(read(100, 11).unwrap().history.room_name, "房间名");
        assert!(read(100, 12).is_none());
        assert!(read(100, 0).is_none());
        assert!(read(200, 2).is_none());
        let mut bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 51 + away.history.room_name.len() + away.opening.len());
        assert_eq!(&bytes[..5], b"CBRJ2");
        assert_eq!(&bytes[bytes.len() - 8 - away.opening.len()..bytes.len() - 8], &away.opening);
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
        // Even a valid ticket/checksum cannot upgrade an old match.
        for other in [current - 1, 115, 118, 10_119] {
            away.history.protocol_version = other;
            checkpoint::store(&path, &away.history, &away.opening).unwrap();
            assert!(read(100, 2).is_none(), "accepted checkpoint v{other}");
        }
        away.history.protocol_version = current;
        away.history.host_id = 777;
        checkpoint::store(&path, &away.history, &away.opening).unwrap();
        assert!(read(100, 2).is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn restart_cannot_promote_self_or_install_a_different_match() {
        let (mut host, [mut cli, _], [a, b, _]) = setup_nodes();
        let path = restart_file("identity");
        let prev = opening_ticket(&b, 200);
        checkpoint::store(&path, &prev.history, &prev.opening).unwrap();
        let mut ticket = checkpoint::read(&path, 200, 1, None).unwrap().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(ticket.prepare(&mut cli, &prev.history, view(200)).is_err());
        let history = ticket.history_for_join(900, 200, 2, None).unwrap().clone();
        assert_eq!(history, prev.history);
        assert_eq!(ticket.prepare(&mut cli, &history, view(100)), Ok(1));
        assert!(ticket.poll(&mut cli, view(100), 0.0).unwrap().is_none());
        let mut wrong = Opening::decode(&a.committed).unwrap();
        wrong.match_id += 1;
        let other = wrong.encode();
        host.poll_with_match_snapshot(&mut ticket.buf, wrong.match_id - 1, || a.timeline.save().encode(&other));
        assert!(ticket.poll(&mut cli, view(100), 0.1).unwrap().is_none());
        assert_eq!(cli.expect_seq(), 0);
    }

    #[test]
    fn return_request_before_successor_finishes_promotion() {
        let (mut a, [mut b, _], [a_start, b_start, _]) = setup_nodes();
        let mut ticket = former_owner(&a_start);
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
                    Some(net::Packet::ReturnRequest { identity: 100, .. })))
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
            assert!(ticket.poll(&mut cli, view(200), i as f64 / 1200.0).unwrap().is_none());
        }
        assert!(ticket.poll(&mut cli, view(300), 1.0).unwrap().is_none());
        assert_eq!(cli.host_peer(), owner);
        assert_eq!(queued(), 0);
        assert_eq!(host.online_ids(200), [200, 300]);
        assert!(ticket.poll(&mut cli, view(200), 1.0).unwrap().is_none());
        assert!(ticket.poll(&mut cli, view(200), 1.01).unwrap().is_none());
        assert_eq!(queued(), 1);
        state.poll_host(&mut host, &ticket.opening, &mut ticket.buf).unwrap();
        let restored = ticket.poll(&mut cli, view(200), 2.1).unwrap().unwrap();
        assert_eq!(queued(), 0); // the paired snapshot takes priority, even if late
        assert!(restored.save() == state.save());
        assert_eq!(host.online_ids(200), [100, 200, 300]);
    }

    #[test]
    fn no_request_burst_after_stall_or_new_request_at_deadline() {
        let (a, _, [a_start, _, _]) = setup_nodes();
        let mut ticket = former_owner(&a_start);
        let old = ticket.history.clone();
        let peer = Peer::Steam { id: 200, conn: None };
        let mut cli = ClientLockstep::new(a.into_transport(), 0, peer);
        ticket.prepare(&mut cli, &old, view(200)).unwrap();
        let mail = cli.transport_ref().mail.clone();
        let initial = mail.borrow()[&peer].len();
        for elapsed in [9.0, 9.0, 9.8, crate::STEAM_REJOIN_TIMEOUT_SECS] {
            assert!(ticket.poll(&mut cli, view(200), elapsed).unwrap().is_none());
        }
        assert_eq!(mail.borrow()[&peer].len(), initial + 1);
    }

    #[test]
    fn former_owner_can_return_to_slot_zero_only_under_the_verified_successor() {
        let (a, [b, _], [a_start, b_start, _]) = setup_nodes();
        let mut ticket = former_owner(&a_start);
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
        assert!(ticket.poll(&mut cli, view(300), 0.1).unwrap().is_none());
        assert_eq!(cli.host_peer(), Peer::Steam { id: 200, conn: None });
        assert_eq!(cli.expect_seq(), 0);
        let restored = ticket.poll(&mut cli, view(200), 0.2).unwrap().unwrap();
        assert!(restored.save() == state.save());
        assert_eq!(host.participant_ids(200), [100, 200, 300]);
        assert_eq!(host.online_ids(200), [100, 200, 300]);
    }

    #[test]
    fn sole_successor_drains_shop_frames_and_restores_both_absent_slots_in_battle() {
        use game_core::skill::{CastKey, SkillId::S008};

        let (mut old, [mut buyer, successor], [a, b, c]) = setup_nodes();
        let mut former = former_owner(&a);
        let mut guest = opening_ticket(&b, 200);
        let mut previous = a.timeline;
        let mut bought = b.timeline;
        let mut state = c.timeline;
        let mut buf = vec![0; 256 * 1024];
        // The future owner has not applied any of the four queued frames yet.
        for command in [ShopCommand::BuyItem(Boots1), ShopCommand::Learn(S008)] {
            send(None, Some(&mut buyer), Action::Shop { round: 1, command }).unwrap();
            previous.poll_host(&mut old, &former.opening, &mut buf).unwrap();
            let (seq, frame) = old.try_emit().unwrap();
            previous.apply_host_frame(&mut old, seq, &frame).unwrap();
            let received = buyer.step_frame(&mut buf).unwrap().unwrap();
            bought.apply_frame(seq, &received).unwrap();
        }
        let paid = bought.meta.profiles[1].gold;
        buyer.send_leave(200).unwrap();
        previous.poll_host(&mut old, &former.opening, &mut buf).unwrap();
        assert_eq!(old.online_ids(100), [100, 300]);
        for _ in 0..2 {
            let (seq, frame) = old.try_emit().unwrap();
            previous.apply_host_frame(&mut old, seq, &frame).unwrap();
        }
        old.broadcast_leave(100);
        let mut host = recovery::loss::promote(
            successor, &mut state, &former.opening,
            recovery::LobbyView { owner: 300, members: &[300], lobby: 900 }, &mut buf,
        ).unwrap();
        assert_eq!(host.next_seq(), 5);
        assert!(state.save() == previous.save());
        assert_eq!(host.participant_ids(300), [100, 200, 300]);
        assert_eq!(host.online_ids(300), [300]);
        while state.next_seq <= state.battle_seq {
            let (seq, frame) = host.try_emit().unwrap();
            state.apply_host_frame(&mut host, seq, &frame).unwrap();
        }

        let owner = Peer::Steam { id: 300, conn: None };
        let mut guest_cli = ClientLockstep::new(buyer.into_transport(), 1, owner);
        let mut former_cli = ClientLockstep::new(old.into_transport(), 0, owner);
        for (slot, cli, ticket) in [(1, &mut guest_cli, &mut guest), (0, &mut former_cli, &mut former)] {
            let room = || recovery::LobbyView {
                owner: 300, members: if slot == 1 { &[200, 300] } else { &[100, 200, 300] }, lobby: 900,
            };
            let history = ticket.history.clone();
            assert_eq!(ticket.prepare(cli, &history, room()), Ok(slot));
            state.poll_host(&mut host, &ticket.opening, &mut buf).unwrap();
            let restored = ticket.poll(cli, room(), 0.1).unwrap().unwrap();
            assert!(restored.save() == state.save());
            if slot == 1 {
                assert_eq!(host.online_ids(300), [200, 300]);
            }
        }
        assert_eq!(host.online_ids(300), [100, 200, 300]);
        assert_eq!(state.meta.profiles[1].gold, paid);
        assert_eq!(state.meta.profiles[1].bound_skill(CastKey::E), Some(S008));
        assert_eq!(state.world.players[1].items, [Boots1]);
    }

    #[test]
    fn battle_return_restores_paid_loadout_and_rejects_a_late_shop_order_beside_the_first_cast() {
        use game_core::{fix::Vec2, skill::{CastKey, SkillId::S008}, world::ProjectileKind};

        let (mut host, [mut client, _], [a, b, _]) = setup_nodes();
        let (mut run, mut world, mut meta, _, _) = Running::from_start(a);
        // The last local save can predate a purchase acknowledged by the host.
        let mut ticket = opening_ticket(&b, 200);
        let shop = |command| Action::Shop { round: 1, command };
        for order in [ShopCommand::BuyItem(Boots1), ShopCommand::Learn(S008)] {
            send(None, Some(&mut client), shop(order)).unwrap();
            run.serve(&mut host, &world, &meta);
            let (seq, frame) = host.try_emit().unwrap();
            run.apply(&mut world, &mut meta, 0, seq, &frame).unwrap();
            assert_eq!(client.step_frame(&mut ticket.buf).unwrap(), Some(frame));
        }
        let paid = meta.profiles[1].gold;
        assert!(b.timeline.meta.profiles[1].items.is_empty());
        client.send_leave(200).unwrap();
        run.serve(&mut host, &world, &meta);
        assert!(!host.online_ids(100).contains(&200));
        while host.next_seq() < run.clock.battle_seq + 1 {
            let (seq, frame) = host.try_emit().unwrap();
            run.apply(&mut world, &mut meta, 0, seq, &frame).unwrap();
            host.set_unified_input_phase(run.clock.input_phase(&meta));
        }
        let peer = client.host_peer();
        let mut client = ClientLockstep::new(client.into_transport(), 1, peer);
        let history = ticket.history.clone();
        assert_eq!(ticket.prepare(&mut client, &history, view(100)), Ok(1));
        run.serve(&mut host, &world, &meta);
        let mut state = ticket.poll(&mut client, view(100), 0.1).unwrap().unwrap();
        assert_eq!(state.input_phase(), InputPhase::Battle(1));
        assert_eq!(state.meta.profiles[1].bound_skill(CastKey::E), Some(S008));
        assert_eq!(state.world.players[1].items, [Boots1]);
        assert_eq!(state.world.players[1].item_fx.speed_add, 20.0);

        // One receive poll sees both. Only the battle input belongs to this phase.
        let upgrade = ShopCommand::Upgrade { skill: S008, from_level: 1 };
        send(None, Some(&mut client), shop(upgrade)).unwrap();
        let cast = Action::Battle {
            round: 1,
            input: crate::PlayerInput {
                cast: Some((S008, Some(Vec2::ZERO))),
                ..Default::default()
            },
        };
        send(None, Some(&mut client), cast).unwrap();
        run.serve(&mut host, &world, &meta);
        let (seq, frame) = host.try_emit().unwrap();
        run.apply(&mut world, &mut meta, 0, seq, &frame).unwrap();
        let received = client.step_frame(&mut ticket.buf).unwrap().unwrap();
        state.apply_frame(seq, &received).unwrap();
        assert_eq!(state.meta.profiles[1].gold, paid);
        assert_eq!(state.meta.profiles[1].skill_level(S008), 1);
        assert_eq!(state.world.projectiles.iter().filter(|p| {
            p.owner == 1 && p.alive && matches!(p.kind, ProjectileKind::DelayedBlast { .. })
        }).count(), 1);
        assert!(state.save() == run.clock.capture(&world, &meta));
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
            let mut ticket = Away {
                history: history.clone(),
                opening: r.opening,
                last_request_elapsed: 0.0,
                yielded_from: None,
                buf: r.buf,
            };
            if restart {
                let path = restart_file("shop");
                checkpoint::store(&path, &history, &ticket.opening).unwrap();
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
            assert_eq!(c.expect_seq(), 0);
            // Even if the host is unchanged, a fast restart may hit its reply cooldown.
            let peer = c.host_peer();
            let mail = c.transport_ref().mail.clone();
            let before = mail.borrow()[&peer].len();
            assert!(ticket.poll(&mut c, view(100), 1.5).unwrap().is_none());
            assert_eq!(mail.borrow()[&peer].len(), before + 1);
            h.serve(&mut host, &hw, &hm);
            assert!(host.online_ids(100).contains(&200));
            assert!(ticket.poll(&mut c, view(300), 1.6).unwrap().is_none());
            assert_eq!(c.host_peer(), peer);
            assert_eq!(c.expect_seq(), 0);
            let mut restored = ticket.poll(&mut c, view(100), 1.7).unwrap().unwrap();
            assert_eq!(c.expect_seq(), resume);
            assert_eq!(restored.meta.profiles[1].gold, paid);
            assert!(restored.save() == h.clock.capture(&hw, &hm));
            let (seq, frame) = host.try_emit().unwrap();
            assert_eq!(seq, resume);
            h.apply(&mut hw, &mut hm, 0, seq, &frame).unwrap();
            let actual = c.step_frame(&mut ticket.buf).unwrap().unwrap();
            restored.apply_frame(seq, &actual).unwrap();
            assert!(restored.save() == h.clock.capture(&hw, &hm));
        }
    }

    #[test]
    fn restarted_owner_accepts_the_surviving_cutoff_in_the_same_round() {
        use crate::{Fix64, Vec2};

        for (delivered, purchase, resume) in [
            (true, true, 500), (false, false, 500), (false, true, 500), (false, true, 299),
        ] {
            let (mut old, [mut survivor, _], [a, b, _]) = setup_nodes();
            let prev = former_owner(&a);
            let mut before_loss = a.timeline;
            let mut next = b.timeline;
            let mut buf = vec![0; 256 * 1024];
            while old.next_seq() < 299 {
                let (seq, frame) = old.try_emit().unwrap();
                before_loss.apply_host_frame(&mut old, seq, &frame).unwrap();
                let rx = survivor.step_frame(&mut buf).unwrap().unwrap();
                next.apply_frame(seq, &rx).unwrap();
            }
            let path = restart_file("host-cutoff");
            checkpoint::store(&path, &prev.history, &prev.opening).unwrap();
            let ticket_before = std::fs::read(&path).unwrap();
            if purchase {
                let command = ShopCommand::BuyItem(Boots1);
                send(Some(&mut old), None, Action::Shop { round: 1, command }).unwrap();
            }
            let (seq, frame) = old.try_emit().unwrap();
            assert_eq!(seq, 299);
            before_loss.apply_host_frame(&mut old, seq, &frame).unwrap();
            assert_eq!(before_loss.input_phase(), InputPhase::Frozen);
            assert_eq!(before_loss.meta.profiles[0].items.contains(&Boots1), purchase);
            checkpoint::store(&path, &prev.history, &prev.opening).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), ticket_before);
            drop(prev);
            drop(before_loss);
            let wire = old.into_transport();
            if !delivered {
                let me = survivor.transport_ref().peer;
                let mut mail = wire.mail.borrow_mut();
                let queue = mail.get_mut(&me).unwrap();
                let (sender, packet) = queue.pop_front().unwrap();
                assert_eq!(sender, wire.peer);
                assert!(matches!(net::Packet::decode(&packet), Some(net::Packet::Frame { seq: 299, .. })));
                assert!(queue.is_empty());
            }
            let mut ticket = checkpoint::read(&path, 100, 2, None).unwrap().unwrap();
            std::fs::remove_file(path).unwrap();
            let mut host = recovery::loss::promote(survivor, &mut next, &ticket.opening,
                recovery::LobbyView { lobby: 900, owner: 200, members: &[200] }, &mut buf).unwrap();
            assert_eq!(next.next_seq, if delivered { 300 } else { 299 });
            while host.next_seq() < resume {
                let (seq, frame) = host.try_emit().unwrap();
                next.apply_host_frame(&mut host, seq, &frame).unwrap();
            }
            let owner = Peer::Steam { id: 200, conn: None };
            let mut client = ClientLockstep::new(wire, 0, owner);
            let room = || recovery::LobbyView { lobby: 900, owner: 200, members: &[100, 200] };
            let history = ticket.history.clone();
            assert_eq!(ticket.prepare(&mut client, &history, room()), Ok(0));
            next.poll_host(&mut host, &ticket.opening, &mut buf).unwrap();
            let restored = ticket.poll(&mut client, room(), 0.1).unwrap().unwrap();
            assert_eq!(client.expect_seq(), resume);
            assert!(restored.save() == next.save());
            assert_eq!(restored.meta.profiles[0].items.contains(&Boots1), purchase && delivered);
            if delivered || !purchase || resume != 500 { continue; }
            assert_eq!(restored.input_phase(), InputPhase::Battle(1));
            assert!(restored.world.players[0].items.is_empty());
            // A further manual return during the next shop still works.
            next.world.ice.clear();
            next.world.obstacles.clear();
            let r = next.world.arena_radius + Fix64::from_num(1);
            for (p, x) in next.world.players.iter_mut().zip([r, -r]) {
                p.pos = Vec2::new(x, Fix64::ZERO);
                p.hp = Fix64::from_num(0.1);
            }
            while next.input_phase() == InputPhase::Battle(1) {
                assert!(host.next_seq() < 600);
                next.poll_host(&mut host, &ticket.opening, &mut buf).unwrap();
                let (seq, frame) = host.try_emit().unwrap();
                next.apply_host_frame(&mut host, seq, &frame).unwrap();
            }
            assert_eq!(next.input_phase(), InputPhase::Shop(2));
            let mut client = ClientLockstep::new(client.into_transport(), 0, owner);
            assert_eq!(ticket.prepare(&mut client, &history, room()), Ok(0));
            // A fast second attempt can still be inside the host's existing
            // response cooldown. Drive both loops through the normal request.
            let mut again = None;
            for tick in 0..=65 {
                next.poll_host(&mut host, &ticket.opening, &mut buf).unwrap();
                again = ticket.poll(&mut client, room(), f64::from(tick) / 60.0).unwrap();
                if again.is_some() {
                    break;
                }
                let (seq, frame) = host.try_emit().unwrap();
                next.apply_host_frame(&mut host, seq, &frame).unwrap();
            }
            assert_eq!(client.expect_seq(), next.next_seq);
            assert!(again.unwrap().save() == next.save());
        }
    }

    #[test]
    fn returning_client_can_follow_verified_successor_before_installing_any_world() {
        for cached in [false, true] {
            let (mut a, [b, mut c], [old, mut next, guest]) = setup_nodes();
            let mut ticket = opening_ticket(&guest, 300);
            let history = ticket.history.clone();
            let mut buf = vec![0; 256 * 1024];
            let peer = |id| Peer::Steam { id, conn: None };
            let mail = c.transport_ref().mail.clone();
            let request = |owner| mail.borrow().get(&peer(owner)).and_then(|queue| {
                queue.iter().find_map(|(_, bytes)| match net::Packet::decode(bytes) {
                    Some(net::Packet::ReturnRequest { identity: 300, match_id: 1, request_id }) => Some(request_id),
                    _ => None,
                })
            });
            let after = || recovery::LobbyView { lobby: 900, owner: 200, members: &[200, 300] };
            ticket.prepare(&mut c, &history, view(100)).unwrap();
            let first = request(100).unwrap();
            old.timeline.poll_host(&mut a, &old.committed, &mut buf).unwrap();
            if cached {
                assert!(c.pump_learning(&mut buf).unwrap());
            }
            // A answered, but C has not committed anything. B takes over
            // at the same seq, so even a valid snapshot from A must not win.
            a.broadcast_leave(100);
            let mut host = recovery::loss::promote(
                b, &mut next.timeline, &next.committed, after(), &mut buf,
            ).unwrap();
            assert!(ticket.poll(&mut c, after(), 2.0).unwrap().is_none());
            assert_eq!(c.host_peer(), peer(200));
            assert_eq!(c.expect_seq(), 0);
            let second = request(200).unwrap();
            assert_ne!(first, second);
            assert!(ticket.poll(&mut c, after(), 2.1).unwrap().is_none());
            assert_eq!(c.expect_seq(), 0);
            assert_eq!(ticket.last_request_elapsed, 2.0);
            next.timeline.poll_host(&mut host, &next.committed, &mut buf).unwrap();
            let (seq, frame) = host.try_emit().unwrap();
            next.timeline.apply_host_frame(&mut host, seq, &frame).unwrap();
            let mut restored = ticket.poll(&mut c, after(), 2.2).unwrap().unwrap();
            assert_eq!(c.expect_seq(), seq);
            assert_eq!(c.take_host_left(), None);
            let received = c.step_frame(&mut buf).unwrap().unwrap();
            restored.apply_frame(seq, &received).unwrap();
            assert!(restored.save() == next.timeline.save());
            assert_eq!(c.expect_seq(), seq + 1);
        }
    }

    #[test]
    fn pending_owner_yields_once_but_still_requires_steam_confirmation_and_a_fresh_reply() {
        let (mut a, [_, mut c], [old, _, guest]) = setup_nodes();
        let mut ticket = opening_ticket(&guest, 300);
        let history = ticket.history.clone();
        ticket.prepare(&mut c, &history, view(100)).unwrap();
        old.timeline.poll_host(&mut a, &old.committed, &mut ticket.buf).unwrap();
        assert!(c.pump_learning(&mut ticket.buf).unwrap());
        let mut offers = vec![];
        for members in [&[100, 200, 300][..], &[300, 999, 200], &[300, 200]] {
            ticket.yield_lobby(&c, 900, 300, members, |target| {
                offers.push(target);
                true
            }).unwrap();
            assert_eq!(offers.len(), usize::from(!members.contains(&100)));
            assert_eq!(c.host_peer(), Peer::Steam { id: 100, conn: None });
        }
        assert_eq!(offers, [200]);
        assert!(ticket.poll(&mut c, view(100), 1.0).unwrap().is_none());
        let confirmed = recovery::LobbyView { lobby: 900, owner: 200, members: &[200, 300] };
        assert!(ticket.poll(&mut c, confirmed, 2.0).unwrap().is_none());
        assert_eq!(c.host_peer(), Peer::Steam { id: 200, conn: None });
        assert_eq!(c.expect_seq(), 0);
        assert_eq!(ticket.history, history);
    }

    #[test]
    fn pending_owner_cannot_delegate_to_a_guest_or_claim_a_failed_transfer() {
        let (_, [b, mut c], [_, _, guest]) = setup_nodes();
        let mut ticket = opening_ticket(&guest, 300);
        let history = ticket.history.clone();
        ticket.prepare(&mut c, &history, view(100)).unwrap();
        for (peer, room, owner, members) in [
            (&c, 901, 300, &[200, 300][..]),
            (&c, 900, 300, &[300, 999]),
            (&b, 900, 300, &[200, 300]),
            (&c, 900, 200, &[200, 300]),
            (&c, 900, 300, &[200]),
        ] {
            assert!(matches!(
                ticket.yield_lobby(peer, room, owner, members, |_| panic!("invalid handoff")),
                Err(FrameError::InvalidRecovery)
            ));
        }
        assert!(matches!(
            ticket.yield_lobby(&c, 900, 300, &[200, 300], |_| false),
            Err(FrameError::Transport)
        ));
        assert_eq!(ticket.yielded_from, None);
        assert_eq!(c.host_peer(), Peer::Steam { id: 100, conn: None });
    }

    #[test]
    fn ambiguous_owner_or_expired_wait_cannot_retarget_or_apply_a_queued_reply() {
        let (mut a, [_, mut c], [old, _, guest]) = setup_nodes();
        let mut ticket = opening_ticket(&guest, 300);
        let history = ticket.history.clone();
        let original = c.host_peer();
        ticket.prepare(&mut c, &history, view(100)).unwrap();
        old.timeline.poll_host(&mut a, &old.committed, &mut ticket.buf).unwrap();
        let mail = c.transport_ref().mail.clone();
        let initial = mail.borrow().clone();
        let remaining = &[200, 300];
        let observed = |owner, members| recovery::LobbyView { lobby: 900, owner, members };
        for (room, elapsed) in [
            (observed(0, remaining), 1.0),
            (observed(200, &[300]), 2.0),
            (view(200), 3.0),
            (observed(200, remaining), crate::STEAM_REJOIN_TIMEOUT_SECS),
        ] {
            assert!(ticket.poll(&mut c, room, elapsed).unwrap().is_none());
        }
        for room in [
            observed(200, &[200]),
            observed(300, remaining),
            observed(999, &[300, 999]),
            recovery::LobbyView { lobby: 901, owner: 200, members: remaining },
        ] {
            assert!(matches!(ticket.poll(&mut c, room, 4.0), Err(FrameError::InvalidRecovery)));
        }
        assert_eq!(c.host_peer(), original);
        assert_eq!(c.expect_seq(), 0);
        assert_eq!(*mail.borrow(), initial);
        assert_eq!(ticket.history, history);
    }

    #[test]
    fn simultaneous_returns_keep_private_replies_and_first_new_orders_in_their_slots() {
        use game_core::skill::SkillId::S008;
        for reverse in [false, true] {
            let (mut host, [mut b, mut c], [a, bs, cs]) = setup_nodes();
            let (mut run, mut world, mut meta, _, _) = Running::from_start(a);
            let mut tb = opening_ticket(&bs, 200);
            let mut tc = opening_ticket(&cs, 300);
            let shop = |command| Action::Shop { round: 1, command };
            send(None, Some(&mut b), shop(ShopCommand::BuyItem(Boots1))).unwrap();
            send(None, Some(&mut c), shop(ShopCommand::Learn(S008))).unwrap();
            run.serve(&mut host, &world, &meta);
            let (seq, frame) = host.try_emit().unwrap();
            run.apply(&mut world, &mut meta, 0, seq, &frame).unwrap();
            b.send_leave(200).unwrap();
            c.send_leave(300).unwrap();
            run.serve(&mut host, &world, &meta);
            assert_eq!(host.online_ids(100), [100]);
            let peer = |id| Peer::Steam { id, conn: None };
            // Both clients restart from slot zero, leaving stale frames in transit.
            let mut b = ClientLockstep::new(b.into_transport(), 0, peer(100));
            let mut c = ClientLockstep::new(c.into_transport(), 0, peer(100));
            let mut requests = [(&mut b, &mut tb, 1), (&mut c, &mut tc, 2)];
            if reverse { requests.reverse(); }
            for (cli, ticket, slot) in requests {
                let history = ticket.history.clone();
                assert_eq!(ticket.prepare(cli, &history, view(100)), Ok(slot));
            }
            // One host drain, one baseline, two distinct targets. Deliberately
            // put the other seat's authentic reply ahead of the correct one.
            run.serve(&mut host, &world, &meta);
            assert_eq!(host.online_ids(100), [100, 200, 300]);
            let mail = b.transport_ref().mail.clone();
            for (id, other, slot) in [(200, 300, 2), (300, 200, 1)] {
                let wrong = mail.borrow()[&peer(other)].iter().find(|(_, bytes)| {
                    matches!(net::Packet::decode(bytes), Some(net::Packet::ReturnState {
                        your_index, .. }) if your_index == slot)
                }).unwrap().clone();
                mail.borrow_mut().get_mut(&peer(id)).unwrap().push_front(wrong);
            }
            let before = run.clock.capture(&world, &meta);
            let mut replies = [(&mut b, &mut tb), (&mut c, &mut tc)];
            if !reverse { replies.reverse(); }
            for (cli, ticket) in replies {
                let installed = ticket.poll(cli, view(100), 0.1).unwrap().unwrap();
                assert!(installed.save() == before);
                assert_eq!(cli.expect_seq(), seq + 1);
                assert!(ticket.poll(cli, view(100), 0.2).unwrap().is_none());
            }
            assert_eq!(meta.profiles[1].items, [Boots1]);
            assert!(!meta.profiles[1].key_slots.contains(&Some(S008)));
            assert!(meta.profiles[2].items.is_empty());
            assert!(meta.profiles[2].key_slots.contains(&Some(S008)));
            send(None, Some(&mut b), shop(ShopCommand::Learn(S008))).unwrap();
            run.serve(&mut host, &world, &meta);
            let (next, data) = host.try_emit().unwrap();
            run.apply(&mut world, &mut meta, 0, next, &data).unwrap();
            assert_eq!(next, seq + 1);
            assert!(meta.profiles[1].key_slots.contains(&Some(S008)));
            assert!(meta.profiles[2].items.is_empty());
            for cli in [&mut b, &mut c] {
                assert_eq!(cli.step_frame(&mut run.buf).unwrap().as_ref(), Some(&data));
                assert_eq!(cli.expect_seq(), next + 1);
            }
        }
    }

    #[test]
    fn consecutive_returns_do_not_resurrect_a_queued_purchase_or_charge_twice() {
        use game_core::skill::SkillId::S008;
        let (mut host, [_, mut cli], [mut a, _, guest]) = setup_nodes();
        let mut ticket = opening_ticket(&guest, 300);
        let history = ticket.history.clone();
        let mut buf = vec![0; 256 * 1024];
        let shop = |command| Action::Shop { round: 1, command };
        send(None, Some(&mut cli), shop(ShopCommand::BuyItem(Boots1))).unwrap();
        a.timeline.poll_host(&mut host, &a.committed, &mut buf).unwrap();
        let (seq, data) = host.try_emit().unwrap();
        a.timeline.apply_host_frame(&mut host, seq, &data).unwrap();
        let paid = a.timeline.meta.profiles[2].clone();
        assert!(!paid.key_slots.contains(&Some(S008)));
        for attempt in 0..3 {
            // The order arrives before Leave in the same host poll, but it
            // never made it into a frame. It must not survive the empty seat.
            send(None, Some(&mut cli), shop(ShopCommand::Learn(S008))).unwrap();
            cli.send_leave(300).unwrap();
            a.timeline.poll_host(&mut host, &a.committed, &mut buf).unwrap();
            assert!(!host.online_ids(100).contains(&300));
            cli = ClientLockstep::new(cli.into_transport(), 0, Peer::Steam { id: 100, conn: None });
            assert_eq!(ticket.prepare(&mut cli, &history, view(100)), Ok(2));
            let mut restored = None;
            for tick in 0..=65 {
                a.timeline.poll_host(&mut host, &a.committed, &mut buf).unwrap();
                restored = ticket.poll(&mut cli, view(100), f64::from(tick) / 60.0).unwrap();
                if restored.is_some() { break; }
                let (seq, data) = host.try_emit().unwrap();
                a.timeline.apply_host_frame(&mut host, seq, &data).unwrap();
            }
            let mut restored = restored.expect("expected a fresh reply within one cooldown");
            assert_eq!(ticket.last_request_elapsed, if attempt == 0 { 0.0 } else { 1.0 });
            assert!(host.online_ids(100).contains(&300));
            let (seq, data) = host.try_emit().unwrap();
            a.timeline.apply_host_frame(&mut host, seq, &data).unwrap();
            let rx = cli.step_frame(&mut buf).unwrap().unwrap();
            restored.apply_frame(seq, &rx).unwrap();
            assert_eq!(restored.meta.profiles[2].items, [Boots1]);
            // Unlearned skills also start at level 1. Compare ownership,
            // bindings, money and the rest of the committed profile.
            assert!(restored.meta.profiles[2] == paid);
            assert!(restored.save() == a.timeline.save());
        }
    }

    #[test]
    fn two_attempts_at_the_same_frame_cannot_share_a_reply() {
        let (mut host, [mut client, _], [a, b, _]) = setup_nodes();
        let mut ticket = opening_ticket(&b, 200);
        let history = ticket.history.clone();
        let mut buf = [0; 4096];
        for _ in 0..2 {
            ticket.prepare(&mut client, &history, view(100)).unwrap();
            a.timeline.poll_host(&mut host, &ticket.opening, &mut buf).unwrap();
        }
        // Only the first request received a reply. The second one hit the
        // existing host cooldown, with exactly the same owner, match and seq.
        assert!(ticket.poll(&mut client, view(100), 0.1).unwrap().is_none());
        assert_eq!(client.expect_seq(), 0);
        for _ in 0..60 { host.poll(&mut buf); }
        assert!(ticket.poll(&mut client, view(100), 1.1).unwrap().is_none());
        a.timeline.poll_host(&mut host, &ticket.opening, &mut buf).unwrap();
        let restored = ticket.poll(&mut client, view(100), 1.2).unwrap().unwrap();
        assert!(a.timeline.save() == restored.save());
        assert_eq!(client.expect_seq(), 1);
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
        host.poll_with_match_snapshot(&mut self.buf, self.checks.match_id, || {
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
    last_request_elapsed: f64,
    // Only this handshake. Never persist or re-use a lobby transfer on Y.
    yielded_from: Option<u64>,
    buf: Vec<u8>,
}

impl Away {
    /// Select a handshake, never a slot or an authoritative state. prepare/poll
    /// still check the live owner, participants, opening and returned snapshot.
    pub(crate) fn history_for_join(
        &self,
        lobby: u64,
        me: u64,
        now: u64,
        max_age: Option<u64>,
    ) -> Option<&RejoinSession> {
        let h = &self.history;
        (lobby != 0
            && lobby == h.lobby_id
            && me != 0
            && me == h.my_steam_id
            && h.is_candidate(now, max_age, net_steam::session::MATCH_VALUE))
        .then_some(h)
    }

    fn prepare<T: Transport>(
        &mut self,
        cli: &mut ClientLockstep<T>,
        history: &RejoinSession,
        view: recovery::LobbyView<'_>,
    ) -> Result<u8, FrameError> {
        if history != &self.history
            || !matches!(cli.host_peer(), net::Peer::Steam{id,conn:None} if id==view.owner)
        {
            return Err(FrameError::InvalidRecovery);
        }
        self.yielded_from = None;
        self.request_from_owner(cli, view, 0.0)
    }

    // A returning client has no installed timeline. Steam may still give it
    // the lobby. Yield once to the sole remaining original participant, then
    // wait for Steam to confirm the owner before requesting any new state.
    fn yield_lobby<T: Transport>(
        &mut self,
        cli: &ClientLockstep<T>,
        lobby: u64,
        owner: u64,
        members: &[u64],
        transfer: impl FnOnce(u64) -> bool,
    ) -> Result<(), FrameError> {
        let h = &self.history;
        let net::Peer::Steam { id: prior, conn: None } = cli.host_peer() else {
            return Err(FrameError::InvalidRecovery);
        };
        if owner == 0 || owner != h.my_steam_id || lobby != h.lobby_id
            || cli.transport_ref().local() != (net::Peer::Steam { id: owner, conn: None })
            || !members.contains(&owner) || prior == owner || !h.participants.contains(&prior)
        {
            return Err(FrameError::InvalidRecovery);
        }
        if self.yielded_from.is_some() || members.contains(&prior) {
            return Ok(());
        }
        let mut others = h.participants.iter().copied()
            .filter(|&id| id != owner && members.contains(&id));
        let target = others.next().ok_or(FrameError::InvalidRecovery)?;
        if others.next().is_some() {
            // No evidence which of several members is still playing. Leave
            // normally rather than elect one from a saved list of slots.
            return Err(FrameError::InvalidRecovery);
        }
        let ok = transfer(target);
        logging::log(&format!(
            "[unified] pending return lobby transfer prior={prior} target={target} ok={ok}"
        ));
        if !ok {
            return Err(FrameError::Transport);
        }
        self.yielded_from = Some(prior);
        Ok(())
    }

    fn request_from_owner<T: Transport>(
        &mut self,
        cli: &mut ClientLockstep<T>,
        view: recovery::LobbyView<'_>,
        elapsed: f64,
    ) -> Result<u8, FrameError> {
        let history = &self.history;
        let record = Opening::decode(&self.opening).ok_or(FrameError::InvalidSetup)?;
        let me = history.my_steam_id;
        if record.lobby != history.lobby_id
            || record.players != history.participants
            || !record.players.contains(&history.host_id)
            || !matches!(cli.transport_ref().local(), net::Peer::Steam{id,conn:None} if id==me)
            || history.recovery_host(view.owner, view.members) != Some(view.owner)
        {
            return Err(FrameError::InvalidRecovery);
        }
        // The saved host can be us, or a player who left in our absence.
        // Pin the *current* Steam owner via the installed lockstep peer.
        recovery::check_view(&view, history.lobby_id, view.owner, me)?;
        let slot = record.players.iter().position(|&id| id == me).ok_or(FrameError::InvalidSlot)? as u8;
        let request_id = getrandom::u64().map_err(|_| FrameError::Transport)?;
        self.buf.resize(256 * 1024, 0);
        // Clear the old host's inbox (including any uncommitted ReturnState)
        // only after verifying the new owner and the original seat.
        cli.retarget_host(net::Peer::Steam { id: view.owner, conn: None });
        cli.begin_return(slot, me, record.match_id, request_id).map_err(|_| FrameError::Transport)?;
        logging::log(&format!(
            "[unified] return requested match={} owner={} slot={slot} request={request_id:016x}",
            record.match_id, view.owner
        ));
        self.last_request_elapsed = elapsed;
        Ok(slot)
    }

    fn poll<T: Transport>(
        &mut self,
        cli: &mut ClientLockstep<T>,
        view: recovery::LobbyView<'_>,
        elapsed: f64,
    ) -> Result<Option<Timeline>, FrameError> {
        let net::Peer::Steam {
            id: owner,
            conn: None,
        } = cli.host_peer()
        else {
            return Err(FrameError::InvalidRecovery);
        };
        let me = self.history.my_steam_id;
        if view.lobby != self.history.lobby_id || !view.members.contains(&me)
            || view.owner == me || !matches!(cli.transport_ref().local(), net::Peer::Steam{id,conn:None} if id == me)
        {
            return Err(FrameError::InvalidRecovery);
        }
        if elapsed >= crate::STEAM_REJOIN_TIMEOUT_SECS
            || view.owner == 0 || !view.members.contains(&view.owner)
            || self.yielded_from == Some(view.owner)
        {
            return Ok(None);
        }
        if view.owner != owner {
            // Steam can publish a new owner before the old member leaves.
            // No World is installed yet. Do not elect a host or accept either
            // stream during that overlap. The first Y still sets the deadline.
            if view.members.contains(&owner) {
                return Ok(None);
            }
            let next = view.owner;
            self.request_from_owner(cli, view, elapsed)?;
            logging::log(&format!(
                "[unified] return retarget previous={owner} owner={next} elapsed={elapsed:.3}"
            ));
            return Ok(None);
        }
        if let Some(state) = cli.recv_return_with(&mut self.buf, |bytes, seq| {
            recovery::from_return(&self.opening, bytes, seq)
        }).map_err(|_| FrameError::Transport)? {
            return Ok(Some(state));
        }
        // The owner may still be promoting or rate-limiting a previous return.
        // Reuse the same request ID within this attempt and its original deadline.
        if elapsed >= self.last_request_elapsed + 1.0 {
            self.last_request_elapsed = elapsed;
            cli.repeat_return()
                .map_err(|_| FrameError::Transport)?;
            logging::log(&format!(
                "[unified] rejoin snapshot requested again owner={owner} elapsed={elapsed:.3}"
            ));
        }
        Ok(None)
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
        let run = self.unified.as_ref()?;
        if self.steam_migrating {
            let me = self.steam_my_id;
            let lobby = self.steam_lobby_id?;
            let ticket = match checkpoint::read_departing(
                &checkpoint::path(me),
                me,
                lobby,
                &run.opening,
                crate::unix_now(),
                self.local_settings.rejoin_window.secs(),
            ) {
                Ok(ticket) => ticket,
                Err(e) => {
                    logging::log(&format!("[unified] handoff checkpoint read failed: {e}"));
                    return None;
                }
            };
            logging::log(&format!(
                "[unified] left during handoff lobby={lobby} ticket={}",
                ticket.is_some()
            ));
            return ticket;
        }
        let history = self.unified_return_history()?;
        logging::log(&format!(
            "[unified] left next={} slot={}",
            run.clock.next_seq, self.steam_my_index
        ));
        Some(Away {
            history,
            opening: run.opening.clone(),
            last_request_elapsed: 0.0,
            yielded_from: None,
            buf: Vec::new(),
        })
    }

    pub(crate) fn forget_unified_return(&mut self, lobby: u64) {
        if let Some(a) = self.unified_away.as_ref().filter(|a| a.history.lobby_id == lobby) {
            checkpoint::discard(a.history.my_steam_id);
            self.unified_away = None;
        }
    }

    fn cancel_unified_return(&mut self, error: FrameError) {
        // A failed handshake did not finish the match. Leave the Lobby and
        // retain the ticket so a later manual Y can resolve the owner again.
        logging::log(&format!("[unified] return cancelled before install: {error:?}"));
        self.reset_to_main_menu(true);
        self.menu_hint = crate::i18n::t("归队未完成，可稍后重试").to_owned();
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
            Err(e) => self.cancel_unified_return(e),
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
        let (Some(lobby), Some(ticket), Some(cli)) = (
            self.steam_lobby_id,
            self.unified_away.as_mut(),
            self.steam_cli_ls.as_mut(),
        ) else {
            self.fail_unified("归队会话中断");
            return;
        };
        let members = lobby_member_ids(cli.transport_ref(), lobby);
        let owner = lobby_owner(cli.transport_ref(), lobby);
        if owner == ticket.history.my_steam_id {
            let t = cli.transport_ref();
            if t.servers_online() {
                if let Err(e) = ticket.yield_lobby(cli, lobby, owner, &members, |target| {
                    t.set_lobby_owner(lobby, target)
                }) {
                    self.cancel_unified_return(e);
                }
            }
            return;
        }
        match ticket.poll(
            cli,
            recovery::LobbyView {
                lobby,
                owner,
                members: &members,
            },
            now - self.steam_rejoin_started_at,
        ) {
            Ok(None) => {}
            Ok(Some(state)) => {
                publish_return(cli.transport_ref(), ticket, false);
                let slot = self.steam_my_index;
                let bytes = state.save().encode(&ticket.opening);
                logging::log(&format!("[unified] restored next={} slot={slot} bytes_hash={:016x} phase={:?} gold={:?}",
                    state.next_seq,state_hash_bytes(&bytes),state.phase(),
                    state.meta.profiles.iter().map(|p|p.gold).collect::<Vec<_>>()));
                let start = Started {
                    timeline: state,
                    committed: std::mem::take(&mut ticket.opening),
                    players: std::mem::take(&mut ticket.history.participants),
                    slot,
                };
                self.install_unified(start, now);
            }
            Err(e) => self.cancel_unified_return(e),
        }
    }
}
