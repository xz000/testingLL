use super::*;
use crate::steam::timeline::opening::recovery::loss::{promote_with_terminal, terminal};
use crate::{Fix64, PlayerInput, Vec2};

// A won round one. If A moves inward and B moves outward on the last tick,
// A wins again. Idle input on exactly the same World instead gives B a win.
// No winner, placement or balance is written directly by the fixture.
fn decisive_tick() -> (Cut, Vec<u8>) {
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
    let issued = loop {
        assert!(ta.next_seq < 1500);
        let battle = ta.phase() == Phase::Battle;
        let last = battle && ta.meta.round == 2;
        if battle {
            for t in [&mut ta, &mut tb, &mut tc] {
                t.world.ice.clear();
                t.world.obstacles.clear();
                let r = t.world.arena_radius;
                let step = Fix64::from_num(0.01);
                let positions = [
                    if last {
                        Vec2::new(r + step, Fix64::ZERO)
                    } else {
                        Vec2::ZERO
                    },
                    Vec2::new(if last { -r + step } else { -r - step }, Fix64::ZERO),
                    Vec2::new(Fix64::ZERO, r + step),
                ];
                for (p, pos) in t.world.players.iter_mut().zip(positions) {
                    p.pos = pos;
                    p.hp = Fix64::from_num(0.1);
                }
            }
        }
        if last {
            assert_eq!(ta.meta.profiles[0].score, 1);
            assert!(ta.save() == tb.save() && ta.save() == tc.save());
            a.set_local_input(Some(
                Action::Battle {
                    round: 2,
                    input: PlayerInput {
                        set_target: Some(Vec2::ZERO),
                        ..Default::default()
                    },
                }
                .encode(),
            ));
            b.send_input(&run_out(2, 1)).unwrap();
        }
        ta.poll_host(&mut a, &opening, &mut buf).unwrap();
        let (seq, entries) = a.try_emit().unwrap();
        ta.apply_host_frame(&mut a, seq, &entries).unwrap();
        tc.apply_frame(seq, &c.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
        if last {
            assert_eq!(ta.phase(), Phase::Finished);
            assert_eq!(ta.meta.profiles[0].score, 2);
            ta.publish_result(&mut a, &opening).unwrap();
            c.pump_frames(&mut buf).unwrap();
            assert_eq!(
                c.cached_snapshot(),
                Some((tc.recovery_bytes(&opening), tc.next_seq))
            );
            let mut queues = mail.borrow_mut();
            let inbox = queues.get_mut(&peer(200)).unwrap();
            let (source, frame) = inbox.pop_front().unwrap();
            assert_eq!(source, peer(100));
            assert_eq!(
                Packet::decode(&frame),
                Some(Packet::Frame {
                    seq,
                    entries: entries.clone()
                })
            );
            let (source, snapshot) = inbox.pop_front().unwrap();
            assert_eq!(source, peer(100));
            assert!(
                matches!(Packet::decode(&snapshot),Some(Packet::Snapshot {seq,..}) if seq==ta.next_seq)
            );
            assert!(inbox.is_empty());
            break entries;
        }
        tb.apply_frame(seq, &b.step_frame(&mut buf).unwrap().unwrap())
            .unwrap();
    };
    assert!(ta.save() == tc.save());
    assert!(b.cached_snapshot().is_none());
    let notice = terminal::encode(&ta, &opening, &issued).unwrap();
    (
        Cut {
            b,
            c,
            tb,
            tc,
            opening,
            post: ta.save(),
            issued,
        },
        notice,
    )
}

#[test]
fn missing_the_last_frame_and_snapshot_can_change_the_result_but_not_add_a_round() {
    let (Cut { b, c, mut tb, mut tc, opening, post, .. }, _) = decisive_tick();
    let mut h = promote(b, &mut tb, &opening, elected(), &mut vec![0; 256 * 1024]).unwrap();
    let (seq, frame) = h.try_emit().unwrap();
    tb.apply_host_frame(&mut h, seq, &frame).unwrap();
    assert_eq!(tb.next_seq, tc.next_seq);
    assert_eq!((tb.meta.profiles[0].score, tb.meta.profiles[1].score), (1, 1));
    assert!(tb.meta.top_score_tied());
    assert_eq!(tc.meta.profiles[0].score, 2);
    assert!(!tc.meta.top_score_tied());
    for t in [&tb, &tc] {
        assert_eq!(t.phase(), Phase::Finished);
        assert_eq!(t.meta.config.total_rounds, 2);
    }
    assert!(h.try_emit().is_none());
    assert!(matches!(
        Waiting::begin(c, &mut tc, &opening, elected()),
        Err(FrameError::InvalidRecovery)
    ));
    assert!(tc.save() == post);
}

#[test]
fn a_valid_terminal_notice_still_recovers_the_exact_old_result() {
    let (
        Cut {
            b,
            mut tb,
            opening,
            post,
            issued,
            ..
        },
        notice,
    ) = decisive_tick();
    let (mut h, recovered) = promote_with_terminal(
        b,
        &mut tb,
        &opening,
        elected(),
        &mut vec![0; 256 * 1024],
        Some(&notice),
    )
    .unwrap();
    assert_eq!(recovered, Some(issued));
    assert_eq!(tb.phase(), Phase::Finished);
    assert!(tb.save() == post);
    assert!(h.try_emit().is_none());
}

#[test]
fn terminal_notice_cannot_skip_frames_or_import_a_result() {
    let (
        Cut {
            tb,
            opening,
            issued,
            ..
        },
        notice,
    ) = decisive_tick();
    let before = tb.save();
    assert!(terminal::encode(&tb, &opening, &issued).is_err());
    for n in 0..notice.len() {
        assert!(terminal::replay(&tb, &opening, &notice[..n]).is_err());
    }
    for offset in [0, 13, 21, 29, 30, 38] {
        let mut bad = notice.clone();
        bad[offset] ^= 1;
        assert!(terminal::replay(&tb, &opening, &bad).is_err());
    }
    let mut extra = notice.clone();
    extra.push(0);
    assert!(terminal::replay(&tb, &opening, &extra).is_err());
    let mut idle = notice[..30].to_vec();
    idle.extend(
        Packet::Frame {
            seq: tb.next_seq,
            entries: vec![(0, vec![]), (1, vec![]), (2, vec![])],
        }
        .encode(),
    );
    assert!(terminal::replay(&tb, &opening, &idle).is_err());
    assert!(tb.save() == before);
}

#[test]
fn terminal_notice_does_not_reapply_a_delivered_frame() {
    let (
        Cut {
            b,
            mut tb,
            opening,
            issued,
            post,
            ..
        },
        notice,
    ) = decisive_tick();
    b.transport_ref()
        .mail
        .borrow_mut()
        .get_mut(&peer(200))
        .unwrap()
        .push_back((
            peer(100),
            Packet::Frame {
                seq: tb.next_seq,
                entries: issued,
            }
            .encode(),
        ));
    let (mut h, recovered) = promote_with_terminal(
        b,
        &mut tb,
        &opening,
        elected(),
        &mut vec![0; 256 * 1024],
        Some(&notice),
    )
    .unwrap();
    assert!(recovered.is_none());
    assert!(tb.save() == post);
    assert!(h.try_emit().is_none());
}
