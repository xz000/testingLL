use super::super::tests::{commit, ready, room, setup};
use super::*;
use crate::shop_input::Offers;
use game_core::{
    skill::SkillId::S008,
    world_ser::{pack_snapshot, world_to_bytes},
};

pub(super) fn setup_nodes() -> (
    net::HostLockstep<crate::steam::test_wire::MemoryTransport>,
    [net::ClientLockstep<crate::steam::test_wire::MemoryTransport>; 2],
    [Started; 3],
) {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut buf = [0u8; 4096];
    let (seq, frame) = commit(&mut host, &setup());
    let a = Started::apply(900, 100, 100, seq, &frame).unwrap();
    let mut start = |cli: &mut ClientLockstep<_>, me| {
        // This exact inbox read precedes the unified opening in the room UI.
        assert!(!cli.recv_room_inbox(&mut buf).unwrap().0);
        assert!(accept_opening(cli, 900, 0, me, &mut buf).unwrap().is_none());
        assert_eq!(cli.expect_seq(), 0);
        accept_opening(cli, 900, 100, me, &mut buf)
            .unwrap()
            .unwrap()
    };
    let bs = start(&mut b, 200);
    let cs = start(&mut c, 300);
    (host, [b, c], [a, bs, cs])
}

#[test]
fn handoff_uses_new_slots_and_only_a_full_room_starts_automatically() {
    use crate::steam::room_edit::{room_capacity, waiting_table};

    for limit in [2, 4] {
        let (_, _old, b, mut c) = room();
        let table = waiting_table(200, 200, vec![300, 200]).unwrap();
        let mut host = HostLockstep::new(b.into_transport(), room_capacity(limit, table.total_players()), true);
        let mut record = setup();
        record.players = table.identities_in_order().into_iter().map(|(_, id)| id.0).collect();
        assert_eq!(record.players, [200, 300]);
        host.set_client_identities(&[Some(300)]);
        let rules = record.rules.to_meta_string();
        let mut gate = Gate::default();
        let mut buf = [0; 4096];
        c.retarget_host(net::Peer::Steam { id: 200, conn: None });
        // C's old slot 2 cannot stand in for the new slot 1.
        c.send_room_ready(true, Some(&rules)).unwrap();
        host.poll_ready_room(&mut buf, &rules);
        assert!(!host.ready_for_opening(&record.players));
        for _ in 0..24 {
            assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
        }
        c.set_my_index(1);
        c.send_room_ready(true, Some(&rules)).unwrap();
        host.poll_ready_room(&mut buf, &rules);
        assert!(host.ready_for_opening(&record.players));
        if limit == 4 {
            for _ in 0..24 {
                assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
            }
            assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
        }
        for i in 0..19 {
            assert!(gate.tick_room(&mut host, &record, true, limit == 4 && i == 0, 0.25).is_none());
        }
        let (seq, frame) = gate.tick_room(&mut host, &record, true, false, 0.25).unwrap();
        assert_eq!(Started::apply(900, 200, 300, seq, &frame).unwrap().players, record.players);
        assert_eq!(host.next_seq(), 1);
    }
}

#[test]
fn last_tick_arrival_cancels_the_underfull_start_even_before_the_guest_sends_ready() {
    let (_, mut host, mut b, mut c) = room();
    let mut record = setup();
    record.players.pop();
    let rules = record.rules.to_meta_string();
    let mut buf = [0; 4096];
    host.set_client_identities(&[Some(200)]);
    b.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    let mut gate = Gate::default();
    assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    for i in 0..19 {
        assert!(gate.tick_room(&mut host, &record, true, i == 0, 0.25).is_none());
    }
    assert_eq!(gate.countdown.remaining, 0.25);

    // Steam's fresh member list can precede both the slot refresh and C's first packet.
    record.players.push(300);
    assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    assert!(gate.cancelled && gate.countdown.pending.is_none());
    host.set_client_identities(&[Some(200), Some(300)]);
    for _ in 0..24 {
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    }
    assert_eq!(host.next_seq(), 0);
    c.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    for _ in 0..19 {
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    }
    let (seq, frame) = gate.tick_room(&mut host, &record, true, false, 0.25).unwrap();
    assert_eq!(Started::apply(900, 100, 300, seq, &frame).unwrap().players, record.players);
    assert_eq!(host.next_seq(), 1);
}

