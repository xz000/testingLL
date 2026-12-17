use super::super::handoff::{announced, Handoff, Side};
use super::*;
use crate::steam::test_wire::{Mailbox, MemoryTransport};
use net::Packet;

mod loss;

const IDS: [u64; 3] = [100, 200, 300];
type Role = Side<MemoryTransport>;
fn peer(id: u64) -> Peer {
    Peer::Steam { id, conn: None }
}

fn trio() -> (Mailbox, [Role; 3], [Timeline; 3], Vec<u8>) {
    trio_for_rounds(2)
}

fn trio_for_rounds(rounds: u32) -> (Mailbox, [Role; 3], [Timeline; 3], Vec<u8>) {
    let mail = Mailbox::default();
    let wire = |id| MemoryTransport {
        peer: peer(id),
        mail: mail.clone(),
    };
    let mut h = HostLockstep::new(wire(100), 3, true);
    h.set_client_identities(&[Some(200), Some(300)]);
    let mut b = ClientLockstep::new(wire(200), 1, peer(100));
    let mut c = ClientLockstep::new(wire(300), 2, peer(100));
    let (a_state, b_state, c_state, opening) =
        super::super::tests::start_trio(&mut h, &mut b, &mut c, rounds);
    (
        mail,
        [Side::Host(h), Side::Client(b), Side::Client(c)],
        [a_state, b_state, c_state],
        opening,
    )
}

#[test]
fn takeover_requires_actual_new_owner_intact_roster_and_verified_final_tick() {
    let mut buf = vec![0; 256 * 1024];
    for (lobby, owner, members) in [
        (900, 0, IDS),
        (900, 100, IDS),
        (900, 999, IDS),
        (900, 200, [100, 200, 999]),
        (901, 200, IDS),
    ] {
        let (_, [a, b, _], [ta, tb, _], opening) = trio();
        let _a = Handoff::begin(a, &ta, &opening, 0).unwrap();
        let mut b = Handoff::begin(b, &tb, &opening, 1).unwrap();
        assert!(b.poll_boundary(&mut buf).unwrap());
        assert!(b.finish(lobby, owner, &members).is_err());
    }
    let (_, [_, b, c], [_, tb, tc], opening) = trio();
    assert!(Handoff::begin(c, &tc, &opening, 1).is_err());
    let mut b = Handoff::begin(b, &tb, &opening, 1).unwrap();
    assert!(!b.poll_boundary(&mut buf).unwrap());
    assert!(b.finish(900, 200, &IDS).is_err());
}

#[test]
fn conflicting_handoff_cache_cannot_replace_local_balance_or_opening() {
    let mut buf = vec![0; 256 * 1024];
    for case in 0..4 {
        let (_, [Side::Host(mut a), b, _], [mut ta, tb, _], opening) = trio() else {
            unreachable!()
        };
        let mut other = Opening::decode(&opening).unwrap();
        if case == 0 {
            other.match_id += 1;
        }
        if case == 1 {
            ta.meta.profiles[0].gold += 1;
        }
        if case == 2 {
            ta.apply(1, &[]).unwrap();
        }
        let before = tb.save();
        a.broadcast_snapshot(ta.recovery_bytes(&other.encode()), ta.next_seq, 0xff);
        if case == 3 {
            // Even a valid-looking snapshot cannot roll back a buffered later frame.
            a.try_emit().unwrap();
        }
        let mut pending = Handoff::begin(b, &tb, &opening, 1).unwrap();
        assert_eq!(
            pending.poll_boundary(&mut buf),
            Err(FrameError::InvalidRecovery)
        );
        assert!(before == tb.save());
    }
}

fn transfer(
    sides: [Role; 3],
    states: &[Timeline; 3],
    opening: &[u8],
    owner: usize,
    buf: &mut [u8],
) -> [Role; 3] {
    let mut pending = sides
        .into_iter()
        .enumerate()
        .map(|(i, side)| Some(Handoff::begin(side, &states[i], opening, i as u8).unwrap()))
        .collect::<Vec<_>>();
    let mut switch = |i: usize| {
        let mut change = pending[i].take().unwrap();
        assert!(change.poll_boundary(buf).unwrap());
        change.finish(900, IDS[owner], &[200, 300, 100]).unwrap()
    };
    // Takeover is already queued when the other client drains the old boundary.
    let mut next = Some(switch(owner));
    let mut out = std::array::from_fn(|i| {
        if i == owner { next.take().unwrap() } else { switch(i) }
    });
    for role in &mut out {
        if let Side::Client(c) = role {
            assert!(announced(c, &IDS, buf).unwrap());
            assert_eq!(c.host_peer(), peer(IDS[owner]));
            assert_eq!(c.expect_seq(), states[0].next_seq);
        }
    }
    out
}

