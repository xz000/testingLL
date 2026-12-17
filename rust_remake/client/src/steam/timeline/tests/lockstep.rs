//! Real Frame/ReqFrame transport in memory, including the proposed opening.
//! The final shopping transaction is in the frame lost by the delayed client.
use super::*;
use crate::steam::test_wire::{Mailbox, MemoryTransport};
use crate::{accumulate_tick, should_step_more, CATCHUP_MAX_PER_UPDATE};
use game_core::netcode::encode_player_input;
use net::{ClientLockstep, HostLockstep, Packet, Peer};

fn peer(id: u64) -> Peer {
    Peer::Steam { id, conn: None }
}

fn consume(t: &mut Timeline, seq: u64, entries: net::FrameData) {
    assert!(t.apply_frame(seq, &entries).unwrap().is_empty());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delay {
    Shop,
    Kickoff,
    LostTick,
    EvictedTick,
}

fn run(hz: u64, delay: Delay) {
    let mail = Mailbox::default();
    let transport = |id| MemoryTransport {
        peer: peer(id),
        mail: mail.clone(),
    };
    let mut host = HostLockstep::new(transport(100), 3, true);
    host.set_client_identities(&[Some(200), Some(300)]);
    let mut b = ClientLockstep::new(transport(200), 1, peer(100));
    let mut c = ClientLockstep::new(transport(300), 2, peer(100));
    let mut buf = vec![0; 256 * 1024];
    let (mut a_state, mut b_state, mut c_state, opening) =
        opening::tests::start_trio(&mut host, &mut b, &mut c, 2);
    // history[0] holds the state after applying the opening.
    let mut history = vec![a_state.save()];
    let idle = encode_player_input(&PlayerInput::default());
    let movement = move_to(1, Vec2::ZERO).encode();
    let mut acc = 0.0;
    let mut previous = 0;
    let mut max_lag = 0;
    let mut max_steps = 0;
    let mut saw_gap = false;
    let requests_at_host = || {
        mail.borrow()[&peer(100)]
            .iter()
            .filter_map(|(from, bytes)| match Packet::decode(bytes) {
                Some(Packet::ReqFrame { seq }) if *from == peer(300) => Some(seq),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // One time base for exact 60/144/240 Hz scheduling. Only C stalls.
    const QUANTA: u64 = 720;
    const FRAMES: u64 = 600;
    for time in 1..=11 * QUANTA {
        let tick = 1 + time / (QUANTA / HZ);
        let stalled = match delay {
            Delay::Shop => (240..360).contains(&tick),
            Delay::Kickoff => (420..540).contains(&tick),
            Delay::LostTick => false,
            Delay::EvictedTick => (300..361).contains(&tick),
        };
        if time % (QUANTA / HZ) == 0 && tick <= FRAMES {
            let seq = tick - 1;
            if seq == 299 {
                b.send_input(&shop(1, BuyItem(Boots1)).encode()).unwrap();
                b.send_input(&shop(1, SellItem(Boots1)).encode()).unwrap();
            }
            b.send_input(&idle).unwrap();
            if !stalled {
                c.send_input(&idle).unwrap();
            }
            host.poll(&mut buf);
            host.set_local_input(Some(if seq == 480 {
                movement.clone()
            } else {
                idle.clone()
            }));
            let (emitted, frame) = host.try_emit().unwrap();
            assert_eq!(seq, emitted);
            assert!(a_state
                .apply_host_frame(&mut host, emitted, &frame)
                .unwrap()
                .is_empty());
            if seq >= 299 {
                assert_eq!(a_state.world.players[1].items, [Boots1]);
                assert_eq!(a_state.meta.profiles[1].gold, 60 - Boots1.def().cost);
            }
            history.push(a_state.save());
            assert_eq!(b.expect_seq(), seq);
            consume(&mut b_state, seq, b.step_frame(&mut buf).unwrap().unwrap());
            assert!(a_state.save() == b_state.save());
            if matches!(delay, Delay::LostTick | Delay::EvictedTick) && (seq == 299 || seq == 300) {
                let mut inboxes = mail.borrow_mut();
                let inbox = inboxes.get_mut(&peer(300)).unwrap();
                let pos = inbox
                    .iter()
                    .position(|(_, buf)| matches!(Packet::decode(buf), Some(Packet::Frame { seq: n, .. }) if n == seq))
                    .unwrap();
                if seq == 299 {
                    inbox.remove(pos);
                } else {
                    inbox.push_back(inbox[pos].clone());
                }
            }
            max_lag = max_lag.max(b.expect_seq() - c.expect_seq());
            if seq == 479 {
                assert_eq!(a_state.phase(), Phase::Battle);
                assert_eq!(a_state.world.time(), Fix64::ZERO);
            }
            if seq == 480 {
                assert_eq!(a_state.world.time(), Fix64::from_num(TICK));
                assert!(a_state.world.players[0].move_target.is_some());
            }
        }
        if stalled || time % (QUANTA / hz) != 0 {
            continue;
        }
        acc = accumulate_tick(acc, (time - previous) as f64 / QUANTA as f64);
        previous = time;
        let mut steps = 0;
        while should_step_more(acc, c.pending_len(), steps) {
            let seq = c.expect_seq();
            let Some(frame) = c.step_frame(&mut buf).unwrap() else {
                if c.pending_len() > 0 {
                    assert_eq!(seq, 299);
                    assert_eq!(c_state.phase(), Phase::Shopping { round: 1, left: 1 });
                    assert!(!saw_gap);
                    assert_eq!(requests_at_host(), [299]);
                    saw_gap = true;
                    if delay == Delay::EvictedTick {
                        assert_eq!(a_state.phase(), Phase::Transition { left: 119 });
                        assert_eq!(host.frame_buf_capacity, 60);
                        // The real ReqFrame cannot fill a gap older than host history.
                        host.poll(&mut buf);
                        assert!(mail.borrow()[&peer(300)].iter().all(|(_, bytes)| !matches!(
                            Packet::decode(bytes),
                            Some(Packet::Frame { seq: 299, .. })
                        )));
                        assert_eq!(c.expect_seq(), 299);
                        // Explicitly trigger the same authenticated recovery as later rounds.
                        c.send_reconnect_req(300).unwrap();
                        a_state.poll_host(&mut host, &opening, &mut buf).unwrap();
                        assert!(c_state
                            .poll_rejoin(&mut c, &opening, 100, &mut buf)
                            .unwrap());
                        assert_eq!(c.expect_seq(), 361);
                        // commit_resync requests the first post-barrier tick
                        // if it hasn't arrived yet. This is not a retry of 299.
                        assert_eq!(requests_at_host(), [361]);
                        assert_eq!(c.expect_seq(), c_state.next_seq);
                        assert!(c_state.save() == a_state.save());
                    } else {
                        assert_eq!(a_state.phase(), Phase::Transition { left: 179 });
                    }
                }
                break;
            };
            consume(&mut c_state, seq, frame);
            assert!(
                c_state.save() == history[c.expect_seq() as usize - 1],
                "hz={hz}, seq={seq}"
            );
            if acc >= TICK {
                acc -= TICK;
            }
            steps += 1;
        }
        max_steps = max_steps.max(steps);
    }
    assert_eq!(
        (host.next_seq(), b.expect_seq(), c.expect_seq()),
        (FRAMES, FRAMES, FRAMES)
    );
    assert!(c_state.save() == a_state.save());
    assert_eq!(c_state.world.players[1].items, [Boots1]);
    assert_eq!(c_state.meta.profiles[1].gold, 60 - Boots1.def().cost);
    assert_eq!(
        saw_gap,
        matches!(delay, Delay::LostTick | Delay::EvictedTick)
    );
    assert_eq!(
        c.frame_requests_sent(),
        u64::from(saw_gap) + u64::from(delay == Delay::EvictedTick)
    );
    if !saw_gap {
        assert!(max_lag >= 120);
        assert_eq!(max_steps, CATCHUP_MAX_PER_UPDATE);
    }
}

#[test]
fn stalled_peer_catches_up_locally_at_different_refresh_rates() {
    for hz in [60, 144, 240] {
        run(hz, Delay::Shop);
        run(hz, Delay::Kickoff);
    }
}

#[test]
fn missing_last_shop_tick_blocks_only_that_peer_until_real_reqframe() {
    run(60, Delay::LostTick);
}

#[test]
fn expired_last_shop_tick_requires_targeted_snapshot_and_resync() {
    run(60, Delay::EvictedTick);
}
