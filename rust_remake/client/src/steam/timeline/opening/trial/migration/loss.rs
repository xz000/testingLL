//! Offline fault model. Cut A's delivery to either survivor independently.
//! A's copy below is an oracle for assertions only, never used by a successor.
use super::*;
use crate::steam::timeline::opening::recovery::{
    loss::{promote, LobbyView, Waiting},
    Rejoining,
};
use game_core::shop::ShopCommand;
type Client = ClientLockstep<MemoryTransport>;

mod final_tick;

#[test]
fn absent_client_and_former_host_return_without_a_takeover_packet() {
    let (
        mail,
        [Side::Host(a), Side::Client(b), Side::Client(c)],
        [mut ta, mut tb, mut tc],
        opening,
    ) = trio()
    else {
        unreachable!()
    };
    let mut buf = vec![0; 256 * 1024];
    let view = |members| LobbyView {
        lobby: 900,
        owner: 200,
        members,
    };
    let mut h = promote(b, &mut tb, &opening, view(&[200]), &mut buf).unwrap();
    assert_eq!(h.online_ids(200), [200]);
    assert_eq!(h.participant_ids(200), IDS);
    h.set_local_input(Some(
        Action::Shop {
            round: 1,
            command: BuyItem(Boots1),
        }
        .encode(),
    ));
    for _ in 0..=h.frame_buf_capacity {
        let (seq, frame) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, seq, &frame).unwrap();
    }
    let mut clients = Vec::new();
    for (id, transport, t) in [
        (300, c.into_transport(), &mut tc),
        (100, a.into_transport(), &mut ta),
    ] {
        assert!(mail.borrow().get(&peer(id)).is_none_or(|q| q.is_empty()));
        let mut wait = Rejoining::begin(transport, t, &opening, view(&IDS)).unwrap();
        assert!(wait.poll(view(&IDS), &mut buf).unwrap().is_none());
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let mut client = wait.poll(view(&IDS), &mut buf).unwrap().unwrap();
        drop(wait);
        assert_eq!(client.host_peer(), peer(200));
        assert!(t.save() == tb.save());
        assert_eq!(t.meta.profiles[1].gold, 55);
        client
            .send_input(
                &Action::Shop {
                    round: 1,
                    command: BuyItem(Boots1),
                }
                .encode(),
            )
            .unwrap();
        clients.push((client, t));
    }
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    assert_eq!(h.online_ids(200), IDS);
    let (seq, frame) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &frame).unwrap();
    assert!(tb.meta.profiles.iter().all(|p| p.gold == 55));
    for (mut client, t) in clients {
        t.apply_frame(seq, &client.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        assert!(t.save() == tb.save());
    }
}

#[test]
fn returning_player_checks_lobby_and_owner_before_request_and_before_commit() {
    for (lobby, owner, members) in [
        (901, 200, &IDS[..]),
        (900, 400, &[200, 300, 400][..]),
        (900, 300, &IDS),
        (900, 200, &[100, 200]),
        (900, 200, &[100, 300]),
    ] {
        let (mail, [_, Side::Client(b), Side::Client(c)], [_, mut tb, mut tc], opening) = trio()
        else {
            unreachable!()
        };
        let mut buf = vec![0; 256 * 1024];
        let before = tc.save();
        let bad = || LobbyView {
            lobby,
            owner,
            members,
        };
        let wire = || MemoryTransport {
            peer: peer(300),
            mail: mail.clone(),
        };
        assert!(Rejoining::begin(wire(), &mut tc, &opening, bad()).is_err());
        assert!(mail.borrow().values().all(|q| q.is_empty()));
        let mut h = promote(
            b,
            &mut tb,
            &opening,
            LobbyView {
                lobby: 900,
                owner: 200,
                members: &[200],
            },
            &mut buf,
        )
        .unwrap();
        let ok = LobbyView {
            lobby: 900,
            owner: 200,
            members: &[200, 300],
        };
        let mut wait = Rejoining::begin(c.into_transport(), &mut tc, &opening, ok).unwrap();
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        assert!(matches!(
            wait.poll(bad(), &mut buf),
            Err(FrameError::InvalidRecovery)
        ));
        drop(wait);
        assert!(tc.save() == before);
    }
}

struct Cut {
    b: Client,
    c: Client,
    tb: Timeline,
    tc: Timeline,
    opening: Vec<u8>,
    post: crate::steam::timeline::Recovery,
    issued: FrameData,
}

// The old authority disappears without a Leave, Takeover or final snapshot.
// C (still online) buys on the last shop tick. B is the new lobby owner.
fn cut(deliver_b: bool, deliver_c: bool) -> Cut {
    interrupt(true, deliver_b, deliver_c)
}

fn interrupt(request_reached_host: bool, deliver_b: bool, deliver_c: bool) -> Cut {
    transaction(
        request_reached_host,
        deliver_b,
        deliver_c,
        None,
        BuyItem(Boots1),
    )
}

