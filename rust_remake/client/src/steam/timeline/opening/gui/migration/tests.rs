use super::super::tests::setup_nodes;
use super::*;
use crate::steam::timeline::opening::recovery::prepare_rejoin;
use game_core::item::ItemId::Boots1;

fn view(owner: u64, members: &'static [u64]) -> LobbyView<'static> {
    LobbyView {
        lobby: 900,
        owner,
        members,
    }
}

fn start(node: Started, left: bool) -> (Running, Migration) {
    let (r, w, m, _, _) = Running::from_start(node);
    let state = Timeline::restore(&r.clock.capture(&w, &m)).unwrap();
    (r, Migration::start(20.0, 100, left.then_some(100), state))
}

fn boots() -> Action {
    Action::Shop {
        round: 1,
        command: ShopCommand::BuyItem(Boots1),
    }
}

#[test]
fn replay_includes_three_queued_inputs_before_the_handoff_even_without_netdiag() {
    let (mut a, [b, _], [_, bs, _]) = setup_nodes();
    let (mut run, mut migration) = start(bs, true);
    let path = recording::tests::open(
        &mut run, &migration.state.world, &migration.state.meta, false, true,
    );
    send(Some(&mut a), None, boots()).unwrap();
    let frames: Vec<_> = (0..3).map(|_| a.try_emit().unwrap()).collect();
    a.broadcast_leave(100);
    let result = migration.poll(&mut Some(b), &mut run, view(200, &[200, 300]), false);
    assert!(matches!(result, Ok(Progress::Promoted(_))));
    assert_eq!(migration.state.next_seq, 4);
    run.record_handoff(&migration.state);
    let bytes = std::fs::read(&path).unwrap();
    let position = run.recorded_chat().unwrap().0;
    drop(run);
    std::fs::remove_file(path).unwrap();
    assert_eq!(position, 4, "three applied frames and a handoff");
    let mut input = &bytes[16..];
    let _ = crate::replay::read_blob(&mut input).unwrap();
    input = &input[9..]; // OPEN and its checksum
    for (seq, entries) in frames {
        assert_eq!(input[0], 2);
        input = &input[1..];
        assert_eq!(crate::replay::read_blob(&mut input).unwrap(), net::Packet::Frame { seq, entries }.encode());
    }
    assert_eq!(input[0], 3); // HANDOFF
}

#[test]
fn unified_pause_survives_promotion_and_reaches_the_follower() {
    let (mut a, [b, c], [_, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    let budget = cm.state.meta.config.pause_budget;
    a.set_local_identity(100);
    a.set_pause_budget_default(budget);
    b.as_mut().unwrap().send_pause_req(200, false).unwrap();
    a.poll(&mut br.buf);
    assert!(a.is_paused());
    assert_eq!(a.pause_budget_of(200), budget - 1);
    a.broadcast_leave(100);
    let room = || view(300, &[200, 300]);
    let Progress::Promoted(mut h) = cm.poll(&mut c, &mut cr, room(), false).unwrap() else {
        panic!()
    };
    assert!(h.is_paused(), "taking over must not resume the game");
    assert_eq!(h.pause_view().by, 200);
    assert_eq!(h.pause_budget_of(200), budget - 1);
    assert_eq!(h.pause_budget_of(300), budget);
    for _ in 0..2 {
        assert!(matches!(bm.poll(&mut b, &mut br, room(), false), Ok(Progress::Waiting)));
    }
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    assert!(matches!(bm.poll(&mut b, &mut br, room(), false), Ok(Progress::Following(_))));
    let mut b = b.unwrap();
    b.pump_learning(&mut br.buf).unwrap();
    assert_eq!(*b.pause_view(), h.pause_view());
    b.send_pause_req(200, true).unwrap();
    h.poll(&mut cr.buf);
    assert_eq!(h.pause_view().resume_in, net::lockstep::RESUME_COUNTDOWN_TICKS);
    assert_eq!(h.next_seq(), 1);
}

#[test]
fn unified_pause_spent_budget_and_resume_countdown_do_not_reset_on_takeover() {
    for elapsed in [37, net::lockstep::RESUME_COUNTDOWN_TICKS] {
        let (mut a, [b, _], [_, bs, _]) = setup_nodes();
        let (mut br, mut bm) = start(bs, false);
        let budget = bm.state.meta.config.pause_budget;
        a.set_local_identity(100);
        a.set_pause_budget_default(budget);
        assert!(a.request_pause(100));
        assert!(a.request_resume());
        for _ in 0..elapsed {
            a.tick_pause();
        }
        let original = a.pause_view();
        a.broadcast_leave(100);
        let Progress::Promoted(mut h) =
            bm.poll(&mut Some(b), &mut br, view(200, &[200, 300]), false).unwrap()
        else { panic!() };
        assert_eq!(h.pause_budget_of(100), budget - 1, "former host can rejoin");
        assert_eq!(h.pause_view().resume_in, original.resume_in);
        assert_eq!(h.is_paused(), original.paused);
        for _ in 0..original.resume_in {
            h.tick_pause();
        }
        assert!(!h.is_paused());
        assert_eq!(h.pause_budget_of(100), budget - 1);
    }
}

#[test]
fn late_membership_and_early_takeover_preserve_purchases_and_nonzero_slots() {
    let (mut host, [b, c], [_, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, true);
    let (mut cr, mut cm) = start(cs, true);
    let initial = bm.state.meta.profiles[0].gold;
    // A's purchase is delivered, but neither GUI has displayed it yet.
    send(Some(&mut host), None, boots()).unwrap();
    assert_eq!(host.try_emit().unwrap().0, 1);
    host.broadcast_leave(100);
    let stale = || view(200, &[100, 200, 300]);
    let fresh = || view(200, &[200, 300]);
    assert!(matches!(
        bm.poll(&mut b, &mut br, stale(), false),
        Ok(Progress::Waiting)
    ));
    assert_eq!(bm.state.next_seq, 1);
    let Progress::Promoted(mut new) = bm.poll(&mut b, &mut br, fresh(), false).unwrap() else {
        panic!()
    };
    assert!(b.is_none());
    assert_eq!(new.participant_ids(200), [100, 200, 300]);
    assert_eq!(new.next_seq(), 2);
    let paid = bm.state.meta.profiles[0].gold;
    assert!(paid < initial);
    // C sees the takeover packet before Steam confirms A is gone.
    assert!(matches!(
        cm.poll(&mut c, &mut cr, stale(), false),
        Ok(Progress::Waiting)
    ));
    assert_eq!(
        c.as_ref().unwrap().host_peer(),
        Peer::Steam {
            id: 100,
            conn: None
        }
    );
    assert!(matches!(
        cm.poll(&mut c, &mut cr, fresh(), false),
        Ok(Progress::Waiting)
    ));
    assert!(matches!(
        cm.poll(&mut c, &mut cr, fresh(), false),
        Ok(Progress::Waiting)
    ));
    assert_eq!(cm.state.next_seq, 1);
    br.clock = bm.state.clock();
    br.serve(&mut new, &bm.state.world, &bm.state.meta);
    let Progress::Following(info) = cm.poll(&mut c, &mut cr, fresh(), false).unwrap() else {
        panic!()
    };
    assert_eq!((info.fork, info.discarded), (2, 0));
    assert!(bm.state.save() == cm.state.save());
    send(Some(&mut new), None, boots()).unwrap();
    send(None, c.as_mut(), boots()).unwrap();
    br.serve(&mut new, &bm.state.world, &bm.state.meta);
    let (seq, frame) = new.try_emit().unwrap();
    assert_eq!(seq, 2);
    let actual = c
        .as_mut()
        .unwrap()
        .step_frame(&mut cr.buf)
        .unwrap()
        .unwrap();
    assert_eq!(frame, actual);
    bm.state.apply_frame(seq, &frame).unwrap();
    cm.state.apply_frame(seq, &actual).unwrap();
    assert!(bm.state.meta.profiles.iter().all(|p| p.gold == paid));
    assert!(bm.state.save() == cm.state.save());
}

#[test]
fn missing_departure_observation_keeps_follower_waiting_despite_takeover() {
    // The successor saw A leave. B received Leave but only sampled the roster
    // after A came back. A stale view and a fast return look identical to B.
    let (mut a, [b, c], [_, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    a.broadcast_leave(100);
    let Progress::Promoted(_new_host) = cm
        .poll(&mut c, &mut cr, view(300, &[200, 300]), false)
        .unwrap()
    else {
        panic!()
    };
    let before = bm.state.save();
    for _ in 0..(60 * crate::STEAM_REJOIN_TIMEOUT_SECS as usize) {
        assert!(matches!(
            bm.poll(&mut b, &mut br, view(300, &[100, 200, 300]), false),
            Ok(Progress::Waiting)
        ));
    }
    assert_eq!(bm.departed, Some(100));
    assert!(bm.follow.is_none());
    assert!(bm.state.save() == before);
    assert_eq!(b.as_mut().unwrap().take_latest_takeover().unwrap().0, Peer::Steam { id: 300, conn: None });
}

#[test]
fn rapid_return_before_first_list_read_allows_election_and_snapshot() {
    let (mut a, [b, c], [_, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    a.broadcast_leave(100);
    // Both clients received Steam Left + Entered in a single callback pump.
    // The first membership sample already contains the former host.
    let back = || view(300, &[100, 200, 300]);
    cm.recent_return = Some(100);
    bm.recent_return = Some(100);
    let Progress::Promoted(mut h) = cm.poll(&mut c, &mut cr, back(), false).unwrap() else {
        panic!("new owner never observed an empty slot");
    };
    assert_eq!(h.online_ids(300), vec![200, 300]);
    assert_eq!(h.participant_ids(300), vec![100, 200, 300]);
    for _ in 0..2 {
        assert!(matches!(
            bm.poll(&mut b, &mut br, back(), false),
            Ok(Progress::Waiting)
        ));
    }
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    assert!(matches!(
        bm.poll(&mut b, &mut br, back(), false),
        Ok(Progress::Following(_))
    ));
    assert!(bm.state.save() == cm.state.save());
    assert_eq!(b.unwrap().host_peer(), Peer::Steam { id: 300, conn: None });
}

#[test]
fn returning_owner_yields_without_a_delivered_leave_and_can_play_after_restore() {
    let (a, [b, c], [mut old, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    let back = || view(300, &[100, 200, 300]);
    let mut a = ClientLockstep::new(a.into_transport(), 0, Peer::Steam { id: 300, conn: None });
    let mut buf = vec![0; 256 * 1024];
    let prepare = prepare_rejoin(&mut a, &old.timeline, &old.committed, back());
    assert_eq!(prepare, Ok(0));
    // C received A's first request as a client. No peer saw A absent.
    cm.recent_return = Some(100);
    assert!(matches!(cm.poll(&mut c, &mut cr, back(), false), Ok(Progress::Waiting)));
    assert_eq!(c.as_ref().unwrap().early_rejoin_count(), 1);
    let notice = super::super::returning::notice_for(&old.committed, 900).unwrap();
    cm.recent_return = Some(100);
    cm.observe_rejoin(&cr.opening, 900, 100, &notice);
    let Progress::Promoted(mut h) = cm.poll(&mut c, &mut cr, back(), false).unwrap() else {
        panic!("C still waits for A to leave even though A is already rejoining");
    };
    assert_eq!(h.online_ids(300), [200, 300]);
    assert_eq!(h.participant_ids(300), [100, 200, 300]);
    // B must still verify C's takeover, and install C's snapshot and Resync.
    bm.recent_return = Some(100);
    bm.observe_rejoin(&br.opening, 900, 100, &notice);
    for _ in 0..2 {
        assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Waiting)));
    }
    a.send_reconnect_req(100).unwrap();
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    assert!(old.timeline.poll_rejoin(&mut a, &old.committed, 300, &mut buf).unwrap());
    assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Following(_))));
    assert!(bm.state.save() == cm.state.save() && old.timeline.save() == cm.state.save());
    assert_eq!(a.host_peer(), Peer::Steam { id: 300, conn: None });
    send(None, Some(&mut a), boots()).unwrap();
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    let (seq, frame) = h.try_emit().unwrap();
    assert_eq!(frame[0], (0, boots().encode()));
    let received = a.step_frame(&mut buf).unwrap().unwrap();
    assert_eq!(frame, received);
    old.timeline.apply_frame(seq, &received).unwrap();
    cm.state.apply_frame(seq, &frame).unwrap();
    assert!(old.timeline.save() == cm.state.save());

    // After a verified restoration A is a participant again. A fresh election
    // for C's departure may now select A, using the restored state, not the ticket.
    h.broadcast_leave(300);
    let (mut ar, mut am) = start(old, false);
    am.previous = 300;
    let mut a = Some(a);
    let Progress::Promoted(new) = am.poll(&mut a, &mut ar, view(100, &[100, 200]), false).unwrap()
    else {
        panic!("restored A was not eligible for the next election");
    };
    assert_eq!(new.next_seq(), seq + 1);
    assert!(am.state.save() == cm.state.save());
}

#[test]
fn late_follower_can_verify_the_completed_return_without_electing_itself() {
    let (a, [b, c], [mut old, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    let back = || view(300, &[100, 200, 300]);
    let mut a = ClientLockstep::new(a.into_transport(), 0, Peer::Steam { id: 300, conn: None });
    let mut buf = vec![0; 256 * 1024];
    let Progress::Promoted(mut h) =
        cm.poll(&mut c, &mut cr, view(300, &[200, 300]), false).unwrap()
    else { panic!() };
    // C already served A by the time B sees the latest member value.
    prepare_rejoin(&mut a, &old.timeline, &old.committed, back()).unwrap();
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    assert!(old.timeline.poll_rejoin(&mut a, &old.committed, 300, &mut buf).unwrap());
    let notice = returning::notice_for(&old.committed, 900).unwrap();
    let complete = returning::member_value(&notice, false);
    bm.recent_return = Some(100);
    bm.observe_rejoin(&br.opening, 900, 100, &complete);
    assert!(matches!(bm.poll(&mut b, &mut br, view(200, &[100, 200, 300]), false), Ok(Progress::Waiting)));
    assert!(bm.follow.is_none());
    bm.recent_return = Some(100);
    bm.observe_rejoin(&br.opening, 900, 100, &complete);
    assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Waiting)));
    assert!(bm.follow.is_some(), "B only observed the final value of A's return notice");
    assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Waiting)));
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Following(_))));
    assert!(bm.state.save() == cm.state.save());
}