#[test]
fn underfull_start_is_cancelled_when_a_ready_player_leaves() {
    // Four seats, three ready. The same two clients would still pass the
    // final ready check after slot 2 leaves, but the host confirmed three.
    for steps in [1, 12, 19] {
        let (_, host, mut b, mut c) = room();
        let mut host = HostLockstep::new(host.into_transport(), 4, true);
        host.set_client_identities(&[Some(200), Some(300)]);
        ready(&mut host, &mut b, &mut c);
        let mut record = setup();
        let mut gate = Gate::default();
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
        assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
        for i in 0..steps {
            assert!(gate.tick_room(&mut host, &record, true, i == 0, 0.25).is_none());
        }
        assert!(gate.countdown.pending.is_some());
        record.players.pop();
        host.set_client_identities(&[Some(200)]);
        assert!(host.ready_for_opening(&record.players));
        for _ in 0..28 {
            assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
        }
        assert!(gate.cancelled);
        assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
        assert_eq!(gate.countdown.remaining, 0.0);
        assert_eq!(host.next_seq(), 0);
        for i in 0..19 {
            assert!(gate.tick_room(&mut host, &record, true, i == 0, 0.25).is_none());
        }
        assert!(!gate.cancelled);
        let (seq, frame) = gate.tick_room(&mut host, &record, true, false, 0.25).unwrap();
        assert_eq!(Started::apply(900, 100, 100, seq, &frame).unwrap().players, [100, 200]);
        assert!(accept_opening(&mut c, 900, 100, 300, &mut [0; 4096]).unwrap().is_none());
    }
}

#[test]
fn same_player_returning_between_polls_must_start_a_fresh_countdown() {
    let (_, mut host, mut b, mut c) = room();
    let record = setup();
    let rules = record.rules.to_meta_string();
    let mut gate = Gate::default();
    let mut buf = [0; 4096];
    b.send_room_ready(true, Some(&rules)).unwrap();
    c.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    for _ in 0..19 {
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    }
    assert_eq!(gate.countdown.remaining, 0.25);

    // The host never saw a smaller roster. Leave, the new client's initial
    // unready heartbeat and its next U all arrive in one reliable batch.
    let owner = b.host_peer();
    b.send_leave(200).unwrap();
    let mut back = ClientLockstep::new(b.into_transport(), 1, owner);
    back.send_room_ready(false, Some(&rules)).unwrap();
    back.send_room_ready(true, Some(&rules)).unwrap();
    host.set_client_identities(&[Some(200), Some(300)]);
    host.poll_ready_room(&mut buf, &rules);
    assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    assert!(gate.cancelled && gate.countdown.pending.is_none());
    assert!(host.client_ready(2));
    host.poll_ready_room(&mut buf, &rules);
    assert!(host.client_ready(1));
    for _ in 0..19 {
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    }
    assert_eq!(gate.tick_room(&mut host, &record, true, false, 0.25).unwrap().0, 0);
    back.recv_room_inbox(&mut buf).unwrap();
    assert_eq!(accept_opening(&mut back, 900, 100, 200, &mut buf).unwrap().unwrap().slot, 1);
}