fn game(transfers: &[(u64, usize)]) -> (Vec<u64>, Vec<super::super::super::Recovery>) {
    let (mail, mut sides, mut states, opening) = trio_for_rounds(3);
    let mut buf = vec![0; 256 * 1024];
    let mut checks = Checks::default();
    let mut owner = 0;
    let mut changes = transfers.iter().copied().peekable();
    let mut history = Vec::new();
    let mut terminals = Vec::new();
    for seq in 1..MATCH_LIMIT {
        if let Some((_, next)) = changes.next_if(|(at, _)| seq == *at) {
            assert_ne!(owner, next);
            sides = transfer(sides, &states, &opening, next, &mut buf);
            // The uninvolved client must ignore a delayed Frame from the previous owner.
            mail.borrow_mut()
                .entry(peer(IDS[3 - owner - next]))
                .or_default()
                .push_back((
                    peer(IDS[owner]),
                    Packet::Frame { seq, entries: vec![] }.encode(),
                ));
            owner = next;
        }
        for (i, role) in sides.iter_mut().enumerate() {
            for action in samples(i as u8, &states[i], true) {
                match role {
                    Side::Host(h) => h.set_local_input(Some(action.encode())),
                    Side::Client(c) => c.send_input(&action.encode()).unwrap(),
                }
            }
        }
        let Side::Host(host) = &mut sides[owner] else {
            unreachable!()
        };
        let t = &mut states[owner];
        t.poll_host(host, &opening, &mut buf).unwrap();
        let (emitted, entries) = host.try_emit().unwrap();
        assert_eq!(emitted, seq);
        let rejected = t.apply_host_frame(host, seq, &entries).unwrap();
        if checks.settled != t.meta.round_placements.len() {
            terminals.push(seq);
        }
        checks.check(t, seq, &entries, &rejected);
        let saved = t.save();
        for (i, role) in sides.iter_mut().enumerate() {
            if let Side::Client(c) = role {
                assert_eq!(c.expect_seq(), seq);
                let frame = c.step_frame(&mut buf).unwrap().unwrap();
                assert_eq!(frame, entries);
                assert_eq!(states[i].apply_frame(seq, &frame).unwrap(), rejected);
                assert!(states[i].save() == saved);
            }
        }
        history.push(saved);
        if states[owner].phase() == Phase::Finished {
            break;
        }
    }
    assert_eq!(checks.settled, 3);
    assert!(changes.next().is_none());
    assert_eq!(owner, transfers.last().map_or(0, |&(_, chosen)| chosen));
    (terminals, history)
}

#[test]
fn either_nonzero_slot_can_take_over_before_and_after_settlement_and_last_purchase() {
    let (ends, reference) = game(&[]);
    let last_purchase = ends[0] + 600;
    for owner in [1, 2] {
        for seq in [
            ends[0],
            ends[0] + 1,
            last_purchase,
            last_purchase + 1,
            ends[1],
            ends[1] + 1,
            ends[2],
        ] {
            let (observed, states) = game(&[(seq, owner)]);
            assert_eq!(observed, ends);
            assert_eq!(states.len(), reference.len());
            assert!(
                states == reference,
                "different state after transfer to slot {owner} at {seq}"
            );
        }
    }
}

#[test]
fn successive_owners_keep_the_same_slots_across_shops_and_settlement() {
    let (ends, reference) = game(&[]);
    for (second, third) in [(1, 2), (2, 1)] {
        let (observed, states) = game(&[
            (ends[0] + 601, second), // just after the last upgrade
            (ends[1] + 1, third),   // tied score, third shop opens
            (ends[1] + 601, 0),     // original owner takes back the unchanged slot
        ]);
        assert_eq!(observed, ends);
        assert!(states == reference);
    }
}