#[test]
fn late_follower_waits_for_return_notice_even_with_snapshot_already_queued() {
    let (_a, [b, c], [_, bs, cs]) = setup_nodes();
    let (mut b, mut c) = (Some(b), Some(c));
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    let absent = || view(300, &[200, 300]);
    let back = || view(300, &[100, 200, 300]);
    let Progress::Promoted(mut h) = cm.poll(&mut c, &mut cr, absent(), false).unwrap() else {
        panic!()
    };
    for _ in 0..2 {
        assert!(matches!(bm.poll(&mut b, &mut br, absent(), false), Ok(Progress::Waiting)));
    }
    cr.serve(&mut h, &cm.state.world, &cm.state.meta);
    // Steam membership is visible before the new member's data.
    let before = bm.state.save();
    for value in ["", "restored:v1:2", "restored:restored:v1:1"] {
        bm.recent_return = Some(100);
        bm.observe_rejoin(&br.opening, 900, 100, value);
        assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Waiting)));
        assert!(bm.state.save() == before);
    }
    bm.observe_rejoin(&br.opening, 900, 100, "restored:v1:1");
    assert!(matches!(bm.poll(&mut b, &mut br, back(), false), Ok(Progress::Following(_))));
    assert!(bm.state.save() == cm.state.save());
}