fn transaction(
    request_reached_host: bool,
    deliver_b: bool,
    deliver_c: bool,
    earlier: Option<ShopCommand>,
    command: ShopCommand,
) -> Cut {
    let (
        mail,
        [Side::Host(mut a), Side::Client(mut b), Side::Client(mut c)],
        [mut ta, mut tb, mut tc],
        opening,
    ) = trio()
    else {
        unreachable!()
    };
    let mut buf = vec![0; 256 * 1024];
    for seq in 1..299 {
        if let (298, Some(command)) = (seq, earlier) {
            c.send_input(&Action::Shop { round: 1, command }.encode())
                .unwrap();
            ta.poll_host(&mut a, &opening, &mut buf).unwrap();
        }
        let (n, frame) = a.try_emit().unwrap();
        assert_eq!(n, seq);
        ta.apply_host_frame(&mut a, n, &frame).unwrap();
        for (wire, t) in [(&mut b, &mut tb), (&mut c, &mut tc)] {
            let received = wire.step_frame(&mut buf).unwrap().unwrap();
            t.apply_frame(n, &received).unwrap();
        }
    }
    assert_eq!(ta.phase(), Phase::Shopping { round: 1, left: 1 });
    c.send_input(&Action::Shop { round: 1, command }.encode())
        .unwrap();
    if request_reached_host {
        ta.poll_host(&mut a, &opening, &mut buf).unwrap();
    }
    let (seq, issued) = a.try_emit().unwrap();
    assert_eq!(seq, 299);
    assert!(ta
        .apply_host_frame(&mut a, seq, &issued)
        .unwrap()
        .is_empty());
    if earlier.is_none() && command == BuyItem(Boots1) {
        assert_eq!(
            ta.meta.profiles[2].items.contains(&Boots1),
            request_reached_host
        );
    }
    drop(a);
    for (id, delivered) in [(200, deliver_b), (300, deliver_c)] {
        let mut mail = mail.borrow_mut();
        let queue = mail.get_mut(&peer(id)).unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].0, peer(100));
        assert!(matches!(
            Packet::decode(&queue[0].1),
            Some(Packet::Frame { seq: 299, .. })
        ));
        if !delivered {
            queue.pop_front();
        }
    }
    Cut {
        b,
        c,
        tb,
        tc,
        opening,
        post: ta.save(),
        issued,
    }
}

#[test]
fn old_host_only_commit_is_indistinguishable_from_a_missed_order_for_both_survivors() {
    // Identical input at C. A either processed it in time or never read it.
    // No surviving endpoint saw the last broadcast in either case.
    let mut accepted = interrupt(true, false, false);
    let mut missed = interrupt(false, false, false);
    let mut buf = vec![0; 256 * 1024];
    assert_ne!(accepted.issued, missed.issued);
    assert!(accepted.post != missed.post);
    assert!(accepted.tb.save() == missed.tb.save());
    assert!(accepted.tc.save() == missed.tc.save());
    for view in [&mut accepted, &mut missed] {
        for peer in [&mut view.b, &mut view.c] {
            assert!(peer.step_frame(&mut buf).unwrap().is_none());
            assert_eq!(peer.expect_seq(), 299);
            assert_eq!(peer.pending_len(), 0);
            assert!(peer.cached_snapshot().is_none());
        }
    }
}

#[test]
fn draining_old_authority_before_retarget_preserves_a_buffered_purchase() {
    let Cut {
        mut b,
        mut c,
        mut tb,
        mut tc,
        opening,
        post,
        ..
    } = cut(true, true);
    let mut buf = vec![0; 256 * 1024];
    tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    assert!(b.pump_frames(&mut buf).unwrap());
    assert_eq!(b.pending_len(), 1);
    assert_eq!((b.expect_seq(), c.expect_seq()), (299, 300));
    tb.apply_frame(299, &b.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    assert!(tb.save() == tc.save() && tb.save() == post);
    let mut h = promote_b(b, &tb, &opening);
    c.retarget_host(peer(200));
    for n in 300..=480 {
        let (seq, frame) = h.try_emit().unwrap();
        assert_eq!(seq, n);
        tb.apply_host_frame(&mut h, seq, &frame).unwrap();
        tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        assert!(tc.save() == tb.save());
    }
    assert_eq!(tc.meta.profiles[2].gold, 60 - Boots1.def().cost);
    assert_eq!(tc.world.players[2].items, [Boots1]);
}

// Deliberately models the unsafe shortcut, not the cooperative Handoff.
// Passing the elected owner's local state directly to takeover can reproduce
// the same seq with different bytes. No synthetic authoritative frames here.
fn promote_b(b: Client, state: &Timeline, opening: &[u8]) -> HostLockstep<MemoryTransport> {
    let mut h = HostLockstep::takeover(
        b,
        1,
        3,
        vec![0, 2],
        vec![None, Some(peer(300))],
        vec![true, false],
        vec![Some(100), Some(300)],
        Some((state.recovery_bytes(opening), state.next_seq)),
    );
    h.set_local_identity(200);
    h.set_unified_input_phase(state.input_phase());
    assert_eq!(h.participant_ids(200), IDS);
    assert_eq!(h.online_ids(200), [200, 300]);
    h
}

#[test]
fn local_only_takeover_can_reuse_a_consumed_sequence_and_lose_a_survivors_purchase() {
    let Cut {
        b,
        mut c,
        mut tb,
        mut tc,
        opening,
        issued,
        post,
    } = cut(false, true);
    let mut buf = vec![0; 256 * 1024];
    let seen = c.step_frame(&mut buf).unwrap().unwrap();
    tc.apply_frame(299, &seen).unwrap();
    assert!(tc.save() == post);
    let mut h = promote_b(b, &tb, &opening);
    c.retarget_host(peer(200));
    let (seq, replacement) = h.try_emit().unwrap();
    assert_eq!(seq, 299);
    assert_ne!(replacement, issued);
    tb.apply_host_frame(&mut h, seq, &replacement).unwrap();
    // C quite correctly refuses to execute 299 twice.
    assert!(c.step_frame(&mut buf).unwrap().is_none());
    let (seq, frame) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &frame).unwrap();
    tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    assert_eq!(tb.next_seq, tc.next_seq);
    assert_eq!(tb.phase(), tc.phase());
    assert_eq!(tb.meta.profiles[2].gold, 60);
    assert_eq!(tc.meta.profiles[2].gold, 60 - Boots1.def().cost);
    assert!(tb.world.players[2].items.is_empty());
    assert_eq!(tc.world.players[2].items, [Boots1]);
    assert!(tb.save() != tc.save());
}