#[test]
fn room_quit_cancels_last_tick_before_steam_removes_the_player() {
    let (_, mut host, mut b, mut c) = room();
    let mut record = setup();
    let rules = record.rules.to_meta_string();
    let mut gate = Gate::default();
    let mut buf = [0; 4096];
    b.send_room_ready(true, Some(&rules)).unwrap();
    c.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    for _ in 0..19 {
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    }
    assert_eq!(gate.countdown.remaining, 0.25);

    // B has already pressed Q. Steam still lists all three, and the previous
    // heartbeat is still fresh. Neither its slot nor its last vote may start a game.
    b.send_leave(200).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    assert!(!host.client_ready(1) && host.client_ready(2));
    assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    assert!(gate.cancelled && gate.countdown.pending.is_none());
    assert_eq!(host.next_seq(), 0);

    // Steam catches up. C moves to slot 1. A delayed second Leave from B must
    // not remove C or interrupt a newly confirmed two-player countdown.
    record.players.remove(1);
    host.set_client_identities(&[Some(300)]);
    c.set_my_index(1);
    c.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
    assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
    for i in 0..19 {
        assert!(gate.tick_room(&mut host, &record, true, i == 0, 0.25).is_none());
    }
    b.send_leave(200).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    let (seq, entries) = gate.tick_room(&mut host, &record, true, false, 0.25).unwrap();
    assert_eq!(Started::apply(900, 100, 100, seq, &entries).unwrap().players, [100, 300]);
    c.recv_room_inbox(&mut buf).unwrap();
    assert_eq!(accept_opening(&mut c, 900, 100, 300, &mut buf).unwrap().unwrap().slot, 1);
    assert!(!b.poll_room_activity(&mut buf).unwrap());
}

#[test]
fn room_quit_after_frame_zero_keeps_the_original_match_and_marks_only_that_guest_away() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let record = setup();
    commit(&mut host, &record);
    let mut buf = [0; 4096];
    b.send_leave(200).unwrap();
    host.poll(&mut buf);
    assert_eq!(host.next_seq(), 1);
    assert_eq!(host.participant_ids(100), record.players);
    assert_eq!(host.online_ids(100), [100, 300]);
    c.recv_room_inbox(&mut buf).unwrap();
    let start = accept_opening(&mut c, 900, 100, 300, &mut buf).unwrap().unwrap();
    assert_eq!(start.players, record.players);
    assert_eq!(start.slot, 2);
}

#[test]
fn room_vote_silence_cancels_without_evicting_and_resume_needs_a_full_timer() {
    use std::time::{Duration, Instant};
    let (_, mut host, mut b, mut c) = room();
    let record = setup();
    let rules = record.rules.to_meta_string();
    let mut gate = Gate::default();
    let start = Instant::now();
    let mut buf = [0; 4096];
    for i in 0..52 {
        // B stays in the Steam roster but only sends one vote, then resumes at 8s.
        if i == 0 || i >= 32 {
            b.send_room_ready(true, Some(&rules)).unwrap();
        }
        c.send_room_ready(true, Some(&rules)).unwrap();
        host.poll_ready_room_at(&mut buf, &rules, start + Duration::from_millis(i * 250));
        // Opening switches to Shop(1) and clears the room input buffers.
        assert_eq!(host.present_clients_count(), 2);
        assert_eq!(host.connected_clients_count(), 2);
        assert!(host.client_ready(2));
        assert_eq!(host.client_ready(1), !(12..32).contains(&i), "tick {i}");
        let frame = gate.tick_room(&mut host, &record, true, false, 0.25);
        assert_eq!(gate.cancelled, (12..32).contains(&i));
        assert_eq!(frame.map(|f| f.0), (i == 51).then_some(0));
    }
}