#[test]
fn rejoining_notice_needs_the_old_member_same_room_same_match_and_departure() {
    for (lobby, peer, value, returned, owner) in [
        (900, 100, "v1:1", None, 300), // notice alone
        (900, 100, "v1:1", Some(200), 300),
        (900, 200, "v1:1", Some(100), 300), // someone else's metadata
        (901, 100, "v1:1", Some(100), 300),
        (900, 100, "v1:2", Some(100), 300),
        (900, 100, "0", Some(100), 300),
        (900, 100, "", Some(100), 300),
        (900, 100, "v1:1", Some(100), 100), // Steam still has the old owner
        (900, 100, "v1:1", Some(100), 0),
    ] {
        let (_, [_, c], [_, _, cs]) = setup_nodes();
        let (mut cr, mut cm) = start(cs, false);
        cm.recent_return = returned;
        cm.observe_rejoin(&cr.opening, lobby, peer, value);
        let mut c = Some(c);
        assert!(matches!(
            cm.poll(&mut c, &mut cr, view(owner, &[100, 200, 300]), false),
            Ok(Progress::Waiting)
        ));
        assert_eq!(c.unwrap().host_peer(), Peer::Steam { id: 100, conn: None });
    }
}

#[test]
fn authenticated_leave_and_notice_cover_a_missed_membership_callback() {
    let (mut a, [_, c], [_, _, cs]) = setup_nodes();
    let (mut cr, mut cm) = start(cs, false);
    let mut c = Some(c);
    let back = || view(300, &[100, 200, 300]);
    a.broadcast_leave(100);
    assert!(matches!(cm.poll(&mut c, &mut cr, back(), false), Ok(Progress::Waiting)));
    let notice = returning::notice_for(&cr.opening, 900).unwrap();
    cm.observe_rejoin(&cr.opening, 900, 100, &notice);
    assert!(matches!(cm.poll(&mut c, &mut cr, back(), false), Ok(Progress::Promoted(_))));
}