#[test]
fn later_resync_cannot_erase_an_already_observed_last_tick_purchase() {
    for resume in [301, 480, 481, 500] {
        let Cut {
            b,
            mut c,
            mut tb,
            mut tc,
            opening,
            post,
            ..
        } = cut(false, true);
        let mut buf = vec![0; 256 * 1024];
        tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        let mut h = promote_b(b, &tb, &opening);
        c.retarget_host(peer(200));
        while h.next_seq() < resume {
            let (seq, frame) = h.try_emit().unwrap();
            tb.apply_host_frame(&mut h, seq, &frame).unwrap();
        }
        // The reply has the right sender, roster, cursors and round, but
        // B has reconstructed the cutoff without C's already-applied order.
        c.send_reconnect_req(300).unwrap();
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        assert!(
            !tc.poll_rejoin(&mut c, &opening, 200, &mut buf).unwrap(),
            "accepted conflicting recovery at {resume}"
        );
        assert!(tc.save() == post);
        assert_eq!(c.expect_seq(), 300);
    }
}

#[test]
fn correct_successor_can_restore_a_missed_cutoff_or_continue_into_moving_physics() {
    for c_received in [false, true] {
        for resume in [300, 301, 480, 481, 500] {
            let Cut {
                mut b,
                mut c,
                mut tb,
                mut tc,
                opening,
                post,
                ..
            } = cut(true, c_received);
            let mut buf = vec![0; 256 * 1024];
            tb.apply_frame(299, &b.step_frame(&mut buf).unwrap().unwrap())
                .unwrap();
            assert!(tb.save() == post);
            if c_received {
                tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
                    .unwrap();
            }
            let mut h = promote_b(b, &tb, &opening);
            c.retarget_host(peer(200));
            while h.next_seq() < resume {
                if h.next_seq() == 480 {
                    h.set_local_input(Some(
                        Action::Battle {
                            round: 1,
                            input: crate::PlayerInput {
                                set_target: Some(crate::Vec2::ZERO),
                                ..Default::default()
                            },
                        }
                        .encode(),
                    ));
                }
                let (seq, frame) = h.try_emit().unwrap();
                tb.apply_host_frame(&mut h, seq, &frame).unwrap();
            }
            c.send_reconnect_req(300).unwrap();
            tb.poll_host(&mut h, &opening, &mut buf).unwrap();
            assert!(tc.poll_rejoin(&mut c, &opening, 200, &mut buf).unwrap());
            assert!(tc.save() == tb.save());
            assert_eq!(tc.meta.profiles[2].gold, 60 - Boots1.def().cost);
            assert_eq!(c.expect_seq(), resume);
            assert_eq!(c.pending_len(), 0);
            assert!(c.step_frame(&mut buf).unwrap().is_none());
        }
    }
}

fn elected() -> LobbyView<'static> {
    LobbyView {
        lobby: 900,
        owner: 200,
        members: &[200, 300],
    }
}

#[test]
fn elected_owner_replaces_the_tail_exactly_once_then_both_step_through_battle() {
    for (delivered_b, delivered_c, delay) in [
        (false, true, 0),
        (false, true, 1),
        (false, true, 2),
        (false, true, 182),
        (true, true, 0),
        (true, false, 0),
        (false, false, 0),
    ] {
        let Cut {
            b,
            mut c,
            mut tb,
            mut tc,
            opening,
            issued,
            ..
        } = cut(delivered_b, delivered_c);
        let mut buf = vec![0; 256 * 1024];
        if delivered_c {
            tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
                .unwrap();
        }
        let mail = c.transport_ref().mail.clone();
        let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
        assert_eq!(h.next_seq(), 299 + u64::from(delivered_b));
        assert_eq!(h.online_ids(200), [200, 300]);
        // The proposal may arrive before Steam updates C's owner view.
        c.pump_frames(&mut buf).unwrap();
        let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
        assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
        for _ in 0..delay {
            let (seq, frame) = h.try_emit().unwrap();
            tb.apply_host_frame(&mut h, seq, &frame).unwrap();
        }
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (mut c, result) = wait.poll(elected(), &mut buf).unwrap().unwrap();
        let rollback = !delivered_b && delivered_c;
        assert_eq!(result.discarded, u64::from(rollback));
        assert_eq!(result.shop_changed, rollback);
        assert!(wait.poll(elected(), &mut buf).is_err());
        drop(wait);
        assert!(tb.save() == tc.save());
        assert_eq!(c.expect_seq(), h.next_seq());
        // Late old frames, even a valid 299, cannot buy the item a second time.
        mail.borrow_mut().get_mut(&peer(300)).unwrap().push_back((
            peer(100),
            Packet::Frame {
                seq: 299,
                entries: issued,
            }
            .encode(),
        ));
        while tb.next_seq < 600 {
            tb.poll_host(&mut h, &opening, &mut buf).unwrap();
            let (seq, frame) = h.try_emit().unwrap();
            tb.apply_host_frame(&mut h, seq, &frame).unwrap();
            let observed = c.step_frame(&mut buf).unwrap().unwrap();
            assert_eq!(observed, frame);
            tc.apply_frame(seq, &observed).unwrap();
            assert!(tb.save() == tc.save());
        }
        assert_eq!(
            tc.meta.profiles[2].gold,
            if delivered_b {
                60 - Boots1.def().cost
            } else {
                60
            }
        );
        assert_eq!(tc.world.players[2].items.contains(&Boots1), delivered_b);
        assert_eq!(c.pending_len(), 0);
    }
}