#[test]
fn room_vote_batched_cancel_and_ready_cannot_reuse_timer_or_confirmation() {
    for full in [false, true] {
        let (_, mut host, mut b, mut c) = room();
        let mut record = setup();
        let rules = record.rules.to_meta_string();
        let mut gate = Gate::default();
        let mut buf = [0; 4096];
        if full {
            c.send_room_ready(true, Some(&rules)).unwrap();
        } else {
            record.players.pop();
            host.set_client_identities(&[Some(200)]);
        }
        b.send_room_ready(true, Some(&rules)).unwrap();
        host.poll_ready_room(&mut buf, &rules);
        if !full {
            gate.tick_room(&mut host, &record, true, false, 0.25);
        }
        for i in 0..19 {
            assert!(gate.tick_room(&mut host, &record, true, !full && i == 0, 0.25).is_none());
        }
        b.send_room_ready(false, Some(&rules)).unwrap();
        b.send_room_ready(true, Some(&rules)).unwrap();
        host.poll_ready_room(&mut buf, &rules);
        assert!(gate.tick_room(&mut host, &record, true, false, 0.25).is_none());
        assert!(gate.cancelled && gate.countdown.pending.is_none());
        host.broadcast_roster_ready(true, 0);
        let (_, roster) = b.recv_room_inbox(&mut buf).unwrap();
        assert!(roster.unwrap().0.contains(&(1, false)));
        // Retain the final true even when the next poll reads no packet.
        host.poll_ready_room(&mut buf, &rules);
        assert!(host.client_ready(1));
        if !full {
            gate.tick_room(&mut host, &record, true, false, 0.25);
            assert!(gate.countdown.pending.is_none());
            assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
        }
        for i in 0..20 {
            let frame = gate.tick_room(&mut host, &record, true, !full && i == 0, 0.25);
            assert_eq!(frame.map(|f| f.0), (i == 19).then_some(0));
        }
    }
}

#[test]
fn room_vote_expiry_on_resume_rejects_an_old_enter_and_unrelated_input() {
    use std::time::{Duration, Instant};
    let (_, mut host, mut b, _) = room();
    let mut record = setup();
    record.players.pop();
    host.set_client_identities(&[Some(200)]);
    let rules = record.rules.to_meta_string();
    let mut buf = [0; 4096];
    let mut gate = Gate::default();
    let start = Instant::now();
    b.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room_at(&mut buf, &rules, start);
    gate.tick_room(&mut host, &record, true, false, 0.1);
    assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
    b.send_ready_state(true).unwrap();
    b.send_input(&[0; 12]).unwrap();
    host.poll_ready_room_at(&mut buf, &rules, start + Duration::from_millis(2999));
    assert!(host.client_ready(1));
    // The first packet after a long gap arrives on the same tick as Enter.
    b.send_room_ready(true, Some(&rules)).unwrap();
    let now = start + Duration::from_secs(3);
    host.poll_ready_room_at(&mut buf, &rules, now);
    gate.tick_room(&mut host, &record, true, true, 0.1);
    assert!(gate.cancelled && gate.countdown.pending.is_none() && gate.countdown.offered.is_none());
    host.poll_ready_room_at(&mut buf, &rules, now);
    gate.tick_room(&mut host, &record, true, false, 0.1);
    assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
    assert!(gate.countdown.pending.is_none());
    assert_eq!(host.next_seq(), 0);
}

#[test]
fn room_vote_full_countdown_resets_on_coalesced_rosters_only_once() {
    let (_, mut host, mut b, mut c) = room();
    let rules = setup().rules.to_meta_string();
    let mut buf = [0; 4096];
    c.send_room_ready(true, Some(&rules)).unwrap();
    for (votes, reset) in [(&[true, true][..], false), (&[false, true][..], true), (&[true][..], false)] {
        for &vote in votes {
            b.send_room_ready(vote, Some(&rules)).unwrap();
            host.poll_ready_room(&mut buf, &rules);
            host.broadcast_roster_ready(true, 0);
        }
        // The UI may see only the final all-ready snapshot, even while locked.
        assert!(c.poll_room_activity(&mut buf).unwrap());
        let (_, roster) = c.recv_room_inbox(&mut buf).unwrap();
        assert!(roster.unwrap().0.iter().all(|(_, r)| *r));
        assert_eq!(c.take_roster_interruption(), reset);
        assert!(!c.take_roster_interruption());
    }
}