#[test]
fn rapid_return_cannot_replace_a_verified_leave_or_a_new_owner() {
    for (leave, returned, owner) in [
        (false, 100, 300),
        (true, 200, 300),
        (true, 100, 100),
        (true, 100, 0),
    ] {
        let (mut a, [b, _], [_, bs, _]) = setup_nodes();
        let (mut br, mut bm) = start(bs, false);
        if leave {
            a.broadcast_leave(100);
        }
        bm.recent_return = Some(returned);
        let mut b = Some(b);
        assert!(matches!(
            bm.poll(&mut b, &mut br, view(owner, &[100, 200, 300]), false),
            Ok(Progress::Waiting)
        ));
        assert!(bm.follow.is_none());
        assert_eq!(b.unwrap().host_peer(), Peer::Steam { id: 100, conn: None });
    }
}

#[test]
fn early_rejoins_do_not_establish_departure_or_keep_the_previous_host_alive() {
    let (a, [_, c], [_, _, cs]) = setup_nodes();
    let (mut cr, mut cm) = start(cs, false);
    let mut c = Some(c);
    let mut returning = ClientLockstep::new(a.into_transport(), 0, Peer::Steam { id: 300, conn: None });
    let present = &[100, 200, 300];
    // No authenticated Leave. Even an observed return and a new owner cannot
    // turn an early request into a client-side migration instruction.
    returning.send_reconnect_req(200).unwrap();
    assert!(matches!(
        cm.poll(&mut c, &mut cr, view(100, present), false),
        Ok(Progress::Waiting)
    ));
    assert_eq!(c.as_ref().unwrap().early_rejoin_count(), 0);
    for i in 1..=25 {
        returning.send_reconnect_req(100).unwrap();
        cm.recent_return = Some(100);
        let owner = if i == 1 { 100 } else { 300 };
        assert!(matches!(
            cm.poll(&mut c, &mut cr, view(owner, present), false),
            Ok(Progress::Waiting)
        ));
        assert_eq!(c.as_ref().unwrap().early_rejoin_count(), i);
        assert!(!returning.pump_learning(&mut cr.buf).unwrap());
        assert_eq!(cm.state.next_seq, 1);
    }
    // The successor only becomes a host when it can verify departure.
    assert!(matches!(
        cm.poll(&mut c, &mut cr, view(300, &[200, 300]), false),
        Ok(Progress::Promoted(_))
    ));
}