#[test]
fn sale_and_upgrade_rollback_restore_exact_prior_ledger_and_equipment() {
    for (first, last) in [
        (BuyItem(Boots1), SellItem(Boots1)),
        (BuyItem(Boots1), BuyItem(Boots2)),
        (
            Learn(S008),
            Upgrade {
                skill: S008,
                from_level: 1,
            },
        ),
    ] {
        let Cut {
            b,
            mut c,
            mut tb,
            mut tc,
            opening,
            ..
        } = transaction(true, false, true, Some(first), last);
        let mut buf = vec![0; 256 * 1024];
        tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        let before = tb.meta.profiles[2].clone();
        assert_ne!(before, tc.meta.profiles[2]);
        let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
        let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
        assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (mut c, change) = wait.poll(elected(), &mut buf).unwrap().unwrap();
        assert!(change.shop_changed);
        drop(wait);
        assert!(tb.save() == tc.save());
        let (seq, frame) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, seq, &frame).unwrap();
        tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        assert_eq!(tc.meta.profiles[2], before);
        assert_eq!(tc.world.players[2].items, before.items);
        assert!(tc.save() == tb.save());
    }
}

#[test]
fn losing_a_successor_keeps_slots_and_checks_the_departing_owner_until_install() {
    let mut buf = vec![0; 256 * 1024];
    let owner = || LobbyView { lobby: 900, owner: 300, members: &[100, 300] };
    let all_present = || LobbyView { members: &IDS, ..owner() };
    for returning in [false, true] {
        let (_, sides, states, opening) = trio();
        let [Side::Client(a), Side::Host(mut b), Side::Client(mut c)] =
            transfer(sides, &states, &opening, 1, &mut buf)
        else { unreachable!() };
        let [mut ta, mut tb, mut tc] = states;
        // A is still a participant. B owns the next authority frame. Only C applies it.
        let buy = Action::Shop { round: 1, command: BuyItem(Boots1) }.encode();
        c.send_input(&buy).unwrap();
        tb.poll_host(&mut b, &opening, &mut buf).unwrap();
        let (seq, frame) = b.try_emit().unwrap();
        tb.apply_host_frame(&mut b, seq, &frame).unwrap();
        tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap()).unwrap();
        assert_eq!(tc.meta.profiles[2].gold, 55);
        drop(b);
        let before = ta.save();
        let mut h = promote(c, &mut tc, &opening, owner(), &mut buf).unwrap();
        assert_eq!(h.participant_ids(300), IDS);
        assert_eq!(h.online_ids(300), [100, 300]);
        let mut wait = Waiting::begin(a, &mut ta, &opening, owner()).unwrap();
        assert!(wait.poll(owner(), &mut buf).unwrap().is_none());
        tc.poll_host(&mut h, &opening, &mut buf).unwrap();
        if returning {
            assert!(wait.poll(all_present(), &mut buf).is_err());
            drop(wait);
            assert!(ta.save() == before);
            continue;
        }
        let (mut a, change) = wait.poll(owner(), &mut buf).unwrap().unwrap();
        drop(wait);
        assert_eq!(change.discarded, 0);
        assert!(ta.save() == tc.save());
        a.send_input(&buy).unwrap();
        tc.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (seq, frame) = h.try_emit().unwrap();
        assert_eq!(frame[0], (0, buy));
        tc.apply_host_frame(&mut h, seq, &frame).unwrap();
        ta.apply_frame(seq, &a.step_frame(&mut buf).unwrap().unwrap()).unwrap();
        assert!(ta.save() == tc.save());
        assert_eq!(tc.meta.profiles.iter().map(|p| p.gold).collect::<Vec<_>>(), [55, 60, 55]);
    }
}

#[test]
fn original_owner_must_be_absent_and_new_owner_still_valid_at_install() {
    let mut buf = vec![0; 256 * 1024];
    for invalid in [
        LobbyView {
            members: &IDS,
            ..elected()
        },
        LobbyView {
            owner: 300,
            ..elected()
        },
        LobbyView {
            lobby: 899,
            ..elected()
        },
        LobbyView {
            owner: 999,
            members: &[200, 300, 999],
            ..elected()
        },
        LobbyView {
            owner: 0,
            ..elected()
        },
        LobbyView {
            members: &[300],
            ..elected()
        },
    ] {
        let Cut {
            b, mut tb, opening, ..
        } = cut(false, true);
        assert!(promote(b, &mut tb, &opening, invalid, &mut buf).is_err());
    }
    let Cut {
        b,
        mut c,
        mut tb,
        mut tc,
        opening,
        post,
        ..
    } = cut(false, true);
    tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
    assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    assert!(wait
        .poll(
            LobbyView {
                owner: 300,
                ..elected()
            },
            &mut buf
        )
        .is_err());
    drop(wait);
    assert!(tc.save() == post);
}