#[test]
fn original_host_can_rejoin_slot_zero_under_either_successor() {
    let mut buf = vec![0; 256 * 1024];
    for owner in [1, 2] {
        let (_, sides, states, opening) = trio();
        let mut sides = transfer(sides, &states, &opening, owner, &mut buf);
        sides.swap(1, owner);
        let [Side::Client(mut a), Side::Host(mut h), _] = sides else { unreachable!() };
        let mut states = states;
        states.swap(1, owner);
        let [mut local, mut current, _] = states;
        let id = IDS[owner];
        a.send_leave(IDS[0]).unwrap();
        current.poll_host(&mut h, &opening, &mut buf).unwrap();
        assert!(!h.online_ids(id).contains(&IDS[0]));
        for _ in 0..=h.frame_buf_capacity {
            let (seq, frame) = h.try_emit().unwrap();
            current.apply_host_frame(&mut h, seq, &frame).unwrap();
        }
        a.send_reconnect_req(IDS[0]).unwrap();
        current.poll_host(&mut h, &opening, &mut buf).unwrap();
        assert_eq!(h.online_ids(id), IDS);
        // A stale lobby view must neither install nor drain the new owner's reply.
        assert!(local.poll_rejoin(&mut a, &opening, IDS[0], &mut buf).is_err());
        assert!(local.poll_rejoin(&mut a, &opening, id, &mut buf).unwrap());
        assert!(local.save() == current.save());
        let buy = Action::Shop { round: 1, command: BuyItem(Boots1) }.encode();
        a.send_input(&buy).unwrap();
        current.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (seq, frame) = h.try_emit().unwrap();
        assert_eq!(frame[0], (0, buy));
        current.apply_host_frame(&mut h, seq, &frame).unwrap();
        local.apply_frame(seq, &a.step_frame(&mut buf).unwrap().unwrap()).unwrap();
        assert!(local.save() == current.save());
        assert_eq!(local.meta.profiles[0].gold, 55);
        assert_eq!(local.meta.profiles[owner].gold, 60);
    }
}

#[test]
fn second_transfer_rejects_old_authority_and_unchanged_owner() {
    let (mail, sides, states, opening) = trio();
    let mut buf = vec![0; 256 * 1024];
    let [_, b, c] = transfer(sides, &states, &opening, 1, &mut buf);
    let mut waiting = Handoff::begin(c, &states[2], &opening, 2).unwrap();
    // Slot zero still has the correct state, but can no longer authorize the next switch.
    let stale = Packet::Snapshot {
        seq: states[0].next_seq,
        world_bytes: states[0].recovery_bytes(&opening),
        your_index: 0xff,
    };
    mail.borrow_mut().entry(peer(300)).or_default().push_back((peer(100), stale.encode()));
    assert!(!waiting.poll_boundary(&mut buf).unwrap());
    let outgoing = Handoff::begin(b, &states[1], &opening, 1).unwrap();
    assert!(waiting.poll_boundary(&mut buf).unwrap());
    assert!(waiting.finish(900, 200, &IDS).is_err());
    assert!(outgoing.finish(900, 200, &IDS).is_err());
}

#[test]
fn late_client_recovers_the_first_successor_frame_without_stalling_the_new_host() {
    let (_, [a, b, c], [ta, mut tb, mut tc], opening) = trio();
    let mut buf = vec![0; 256 * 1024];
    let _old = Handoff::begin(a, &ta, &opening, 0).unwrap();
    let mut b = Handoff::begin(b, &tb, &opening, 1).unwrap();
    assert!(b.poll_boundary(&mut buf).unwrap());
    let Side::Host(mut h) = b.finish(900, 200, &IDS).unwrap() else {
        unreachable!()
    };
    let (seq, entries) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &entries).unwrap();
    // C still listens to A. B's Takeover survives, its first Frame cannot yet be trusted.
    let mut c = Handoff::begin(c, &tc, &opening, 2).unwrap();
    assert!(c.poll_boundary(&mut buf).unwrap());
    let Side::Client(mut c) = c.finish(900, 200, &IDS).unwrap() else {
        unreachable!()
    };
    assert!(announced(&mut c, &IDS, &mut buf).unwrap());
    let (seq2, entries2) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq2, &entries2).unwrap();
    assert!(c.step_frame(&mut buf).unwrap().is_none());
    assert_eq!(c.frame_requests_sent(), 1);
    tb.poll_host(&mut h, &opening, &mut buf).unwrap();
    for (n, expected) in [(seq, entries), (seq2, entries2)] {
        let frame = c.step_frame(&mut buf).unwrap().unwrap();
        assert_eq!(frame, expected);
        tc.apply_frame(n, &frame).unwrap();
    }
    assert!(tc.save() == tb.save());
}