#[test]
fn former_host_return_between_election_and_snapshot_is_not_a_second_owner_change() {
    for before_request in [true, false] {
        let (mut original, [b, c], [_, bs, cs]) = setup_nodes();
        let (mut b, mut c) = (Some(b), Some(c));
        let (mut br, mut bm) = start(bs, false);
        let (mut cr, mut cm) = start(cs, false);
        original.broadcast_leave(100);
        let absent = || view(300, &[200, 300]);
        let back = || view(300, &[100, 200, 300]);
        let Progress::Promoted(mut h) = cm.poll(&mut c, &mut cr, absent(), false).unwrap() else {
            panic!()
        };
        assert!(matches!(
            bm.poll(&mut b, &mut br, absent(), false),
            Ok(Progress::Waiting)
        ));
        assert_eq!(bm.departed, Some(100));
        let at_request = if before_request { back() } else { absent() };
        assert!(matches!(
            bm.poll(&mut b, &mut br, at_request, false).unwrap(),
            Progress::Waiting
        ));
        cr.serve(&mut h, &cm.state.world, &cm.state.meta);
        assert!(matches!(
            bm.poll(&mut b, &mut br, back(), false).unwrap(),
            Progress::Following(_)
        ));
        assert!(bm.state.save() == cm.state.save());
        assert_eq!(
            b.unwrap().host_peer(),
            Peer::Steam {
                id: 300,
                conn: None
            }
        );
    }
}