#[test]
fn invalid_recovery_never_commits_when_snapshot_or_barrier_is_wrong() {
    for case in 0..5 {
        let Cut {
            b,
            mut c,
            mut tb,
            mut tc,
            opening,
            post,
            ..
        } = cut(false, true);
        let mut buf = vec![0; 256 * 1024];
        tc.apply_frame(299, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        let mail = c.transport_ref().mail.clone();
        let _h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
        let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
        assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
        if case == 0 {
            tb.meta.profiles[2].score += 1;
        }
        let mut bytes = tb.recovery_bytes(&opening);
        if case == 1 {
            bytes[22 + 4] ^= 1;
        }
        let from = if case == 2 { peer(100) } else { peer(200) };
        for p in [
            Packet::Snapshot {
                world_bytes: bytes,
                seq: 299,
                your_index: if case == 3 { 1 } else { 2 },
            },
            Packet::Resync {
                seq: if case == 4 { 300 } else { 299 },
            },
        ] {
            mail.borrow_mut()
                .get_mut(&peer(300))
                .unwrap()
                .push_back((from, p.encode()));
        }
        assert!(!matches!(wait.poll(elected(), &mut buf), Ok(Some(_))));
        drop(wait);
        assert!(tc.save() == post);
    }
}

// A sends a real frame to C. Cut it only on the link to B, immediately
// before B would have observed a death, settlement, or next shopping cutoff.
#[derive(Clone, Copy, PartialEq)]
enum Edge {
    FirstDeath,
    Settlement,
    OneMovePerPlayer,
    SecondShop,
    Finished,
    FinalSnapshot,
}

fn combat_cut(edge: Edge, winner_move: Option<u64>) -> Cut {
    let (
        mail,
        [Side::Host(mut a), Side::Client(mut b), Side::Client(mut c)],
        [mut ta, mut tb, mut tc],
        opening,
    ) = trio()
    else {
        unreachable!()
    };
    let mut buf = vec![0; 256 * 1024];
    let mut moved = [false; 3];
    let issued = loop {
        assert!(ta.next_seq < 6000, "unreached fault boundary");
        let first_alive = ta.world.players[2].alive;
        let previous = ta.meta.round_placements.len();
        let last_order = ta.phase() == (Phase::Shopping { round: 2, left: 1 });
        if ta.phase() == Phase::Battle {
            if winner_move == Some(ta.next_seq) {
                a.set_local_input(Some(run_out(ta.meta.round, 0)));
            }
            let slot = if first_alive { 2 } else { 1 };
            if edge != Edge::OneMovePerPlayer || !moved[slot] {
                let client = if first_alive { &mut c } else { &mut b };
                client.send_input(&run_out(ta.meta.round, slot)).unwrap();
                moved[slot] = true;
            }
        } else if last_order {
            c.send_input(
                &Action::Shop {
                    round: 2,
                    command: BuyItem(Boots1),
                }
                .encode(),
            )
            .unwrap();
        }
        ta.poll_host(&mut a, &opening, &mut buf).unwrap();
        let (seq, entries) = a.try_emit().unwrap();
        ta.apply_host_frame(&mut a, seq, &entries).unwrap();
        tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        let cut_now = match edge {
            Edge::FirstDeath => first_alive && !ta.world.players[2].alive,
            Edge::Settlement | Edge::OneMovePerPlayer => previous != ta.meta.round_placements.len(),
            Edge::SecondShop => last_order,
            Edge::Finished | Edge::FinalSnapshot => ta.phase() == Phase::Finished,
        };
        if cut_now {
            if edge == Edge::FinalSnapshot {
                ta.publish_result(&mut a, &opening).unwrap();
                assert!(a.try_emit().is_none());
            }
            let mut mail = mail.borrow_mut();
            let inbox = mail.get_mut(&peer(200)).unwrap();
            let (from, data) = inbox.pop_front().unwrap();
            assert_eq!(from, peer(100));
            assert_eq!(
                Packet::decode(&data),
                Some(Packet::Frame {
                    seq,
                    entries: entries.clone()
                })
            );
            assert_eq!(inbox.len(), usize::from(edge == Edge::FinalSnapshot));
            break entries;
        }
        tb.apply_frame(seq, &b.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
    };
    drop(a);
    assert!(ta.save() == tc.save());
    assert_eq!(tb.next_seq + 1, tc.next_seq);
    Cut {
        b,
        c,
        tb,
        tc,
        opening,
        post: ta.save(),
        issued,
    }
}

fn combat_edge(edge: Edge) {
    let Cut {
        b,
        c,
        mut tb,
        mut tc,
        opening,
        post,
        ..
    } = combat_cut(edge, None);
    let ta = Timeline::restore(&post).unwrap();
    let mut buf = vec![0; 256 * 1024];
    let before = tb.save();
    let old = tc.save();
    let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    assert!(tb.save() == before);
    if edge == Edge::Finished {
        assert_eq!(tc.phase(), Phase::Finished);
        assert!(Waiting::begin(c, &mut tc, &opening, elected()).is_err());
        assert!(tc.save() == old);
        return;
    }
    let mut waiting = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
    assert!(waiting.poll(elected(), &mut buf).unwrap().is_none());
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    let (mut c, change) = waiting.poll(elected(), &mut buf).unwrap().unwrap();
    drop(waiting);
    assert!(tc.save() == before);
    assert_eq!(change.discarded, 1);
    assert_eq!(change.shop_changed, edge == Edge::SecondShop);
    if edge == Edge::SecondShop {
        assert_eq!(tc.phase(), Phase::Shopping { round: 2, left: 1 });
        assert_eq!(ta.world.players[2].items, [Boots1]);
        assert!(tc.meta.profiles[2].items.is_empty());
    } else {
        assert_eq!(tc.phase(), Phase::Battle);
        if edge == Edge::Settlement {
            assert!(tc.meta.round_placements.is_empty());
            assert_eq!(tc.meta.profiles[0].score, 0);
            assert!(tc.meta.profiles.iter().all(|p| p.gold == 60));
            assert!(tc.world.players[1].alive && !ta.world.players[1].alive);
        } else {
            assert!(tc.world.players[2].alive && !ta.world.players[2].alive);
        }
    }
    // Finish the first round on the new authority, or cross round two's cutoff.
    let fork = tb.next_seq;
    loop {
        assert!(tb.next_seq < fork + 1800);
        if tb.phase() == Phase::Battle {
            if tb.world.players[2].alive {
                c.send_input(&run_out(1, 2)).unwrap();
            } else {
                h.set_local_input(Some(run_out(1, 1)));
            }
        }
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (seq, frame) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, seq, &frame).unwrap();
        tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        assert!(tb.save() == tc.save());
        if tc.meta.round_placements.len() == 1 {
            break;
        }
    }
    assert_eq!(tc.meta.round_placements[0][0], 0);
    assert_eq!(tc.meta.profiles[0].score, 1);
    assert!(tc.meta.profiles.iter().all(|p| p.gold == 70));
    assert!(tc.world.players[2].items.is_empty());
}

#[test]
fn unscored_death_can_roll_back_then_settles_once() {
    combat_edge(Edge::FirstDeath);
}
#[test]
fn immediate_reply_rolls_back_the_round_award_and_pays_once_on_resettlement() {
    combat_edge(Edge::Settlement);
}
#[test]
fn late_reply_includes_the_successors_purchase_without_replaying_either_award() {
    let Cut {
        b,
        c,
        mut tb,
        mut tc,
        opening,
        post,
        issued,
    } = combat_cut(Edge::OneMovePerPlayer, None);
    let mut buf = vec![0; 256 * 1024];
    let fork = tb.next_seq;
    assert_eq!(fork, SETTLEMENT_TICK);
    let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    let mut waiting = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
    // B keeps producing while C's request is in transit.
    assert!(waiting.poll(elected(), &mut buf).unwrap().is_none());
    assert!(waiting.poll(elected(), &mut buf).unwrap().is_none());
    assert!(tb.meta.round_placements.is_empty());
    let (seq, frame) = h.try_emit().unwrap();
    assert_ne!(frame, issued);
    tb.apply_host_frame(&mut h, seq, &frame).unwrap();
    assert!(tb.save() == post);
    assert!(waiting.poll(elected(), &mut buf).unwrap().is_none());
    // The successor shops immediately. Its first shop tick is already past
    // the old 60-frame history by the time C requests a snapshot.
    h.set_local_input(Some(
        Action::Shop {
            round: 2,
            command: BuyItem(Boots1),
        }
        .encode(),
    ));
    for _ in 0..68 {
        let (n, entries) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, n, &entries).unwrap();
    }
    assert_eq!(tb.meta.profiles[1].gold, 65);
    assert!(waiting.poll(elected(), &mut buf).unwrap().is_none());
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    let (mut c, change) = waiting.poll(elected(), &mut buf).unwrap().unwrap();
    drop(waiting);
    assert_eq!(
        (change.fork, change.discarded, change.shop_changed),
        (fork, 1, false)
    );
    assert!(change.replaced_settlement);
    assert!(tb.save() == tc.save());
    assert_eq!(c.expect_seq(), h.next_seq());
    while tb.next_seq <= tb.battle_seq {
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (n, entries) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, n, &entries).unwrap();
        tc.apply_frame(n, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        assert!(tb.save() == tc.save());
    }
    assert_eq!(tc.meta.round_placements.len(), 1);
    assert_eq!(tc.meta.profiles[0].score, 1);
    assert_eq!(tc.meta.profiles[0].gold, 70);
    assert_eq!(tc.meta.profiles[1].gold, 65);
    assert_eq!(tc.world.players[1].items, [Boots1]);
}