#[test]
fn delayed_delivery_after_handoff_drains_only_queued_frames_with_a_bounded_budget() {
    let (_, sides, states, opening) = trio();
    let mut buf = vec![0; 256 * 1024];
    let [_, mut host, mut client] = transfer(sides, &states, &opening, 1, &mut buf);
    let [_, mut tb, mut tc] = states;
    let mut saved = vec![tb.save()];
    let mut lag = vec![];
    for tick in 1..=68 {
        assert!(!host.catch_up_after_step(1));
        let Side::Host(h) = &mut host else {
            unreachable!()
        };
        if tick == 21 {
            h.set_local_input(Some(
                Action::Shop {
                    round: 1,
                    command: BuyItem(Boots1),
                }
                .encode(),
            ));
        }
        let (seq, entries) = h.try_emit().unwrap();
        tb.apply_host_frame(h, seq, &entries).unwrap();
        saved.push(tb.save());
        // Backlog, not loss. All 61 frames remain in the receiving transport.
        if tick <= 61 {
            continue;
        }
        let mut steps = 0;
        loop {
            let Side::Client(c) = &mut client else {
                unreachable!()
            };
            let frame = c.step_frame(&mut buf).unwrap().unwrap();
            tc.apply_frame(tc.next_seq, &frame).unwrap();
            assert!(tc.save() == saved[tc.next_seq as usize - 1]);
            assert_eq!(c.frame_requests_sent(), 0);
            steps += 1;
            assert!(steps <= crate::CATCHUP_MAX_PER_UPDATE);
            if !client.catch_up_after_step(steps) {
                break;
            }
        }
        lag.push(tb.next_seq - tc.next_seq);
    }
    assert_eq!(lag, [52, 43, 34, 25, 16, 7, 6]);
    assert_eq!(tc.meta.profiles[1].gold, 60 - Boots1.def().cost);
    assert_eq!(tc.meta.profiles[1].items, [Boots1]);
}

#[test]
fn former_host_can_rejoin_slot_zero_but_cannot_purchase_for_the_other_client() {
    let (_, sides, states, opening) = trio();
    let mut buf = vec![0; 256 * 1024];
    let [Side::Client(mut a), Side::Client(_), Side::Host(mut h)] =
        transfer(sides, &states, &opening, 2, &mut buf)
    else {
        unreachable!()
    };
    let [mut ta, _, mut tc] = states;
    a.send_leave(100).unwrap();
    for _ in 0..65 {
        tc.poll_host(&mut h, &opening, &mut buf).unwrap();
        let (seq, entries) = h.try_emit().unwrap();
        tc.apply_host_frame(&mut h, seq, &entries).unwrap();
    }
    assert!(!h.online_ids(300).contains(&100));
    a.send_reconnect_req(100).unwrap();
    tc.poll_host(&mut h, &opening, &mut buf).unwrap();
    assert_eq!(
        ta.poll_rejoin(&mut a, &opening, 100, &mut buf),
        Err(FrameError::InvalidRecovery)
    );
    assert!(ta.poll_rejoin(&mut a, &opening, 300, &mut buf).unwrap());
    assert!(ta.save() == tc.save());
    let buy = Action::Shop {
        round: 1,
        command: BuyItem(Boots1),
    }
    .encode();
    a.transport_mut()
        .send_to(
            &Packet::Input {
                index: 1,
                bytes: buy.clone(),
            }
            .encode(),
            &peer(300),
        )
        .unwrap();
    a.send_input(&buy).unwrap();
    tc.poll_host(&mut h, &opening, &mut buf).unwrap();
    let (seq, entries) = h.try_emit().unwrap();
    assert_eq!(entries[0], (0, buy));
    assert_eq!(entries[1], (1, Action::Idle.encode()));
    tc.apply_host_frame(&mut h, seq, &entries).unwrap();
    ta.apply_frame(seq, &a.step_frame(&mut buf).unwrap().unwrap())
        .unwrap();
    assert!(ta.save() == tc.save());
    assert_eq!(ta.meta.profiles[0].items, [Boots1]);
    assert!(ta.meta.profiles[1].items.is_empty());
}