#[test]
fn unready_lobby_owner_can_yield_without_costing_the_survivor_its_last_six_frames() {
    for members in [&[200, 300][..], &[200][..]] {
        let (mut a, [b, _], [_, bs, _]) = setup_nodes();
        let (mut run, mut migration) = start(bs, false);
        let original = migration.state.meta.profiles[0].gold;
        let mut b = Some(b);
        send(Some(&mut a), None, boots()).unwrap();
        for seq in 1..=6 {
            assert_eq!(a.try_emit().unwrap().0, seq);
        }
        a.broadcast_leave(100);
        // Steam gave C the lobby while C was still waiting for A's snapshot.
        // No Takeover, no game authority, even if several polling ticks pass.
        for _ in 0..3 {
            assert!(matches!(
                migration.poll(&mut b, &mut run, view(300, &[200, 300]), false),
                Ok(Progress::Waiting)
            ));
            assert_eq!(b.as_ref().unwrap().host_peer(), Peer::Steam { id: 100, conn: None });
            assert_eq!(b.as_ref().unwrap().pending_len(), 6);
            assert_eq!(migration.state.next_seq, 1);
        }
        let Progress::Promoted(h) =
            migration.poll(&mut b, &mut run, view(200, members), false).unwrap()
        else { panic!("B should be able to take over after C yields or leaves") };
        assert_eq!(h.next_seq(), 7);
        assert_eq!(migration.state.next_seq, 7);
        assert!(migration.state.meta.profiles[0].gold < original);
        assert_eq!(h.participant_ids(200), [100, 200, 300]);
    }
}