#[test]
fn winner_motion_from_the_old_terminal_tick_is_replaced_with_the_new_world() {
    let fork = combat_cut(Edge::Settlement, None).tb.next_seq;
    let Cut {
        b,
        c,
        mut tb,
        mut tc,
        opening,
        post,
        ..
    } = combat_cut(Edge::Settlement, Some(fork));
    assert_eq!(tb.next_seq, fork);
    let mut buf = vec![0; 256 * 1024];
    let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    let (seq, entries) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &entries).unwrap();
    assert_eq!(tb.meta.round_placements, tc.meta.round_placements);
    assert_eq!(tb.meta.profiles, tc.meta.profiles);
    assert_ne!(tb.world.players[0].pos, tc.world.players[0].pos);
    let (seq, entries) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &entries).unwrap();
    let mut waiting = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
    assert!(waiting.poll(elected(), &mut buf).unwrap().is_none());
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    let (_, change) = waiting.poll(elected(), &mut buf).unwrap().unwrap();
    assert!(change.replaced_settlement);
    drop(waiting);
    assert!(tc.save() != post);
    assert!(tc.save() == tb.save());
}

#[test]
fn a_complete_snapshot_does_not_depend_on_prior_individual_shop_frames() {
    for lost in [0, 1, 2] {
        let Cut {
            b,
            c,
            mut tb,
            mut tc,
            opening,
            post,
            ..
        } = combat_cut(Edge::Settlement, None);
        let mut buf = vec![0; 256 * 1024];
        let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
        let mail = c.transport_ref().mail.clone();
        let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
        assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
        for _ in 0..4 {
            let (seq, entries) = h.try_emit().unwrap();
            tb.apply_host_frame(&mut h, seq, &entries).unwrap();
        }
        let missing = post.next_seq + lost;
        // Even an identical packet supplied by the old owner cannot fill this gap.
        for (from, data) in mail.borrow_mut().get_mut(&peer(300)).unwrap() {
            if matches!(Packet::decode(data), Some(Packet::Frame {seq, ..}) if seq==missing) {
                *from = peer(100);
            }
        }
        assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (c, change) = wait.poll(elected(), &mut buf).unwrap().unwrap();
        assert!(change.replaced_settlement);
        assert_eq!(c.expect_seq(), tb.next_seq);
        assert!(wait.poll(elected(), &mut buf).is_err());
        drop(wait);
        assert!(tc.save() == tb.save());
    }
}