#[test]
fn confirmation_does_not_follow_a_same_slot_replacement_or_an_edit() {
    let (_, mut host, mut b, mut c) = room();
    let mut record = setup();
    record.players.pop();
    host.set_client_identities(&[Some(200)]);
    let rules = record.rules.to_meta_string();
    b.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut [0; 4096], &rules);
    let mut gate = Gate::default();
    gate.tick_room(&mut host, &record, true, false, 0.25);
    assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
    // The old button is clicked in the very update that sees a new occupant.
    record.players[1] = 300;
    host.set_client_identities(&[Some(300)]);
    c.set_my_index(1);
    c.send_room_ready(true, Some(&rules)).unwrap();
    host.poll_ready_room(&mut [0; 4096], &rules);
    gate.tick_room(&mut host, &record, true, true, 0.25);
    assert!(gate.cancelled && gate.countdown.pending.is_none());
    assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
    record.rules.starting_gold = 77;
    let new_rules = record.rules.to_meta_string();
    c.send_room_ready(true, Some(&new_rules)).unwrap();
    host.poll_ready_room(&mut [0; 4096], &new_rules);
    gate.tick_room(&mut host, &record, true, true, 0.25);
    assert!(gate.cancelled && gate.countdown.pending.is_none());
    assert_eq!(gate.countdown.offered.as_ref(), Some(&record));
    gate.tick_room(&mut host, &record, true, true, 0.25);
    assert_eq!(gate.countdown.pending.as_ref(), Some(&record));
    c.send_room_ready(false, Some(&new_rules)).unwrap();
    host.poll_ready_room(&mut [0; 4096], &new_rules);
    gate.tick_room(&mut host, &record, true, false, 0.25);
    assert!(gate.cancelled && gate.countdown.pending.is_none() && gate.countdown.offered.is_none());
    assert_eq!(host.next_seq(), 0);
}

#[test]
fn layout_seed_is_stable_through_cancel_and_fresh_after_install_or_room_change() {
    let mut gate = Gate::default();
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut record = setup();
    let mut draws = [0, 71, 82].into_iter();
    let mut draw = || draws.next().ok_or("unexpected draw");
    for i in 0..=25 {
        record.seed = gate.seed_for(record.lobby, &mut draw).unwrap();
        assert_eq!(record.seed, 0); // all 64 bits, including zero, are legal
        let frame = gate.countdown.tick(&mut host, &record, i != 5, false, 0.25);
        if i < 25 {
            assert!(frame.is_none());
        } else {
            let (seq, entries) = frame.unwrap();
            let start = Started::apply(900, 100, 100, seq, &entries).unwrap();
            assert_eq!(start.timeline.world.round_seed, 0);
        }
    }
    gate = Gate::default(); // install_unified retires the completed gate
    assert_eq!(gate.seed_for(900, &mut draw), Ok(71));
    assert_eq!(gate.seed_for(901, &mut draw), Ok(82));
    assert_eq!(gate.seed_for(901, &mut draw), Ok(82));
}

#[test]
fn layout_seed_failure_does_not_fall_back_to_an_old_room_or_a_constant() {
    let mut gate = Gate::default();
    assert_eq!(gate.seed_for(900, || Ok::<_, ()>(77)), Ok(77));
    assert_eq!(gate.seed_for(901, || Err("no entropy")), Err("no entropy"));
    assert_eq!(gate.seed_for(901, || Ok::<_, ()>(42)), Ok(42));
}

#[test]
fn layout_seed_survives_frame_zero_round_wrap_and_checkpoint_rejoin() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut record = setup();
    record.seed = u64::MAX;
    let (seq, entries) = commit(&mut host, &record);
    let mut a = Started::apply(900, 100, 100, seq, &entries).unwrap();
    let mut buf = [0; 4096];
    let mut bs = Started::poll(&mut b, 900, 100, 200, &mut buf).unwrap().unwrap();
    let mut cs = Started::poll(&mut c, 900, 100, 300, &mut buf).unwrap().unwrap();
    for node in [&mut a, &mut bs, &mut cs] {
        assert_eq!(node.committed, record.encode());
        assert_eq!(node.timeline.world.round_seed, u64::MAX);
        for s in 1..=480 {
            node.timeline.apply(s, &[]).unwrap();
        }
        assert_eq!(node.timeline.world.round_seed, 0);
    }
    assert!(a.timeline.save() == bs.timeline.save());
    assert!(a.timeline.save() == cs.timeline.save());
    let bytes = a.timeline.recovery_bytes(&a.committed);
    let restored = super::super::recovery::from_return(&a.committed, &bytes, a.timeline.next_seq).unwrap();
    assert_eq!(Opening::decode(&a.committed).unwrap().seed, u64::MAX);
    assert!(restored.save() == a.timeline.save());
}