#[test]
fn owner_change_after_valid_takeover_does_not_reopen_the_old_election() {
    let (mut a, [b, c], [_, bs, cs]) = setup_nodes();
    let (mut br, mut bm) = start(bs, false);
    let (mut cr, mut cm) = start(cs, false);
    let mut b = Some(b);
    a.broadcast_leave(100);
    let owner_c = || view(300, &[200, 300]);
    let Progress::Promoted(_host) = cm.poll(&mut Some(c), &mut cr, owner_c(), false).unwrap()
    else { panic!() };
    for _ in 0..2 {
        assert!(matches!(bm.poll(&mut b, &mut br, owner_c(), false), Ok(Progress::Waiting)));
    }
    assert_eq!(b.as_ref().unwrap().host_peer(), Peer::Steam { id: 300, conn: None });
    let stable = bm.state.save();
    assert!(matches!(
        bm.poll(&mut b, &mut br, view(200, &[200]), false),
        Err(FrameError::InvalidRecovery)
    ));
    assert!(stable == bm.state.save());
}

#[test]
fn losing_the_snapshot_source_seals_only_the_last_installed_progress() {
    for queued in [false, true] {
        let (mut a, [b, c], [_, bs, cs]) = setup_nodes();
        let (mut br, mut bm) = start(bs, false);
        let (mut cr, mut cm) = start(cs, false);
        let mut b = Some(b);
        let stable = bm.state.save();
        let path = recording::tests::open(
            &mut br, &bm.state.world, &bm.state.meta, false, false,
        );
        send(Some(&mut a), None, boots()).unwrap();
        a.try_emit().unwrap();
        a.broadcast_leave(100);
        let room = || view(300, &[200, 300]);
        let Progress::Promoted(mut h) = cm.poll(&mut Some(c), &mut cr, room(), false).unwrap()
        else { panic!() };
        let new_owner = || view(100, &[100, 200]);
        assert!(matches!(bm.poll(&mut b, &mut br, room(), false), Ok(Progress::Waiting)));
        // Before Takeover, normal election still applies.
        assert!(!bm.finish_if_interrupted(b.as_ref().unwrap(), &mut br, &new_owner()));
        assert!(matches!(bm.poll(&mut b, &mut br, room(), false), Ok(Progress::Waiting)));
        let b = b.as_mut().unwrap();
        assert_eq!(b.host_peer(), Peer::Steam { id: 300, conn: None });
        if queued {
            cr.serve(&mut h, &cm.state.world, &cm.state.meta);
            b.pump_learning(&mut br.buf).unwrap();
            assert_eq!(b.cached_snapshot().unwrap().1, 2);
        }
        for invalid in [
            room(), view(300, &[100, 200, 300]), view(100, &[100]),
            LobbyView { lobby: 901, ..new_owner() },
        ] {
            assert!(!bm.finish_if_interrupted(b, &mut br, &invalid));
            assert!(br.recording.is_some());
        }
        let lost = if queued { view(100, &[100, 200, 300]) } else { new_owner() };
        assert!(bm.finish_if_interrupted(b, &mut br, &lost));
        assert!(br.recording.is_none());
        assert!(bm.state.save() == stable);
        assert_eq!(b.expect_seq(), 1);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(recording::verify_segment(&mut bytes.as_slice(), 42).unwrap()
            .contains("last_seq=0 end=menu settled=false"));
        assert!(recording::verify(&mut bytes.as_slice(), 42).is_err());
    }
}