#[test]
fn successor_cannot_reprice_the_reward_even_with_identical_placements() {
    let Cut {
        b,
        c,
        mut tb,
        mut tc,
        opening,
        post,
        ..
    } = combat_cut(Edge::Settlement, None);
    let mut buf = vec![0; 256 * 1024];
    let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    for _ in 0..2 {
        let (seq, entries) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, seq, &entries).unwrap();
    }
    tb.meta.profiles[1].gold += 1;
    let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
    assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    assert!(matches!(
        wait.poll(elected(), &mut buf),
        Err(FrameError::InvalidRecovery)
    ));
    drop(wait);
    assert!(tc.save() == post);
}
#[test]
fn second_shop_rollback_keeps_the_first_award_exactly_once() {
    combat_edge(Edge::SecondShop);
}

#[test]
fn losing_the_last_tick_and_subsequent_orders_keeps_the_sixty_frame_limit() {
    for count in [1, 59, 60] {
        let Cut {
            b,
            mut c,
            mut tb,
            mut tc,
            opening,
            ..
        } = combat_cut(Edge::Settlement, None);
        let mut buf = vec![0; 256 * 1024];
        let before = tb.save();
        let mail = c.transport_ref().mail.clone();
        for i in 0..count {
            let seq = tc.next_seq;
            let mut entries: FrameData = (0..3).map(|i| (i, Action::Idle.encode())).collect();
            if i == 0 {
                entries[2].1 = Action::Shop {
                    round: 2,
                    command: BuyItem(Boots1),
                }
                .encode();
            }
            mail.borrow_mut()
                .get_mut(&peer(300))
                .unwrap()
                .push_back((peer(100), Packet::Frame { seq, entries }.encode()));
            tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
                .unwrap();
        }
        let bought = tc.save();
        assert_eq!(tc.meta.profiles[2].gold, 65);
        assert_eq!(tc.meta.profiles[2].items, [Boots1]);
        let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
        let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
        if count == 60 {
            assert!(matches!(
                wait.poll(elected(), &mut buf),
                Err(FrameError::InvalidRecovery)
            ));
            drop(wait);
            assert!(tc.save() == bought);
            continue;
        }
        assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
        tb.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (mut c, change) = wait.poll(elected(), &mut buf).unwrap().unwrap();
        drop(wait);
        assert_eq!(change.discarded, count + 1);
        assert!(change.shop_changed);
        assert!(tc.save() == before);
        assert_eq!(tc.phase(), Phase::Battle);
        assert_eq!(tc.meta.profiles[2].gold, 60);
        assert!(tc.meta.profiles[2].items.is_empty());
        let (n, frame) = h.try_emit().unwrap();
        tb.apply_host_frame(&mut h, n, &frame).unwrap();
        tc.apply_frame(n, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        assert!(tc.save() == tb.save());
        assert_eq!(tc.meta.profiles[2].gold, 70);
        assert_eq!(tc.meta.round_placements.len(), 1);
    }
}
#[test]
fn one_missing_final_frame_cannot_reopen_a_finished_match() {
    combat_edge(Edge::Finished);
}

#[test]
fn a_peer_still_fighting_can_receive_the_successors_already_settled_state() {
    let Cut {
        mut b,
        mut tb,
        tc,
        opening,
        ..
    } = combat_cut(Edge::Settlement, None);
    let fork = tb.next_seq - 1;
    assert_eq!(tb.phase(), Phase::Battle);
    let mail = b.transport_ref().mail.clone();
    let owner = || LobbyView {
        owner: 300,
        ..elected()
    };
    b.cache_takeover(peer(300), fork, vec![100, 200, 300]);
    let mut buf = vec![0; 256 * 1024];
    let mut wait = Waiting::begin(b, &mut tb, &opening, owner()).unwrap();
    assert!(wait.poll(owner(), &mut buf).unwrap().is_none());
    for p in [
        Packet::Snapshot {
            world_bytes: tc.recovery_bytes(&opening),
            seq: tc.next_seq,
            your_index: 1,
        },
        Packet::Resync { seq: tc.next_seq },
    ] {
        mail.borrow_mut()
            .get_mut(&peer(200))
            .unwrap()
            .push_back((peer(300), p.encode()));
    }
    let (_, change) = wait.poll(owner(), &mut buf).unwrap().unwrap();
    drop(wait);
    assert_eq!(change.discarded, 1);
    assert!(!change.shop_changed);
    assert!(tb.save() == tc.save());
}

#[test]
fn a_newer_invalid_terminal_snapshot_cannot_finish_the_successors_match() {
    let Cut {
        b, mut tb, opening, ..
    } = combat_cut(Edge::FinalSnapshot, None);
    let before = tb.save();
    let mail = b.transport_ref().mail.clone();
    {
        let mut queues = mail.borrow_mut();
        let (_, data) = queues.get_mut(&peer(200)).unwrap().front_mut().unwrap();
        let Packet::Snapshot {
            mut world_bytes,
            seq,
            your_index,
        } = Packet::decode(data).unwrap()
        else {
            unreachable!()
        };
        world_bytes[22] ^= 1; // different opening, valid packet envelope
        *data = Packet::Snapshot {
            world_bytes,
            seq,
            your_index,
        }
        .encode();
    }
    assert!(matches!(
        promote(b, &mut tb, &opening, elected(), &mut vec![0; 256 * 1024]),
        Err(FrameError::InvalidRecovery)
    ));
    assert!(tb.save() == before);
}

#[test]
fn old_owner_leaves_after_final_snapshot_without_delivering_the_frame() {
    let Cut {
        b,
        mut tb,
        opening,
        post,
        ..
    } = combat_cut(Edge::FinalSnapshot, None);
    let mut buf = vec![0; 256 * 1024];
    let mut successor = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    assert_eq!(tb.phase(), Phase::Finished);
    assert!(tb.save() == post);
    assert_eq!(successor.next_seq(), post.next_seq);
    assert!(successor.try_emit().is_none());
    assert_eq!(
        successor.current_snapshot(),
        Some(&(tb.recovery_bytes(&opening), post.next_seq))
    );
}

#[test]
fn finished_survivor_only_serves_the_committed_result_to_a_peer_missing_both_packets() {
    let Cut {
        b,
        c,
        mut tb,
        mut tc,
        opening,
        post,
        ..
    } = combat_cut(Edge::Finished, None);
    let mut buf = vec![0; 256 * 1024];
    let owner = || LobbyView {
        owner: 300,
        ..elected()
    };
    let mut h = promote(c, &mut tc, &opening, owner(), &mut buf).unwrap();
    let mut wait = Waiting::begin(b, &mut tb, &opening, owner()).unwrap();
    assert!(wait.poll(owner(), &mut buf).unwrap().is_none());
    h.poll(&mut buf);
    let (b, change) = wait.poll(owner(), &mut buf).unwrap().unwrap();
    drop(wait);
    assert_eq!(change.discarded, 0);
    assert!(tc.save() == post && tb.save() == post);
    assert_eq!(b.expect_seq(), post.next_seq);
    assert!(h.try_emit().is_none());
    assert_eq!(h.next_seq(), post.next_seq);
    assert_eq!(tc.apply(tc.next_seq, &[]), Err(FrameError::Finished));
    assert!(tc.save() == post);
}

#[test]
fn rollback_restores_pending_kill_streak_and_damage_before_one_new_settlement() {
    let (
        _,
        [Side::Host(mut a), Side::Client(mut b), Side::Client(mut c)],
        [mut ta, mut tb, mut tc],
        opening,
    ) = trio()
    else {
        unreachable!()
    };
    let mut buf = vec![0; 256 * 1024];
    while ta.next_seq < 480 {
        let (seq, frame) = a.try_emit().unwrap();
        ta.apply_host_frame(&mut a, seq, &frame).unwrap();
        for (t, client) in [(&mut tb, &mut b), (&mut tc, &mut c)] {
            t.apply_frame(seq, &client.step_frame(&mut buf).unwrap().unwrap())
                .unwrap();
        }
    }
    // Controlled health and attribution, then actual lava deaths on distinct ticks.
    for t in [&mut ta, &mut tb, &mut tc] {
        t.world.obstacles.clear();
        t.world.ice.clear();
        t.world.players[0].pos = crate::Vec2::ZERO;
        t.world.players[1].pos = crate::Vec2::new(crate::Fix64::from_num(120), crate::Fix64::ZERO);
        t.world.players[2].pos = crate::Vec2::new(crate::Fix64::from_num(1800), crate::Fix64::ZERO);
        t.world.players[2].hp = crate::Fix64::from_num(0.1);
        t.world.players[2].last_hit_by = Some(0);
        t.meta.profiles[2].current_streak = 4;
        t.world.damage_matrix[0][2] = crate::Fix64::from_num(12);
    }
    let (seq, frame) = a.try_emit().unwrap();
    ta.apply_host_frame(&mut a, seq, &frame).unwrap();
    for (t, client) in [(&mut tb, &mut b), (&mut tc, &mut c)] {
        t.apply_frame(seq, &client.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
    }
    for t in [&mut ta, &mut tb, &mut tc] {
        assert_eq!(t.world.alive_count(), 2);
        t.world.players[1].pos = crate::Vec2::new(crate::Fix64::from_num(1800), crate::Fix64::ZERO);
        t.world.players[1].hp = crate::Fix64::from_num(0.1);
    }
    let before = tb.save();
    let (seq, frame) = a.try_emit().unwrap();
    ta.apply_host_frame(&mut a, seq, &frame).unwrap();
    tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    drop(a);
    let (_, raw) = b
        .transport_ref()
        .mail
        .borrow_mut()
        .get_mut(&peer(200))
        .unwrap()
        .pop_front()
        .unwrap();
    assert_eq!(
        Packet::decode(&raw),
        Some(Packet::Frame {
            seq,
            entries: frame
        })
    );
    let paid = tc.save();
    assert!(ta.save() == paid);
    assert!(tc.meta.first_blood_taken);
    assert_eq!(tc.meta.profiles[2].current_streak, 0);
    assert_eq!(tc.meta.profiles[0].total_kills, 1);
    assert!(tc.meta.profiles[0].total_damage >= 12.);
    let mut h = promote(b, &mut tb, &opening, elected(), &mut buf).unwrap();
    let mut wait = Waiting::begin(c, &mut tc, &opening, elected()).unwrap();
    assert!(wait.poll(elected(), &mut buf).unwrap().is_none());
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    let (mut c, change) = wait.poll(elected(), &mut buf).unwrap().unwrap();
    drop(wait);
    assert!(change.replaced_settlement);
    assert!(tc.save() == before);
    assert_eq!(tc.meta.profiles[2].current_streak, 4);
    assert!(!tc.meta.first_blood_taken);
    let (seq, frame) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &frame).unwrap();
    tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    assert!(tb.save() == paid && tc.save() == paid);
    assert!(tc.world.take_kills().is_empty());
    assert_eq!(tc.meta.round_placements.len(), 1);
}