#[test]
fn room_countdown_cannot_open_the_shop_before_frame_zero() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut buf = [0; 4096];
    for _ in 0..601 {
        host.broadcast_roster_ready(true, 0);
        assert!(b.recv_room_inbox(&mut buf).unwrap().1.is_some());
        assert!(accept_opening(&mut b, 900, 100, 200, &mut buf)
            .unwrap()
            .is_none());
    }
    assert_eq!(b.expect_seq(), 0);
    assert_eq!(b.frame_requests_sent(), 0);
    commit(&mut host, &setup());
    b.recv_room_inbox(&mut buf).unwrap();
    assert_eq!(
        accept_opening(&mut b, 900, 100, 200, &mut buf)
            .unwrap()
            .unwrap()
            .slot,
        1
    );
}

#[test]
fn published_match_without_frame_zero_cannot_reopen_the_waiting_room() {
    use std::time::Duration;
    let (mail, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut buf = [0; 4096];
    host.broadcast_roster_ready(true, 0);
    assert!(b.recv_room_inbox(&mut buf).unwrap().1.is_some());
    let mut clock = steam::room_time::RoomClock::default();
    let now = Duration::from_secs(5);
    clock.heard(now);
    commit(&mut host, &setup());
    let held = mail.borrow_mut().remove(&b.transport_ref().local()).unwrap();
    assert_eq!(held.len(), 1);
    c.recv_room_inbox(&mut buf).unwrap();
    assert_eq!(accept_opening(&mut c, 900, 100, 300, &mut buf).unwrap().unwrap().slot, 2);
    clock.note_match(now);
    b.recv_room_inbox(&mut buf).unwrap();
    assert_eq!((b.expect_seq(), b.pending_len()), (0, 0));
    let deadline = now + Duration::from_secs(4);
    assert!(!clock.begin_wait_if_silent(deadline), "B must not enter pregame owner election while C is in the shop");
    assert!(clock.opening_timed_out(deadline));

    // A real frame delivered on the deadline must still be checked first.
    mail.borrow_mut().insert(b.transport_ref().local(), held);
    b.recv_room_inbox(&mut buf).unwrap();
    assert_eq!(accept_opening(&mut b, 900, 100, 200, &mut buf).unwrap().unwrap().slot, 1);
    assert_eq!(b.expect_seq(), 1);
}

#[test]
fn delayed_frame_zero_cannot_open_under_a_replacement_owner() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    commit(&mut host, &setup());
    let mut buf = [0; 4096];
    for (cli, me) in [(&mut b, 200), (&mut c, 300)] {
        assert!(cli.poll_room_activity(&mut buf).unwrap());
        assert_eq!(cli.pending_len(), 1);
        assert!(matches!(accept_opening(cli, 900, 200, me, &mut buf), Err(FrameError::InvalidSetup)));
        assert_eq!(cli.expect_seq(), 0);
    }
}

#[test]
fn three_render_rates_sample_once_per_tick_not_once_per_catchup_step() {
    let (_, _, nodes) = setup_nodes();
    for (start, hz) in nodes.into_iter().zip([60, 144, 240]) {
        let (mut run, _, _, _, _) = Running::from_start(start);
        let sent = (0..hz * 10)
            .filter(|_| run.sample_due(1.0 / hz as f64))
            .count();
        assert!((599..=600).contains(&sent), "{hz}: {sent}");
        assert!(run.sample_due(0.25));
        for _ in 0..10 {
            assert!(!run.sample_due(0.0));
        }
        assert_eq!(run.clock.next_seq, 1);
    }
}