#[test]
fn quick_return_never_authorizes_a_changed_lobby_owner_or_an_unconfirmed_leave() {
    for (leave, invalid) in [
        (false, view(300, &[100, 200, 300])),
        (true, view(100, &[100, 200, 300])),
        (true, view(300, &[100, 200])),
        (true, view(300, &[100, 300])),
        (
            true,
            LobbyView {
                lobby: 901,
                ..view(300, &[100, 200, 300])
            },
        ),
    ] {
        let (mut a, [b, _], [_, bs, _]) = setup_nodes();
        let (mut br, mut bm) = start(bs, false);
        let mut b = Some(b);
        if leave {
            a.broadcast_leave(100);
        }
        let stable = bm.state.save();
        assert!(matches!(
            bm.poll(&mut b, &mut br, view(300, &[200, 300]), false),
            Ok(Progress::Waiting)
        ));
        assert!(matches!(
            bm.poll(&mut b, &mut br, invalid, false),
            Err(FrameError::InvalidRecovery)
        ));
        assert!(bm.state.save() == stable);
    }
}

#[test]
fn migration_overlay_uses_elapsed_seconds_even_when_the_display_stalls() {
    let (_, _, [_, bs, _]) = setup_nodes();
    let (mut run, pending) = start(bs, true);
    assert_eq!(run.migration_elapsed(20.0), None);
    run.migration = Some(pending);
    for _ in 0..240 {
        assert_eq!(run.migration_elapsed(20.5), Some(0.5));
    }
    assert_eq!(run.migration_elapsed(26.0), Some(6.0));
}

#[test]
fn silent_owner_timeout_seals_only_a_menu_segment_at_the_last_applied_frame() {
    let (_host, [client, _], [_, bs, _]) = setup_nodes();
    let (mut run, mut pending) = start(bs, false);
    let path = recording::tests::open(
        &mut run, &pending.state.world, &pending.state.meta, false, false,
    );
    let mut client = Some(client);
    let progress = pending.poll(&mut client, &mut run, view(100, &[100, 200, 300]), false);
    assert!(matches!(progress, Ok(Progress::Waiting)));
    let deadline = pending.since + crate::STEAM_REJOIN_TIMEOUT_SECS;
    let (world, meta) = (&pending.state.world, &pending.state.meta);
    assert!(!pending.finish_if_expired(deadline - 0.01, &mut run, world, meta));
    assert!(run.recording.is_some());
    assert!(pending.finish_if_expired(deadline, &mut run, world, meta));
    assert!(run.recording.is_none());
    assert_eq!(client.unwrap().expect_seq(), 1);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(recording::verify_segment(&mut bytes.as_slice(), 42).unwrap()
        .contains("last_seq=0 end=menu settled=false"));
    assert!(recording::verify(&mut bytes.as_slice(), 42).is_err());
}

#[test]
fn temporary_silence_allows_original_host_but_explicit_leave_does_not() {
    for left in [false, true] {
        let (mut host, [b, _], [_, bs, _]) = setup_nodes();
        let (mut r, mut m) = start(bs, left);
        let mut b = Some(b);
        host.try_emit().unwrap();
        let progress = m
            .poll(&mut b, &mut r, view(100, &[100, 200, 300]), false)
            .unwrap();
        assert_eq!(matches!(progress, Progress::Resume), !left);
        assert_eq!(b.as_ref().unwrap().expect_seq(), 1);
        assert_eq!(m.state.next_seq, 1);
    }
}

#[test]
fn observer_cannot_take_over_even_when_steam_owner() {
    let (_, [b, _], [_, bs, _]) = setup_nodes();
    let (mut r, mut m) = start(bs, true);
    let mut b = Some(b);
    assert!(matches!(
        m.poll(&mut b, &mut r, view(400, &[200, 300, 400]), false),
        Err(FrameError::InvalidRecovery)
    ));
    assert_eq!(
        b.as_ref().unwrap().host_peer(),
        Peer::Steam {
            id: 100,
            conn: None
        }
    );
}