#[test]
fn shop_cutoff_closes_offers_for_all_180_ticks_before_combat_input() {
    let (_, _, [start, ..]) = setup_nodes();
    let (mut run, mut world, mut meta, _, slot) = Running::from_start(start);
    for seq in 1..=480 {
        let shopping = seq < 300;
        let frozen = (300..480).contains(&seq);
        assert_eq!(Offers::for_player(&meta, 0).is_some(), shopping);
        assert_eq!(meta.phase == crate::MatchPhase::Fighting, !shopping);
        assert_eq!(run.transition_seconds(&meta).is_some(), frozen);
        if frozen {
            assert_eq!(run.transition_seconds(&meta), Some((480 - seq) as f64 / 60.0));
        }
        assert_eq!(run.clock.phase(&meta) == Phase::Battle, seq == 480);
        let frame = (0..3).map(|i| (i, Action::Idle.encode())).collect();
        assert!(run.apply(&mut world, &mut meta, slot, seq, &frame).unwrap().is_none());
    }
}

#[test]
fn gui_orders_charge_on_commit_and_last_tick_cuts_off_the_queue() {
    let (mut host, mut clients, nodes) = setup_nodes();
    let mut states = nodes.map(Running::from_start);
    let mut buf = [0; 4096];
    let order = |meta: &MatchState, me| {
        let offer = Offers::for_player(meta, me).unwrap().skill(S008).unwrap();
        let (round, command) = offer.resolve(me).unwrap();
        Action::Shop { round, command }
    };
    let initial = states[1].2.profiles[1].gold;
    let click = order(&states[1].2, 1);
    send(None, Some(&mut clients[0]), click.clone()).unwrap();
    send(None, Some(&mut clients[0]), click).unwrap();
    send(Some(&mut host), None, order(&states[0].2, 0)).unwrap();
    for (_, _, meta, _, _) in &states {
        assert!(meta.profiles.iter().all(|p| p.gold == initial));
    }
    let mut feedback = [Vec::new(), Vec::new(), Vec::new()];
    for seq in 1..600 {
        if seq == 299 {
            let last = order(&states[2].2, 2);
            send(None, Some(&mut clients[1]), last.clone()).unwrap();
            send(None, Some(&mut clients[1]), last).unwrap();
        }
        for cli in &mut clients {
            send(None, Some(cli), Action::Idle).unwrap();
        }
        host.poll(&mut buf);
        let (actual, frame) = host.try_emit().unwrap();
        assert_eq!(actual, seq);
        let mut snapshot = None;
        for (i, (run, world, meta, _, slot)) in states.iter_mut().enumerate() {
            assert_eq!(i, usize::from(*slot));
            let entries = if i == 0 {
                frame.clone()
            } else {
                let cli = &mut clients[i - 1];
                cli.pump_learning(&mut buf).unwrap();
                assert_eq!(cli.expect_seq(), seq);
                cli.step_frame(&mut buf).unwrap().unwrap()
            };
            if let Some((_, result)) = run.apply(world, meta, *slot, seq, &entries).unwrap() {
                feedback[i].push((seq, result));
            }
            if i == 0 {
                host.set_unified_input_phase(run.clock.input_phase(meta));
            }
            if seq == 1 {
                assert!(meta.profiles[0].gold < initial && meta.profiles[1].gold < initial);
                assert_eq!(meta.profiles[2].gold, initial);
            }
            if seq == 299 {
                assert_eq!(run.transition_seconds(meta), Some(3.0));
            }
            if seq == 479 {
                assert_eq!(run.clock.phase(meta), Phase::Battle);
            }
            let bytes = pack_snapshot(&world_to_bytes(world), meta);
            if let Some(authority) = &snapshot {
                assert!(&bytes == authority, "seq={seq} slot={i}");
            } else {
                snapshot = Some(bytes);
            }
        }
    }
    assert_eq!(feedback[0], [(1, Ok(()))]);
    assert_eq!(
        feedback[1],
        [(1, Ok(())), (2, Err(ShopRejection::StaleOffer))]
    );
    assert_eq!(feedback[2], [(299, Ok(()))]);
    assert!(states.iter().all(|(r, _, _, _, _)| r.clock.next_seq == 600));
}
