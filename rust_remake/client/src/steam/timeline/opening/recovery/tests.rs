use super::*;
use crate::steam::test_wire::{Mailbox, MemoryTransport};
use net::Packet;

fn setup() -> (Vec<u8>, Timeline) {
    let bytes = super::super::tests::setup().encode();
    let t = Started::apply(900, 100, 300, 0, &vec![(0, bytes.clone())])
        .unwrap()
        .timeline;
    (bytes, t)
}

fn tick_to(t: &mut Timeline, next: u64) {
    while t.next_seq < next {
        t.apply(t.next_seq, &[]).unwrap();
    }
}

#[test]
fn frozen_world_cannot_move_until_the_first_physics_tick() {
    let (opening, mut local) = setup();
    tick_to(&mut local, 300);
    let (_, mut other) = setup();
    tick_to(&mut other, 480);
    assert!(local
        .decode_recovery(&opening, &other.recovery_bytes(&opening), 480)
        .is_some());
    other.world.players[1].pos.x += crate::Fix64::from_num(1);
    let altered = other.recovery_bytes(&opening);
    assert!(local.decode_recovery(&opening, &altered, 480).is_none());
    assert_eq!(local.next_seq, 300);
    tick_to(&mut local, 333);
    assert!(local
        .decode_snapshot(&opening, &altered, 480, Some(312))
        .is_none());
    assert!(other
        .decode_snapshot(&opening, &local.recovery_bytes(&opening), 333, Some(333))
        .is_none());
}

#[test]
fn recovery_requires_the_exact_start_and_canonical_payload() {
    let (opening, old) = setup();
    let (_, mut host) = setup();
    tick_to(&mut host, 340);
    let bytes = host.recovery_bytes(&opening);
    let restore = |b: &[u8]| old.decode_recovery(&opening, b, 340);
    assert!(restore(&bytes).unwrap().save() == host.save());
    assert!(restore(&host.save().packed).is_none());
    assert!(old.decode_recovery(&opening, &bytes, 341).is_none());
    for n in [0, 4, 8, 16, 21, 22, 22 + opening.len(), bytes.len() - 1] {
        assert!(restore(&bytes[..n]).is_none());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(restore(&trailing).is_none());
    let mut wrong = bytes.clone();
    wrong[19] ^= 1;
    assert!(restore(&wrong).is_none());
    for change in 0..5 {
        let mut other = Opening::decode(&opening).unwrap();
        match change {
            0 => other.match_id += 1,
            1 => other.lobby += 1,
            2 => other.players[1] += 1,
            3 => other.seed += 1,
            _ => other.rules.starting_gold += 1,
        }
        assert!(restore(&host.recovery_bytes(&other.encode())).is_none());
    }
    host.meta.config.starting_gold += 1;
    assert!(restore(&host.recovery_bytes(&opening)).is_none());
}

#[test]
fn missing_the_settlement_restores_the_host_cursor_not_the_first_round_cursor() {
    use net::unified::Action;
    let (opening, mut host) = setup();
    tick_to(&mut host, 480);
    let old = Timeline::restore(&host.save()).unwrap();
    let goals: Vec<_> = host
        .world
        .players
        .iter()
        .map(|p| p.pos * crate::Fix64::from_num(2))
        .collect();
    while host.phase() == Phase::Battle {
        assert!(host.next_seq < 1800, "no settlement");
        let mut inputs = vec![Action::Idle; 3];
        for i in [0, 1] {
            inputs[i] = Action::Battle {
                round: 1,
                input: crate::PlayerInput {
                    set_target: Some(goals[i]),
                    ..Default::default()
                },
            };
        }
        host.apply(host.next_seq, &inputs).unwrap();
    }
    assert_eq!(host.meta.round_placements.len(), 1);
    // Only an explicitly verified owner change can cross this settlement.
    let first_shop = host.next_seq;
    let late = Timeline::restore(&host.save()).unwrap();
    let mut local = Timeline::restore(&host.save()).unwrap();
    tick_to(&mut local, first_shop + 1);
    let base = late.recovery_bytes(&opening);
    assert!(local.decode_recovery(&opening, &base, first_shop).is_none());
    assert!(local
        .decode_snapshot(&opening, &base, first_shop, Some(first_shop - 1))
        .is_some());
    assert!(local
        .decode_snapshot(&opening, &base, first_shop, Some(first_shop))
        .is_some());
    let second = host.battle_seq;
    let shop = old
        .decode_recovery(&opening, &host.recovery_bytes(&opening), host.next_seq)
        .unwrap();
    assert_eq!(
        shop.phase(),
        Phase::Shopping {
            round: 2,
            left: 600
        }
    );
    tick_to(&mut host, second - 1);
    let data = host.recovery_bytes(&opening);
    let mut restored = old.decode_recovery(&opening, &data, second - 1).unwrap();
    assert_eq!(restored.phase(), Phase::Transition { left: 1 });
    assert_eq!(restored.battle_seq, second);
    for seq in [second - 1, second] {
        restored.apply(seq, &[]).unwrap();
        host.apply(seq, &[]).unwrap();
        assert!(host.save() == restored.save());
    }
    assert_eq!(restored.world.time(), crate::Fix64::from_num(crate::TICK));
    // Even a canonical World with zero elapsed time cannot override an
    // already observed cutoff for this same round.
    let mut wrong = data;
    wrong[12..20].copy_from_slice(&second.wrapping_add(1).to_be_bytes());
    assert!(shop.decode_recovery(&opening, &wrong, second - 1).is_none());
    host.meta.round_placements[0].swap(0, 1);
    assert!(shop
        .decode_recovery(&opening, &host.recovery_bytes(&opening), host.next_seq)
        .is_none());
}

#[test]
fn settlement_can_roll_back_before_the_final_round_but_both_results_are_terminal() {
    use crate::{Fix64, PlayerInput, Vec2};
    use net::unified::Action;
    let mut record = super::super::tests::setup();
    record.rules.gold_per_round_win = 3;
    let opening = record.encode();
    let mut first = Started::apply(900, 100, 300, 0, &vec![(0, opening.clone())])
        .unwrap()
        .timeline;
    tick_to(&mut first, 480);
    // Controlled pre-tick positions. Only the move input differs. Actual
    // movement, lava deaths, scoring and round gold run normally.
    let finish = |base: &Timeline, winner: usize| {
        let mut t = Timeline::restore(&base.save()).unwrap();
        t.world.ice.clear();
        t.world.obstacles.clear();
        let r = t.world.arena_radius + Fix64::from_num(0.01);
        for (p, pos) in t.world.players.iter_mut().zip([
            Vec2::new(r, Fix64::ZERO),
            Vec2::new(-r, Fix64::ZERO),
            Vec2::new(Fix64::ZERO, r),
        ]) {
            p.pos = pos;
            p.hp = Fix64::from_num(0.1);
        }
        let mut input = vec![Action::Idle; 3];
        input[winner] = Action::Battle {
            round: t.meta.round,
            input: PlayerInput {
                set_target: Some(Vec2::ZERO),
                ..Default::default()
            },
        };
        assert!(t.apply(t.next_seq, &input).unwrap().is_empty());
        assert_eq!(t.world.round_winners(), vec![winner as u32]);
        t
    };
    let original = finish(&first, 0);
    let new = finish(&first, 1);
    let replace = |old: &Timeline, new: &Timeline| {
        old.decode_snapshot(
            &opening,
            &new.recovery_bytes(&opening),
            new.next_seq,
            Some(old.next_seq - 1),
        )
    };
    assert_eq!(original.meta.profiles[0].gold, 73);
    assert!(original
        .decode_recovery(&opening, &new.recovery_bytes(&opening), new.next_seq)
        .is_none());
    let mut restored = replace(&original, &new).unwrap();
    assert!(restored.save() == new.save());
    let standings = |t: &Timeline| {
        t.meta
            .profiles
            .iter()
            .map(|p| (p.score, p.gold, p.rounds_survived))
            .collect::<Vec<_>>()
    };
    assert_eq!(standings(&restored), [(0, 70, 0), (1, 73, 1), (0, 70, 0)]);
    let second = restored.battle_seq;
    tick_to(&mut restored, second);
    let draw = finish(&restored, 0);
    let won = finish(&restored, 1);
    for result in [&draw, &won] {
        assert_eq!(result.phase(), Phase::Finished);
        assert_eq!(result.meta.config.total_rounds, 2);
        let bytes = result.recovery_bytes(&opening);
        let received = restored.decode_recovery(&opening, &bytes, result.next_seq).unwrap();
        assert!(received.save() == result.save());
    }
    assert_eq!(standings(&draw), [(1, 83, 1), (1, 83, 1), (0, 80, 0)]);
    assert_eq!(standings(&won), [(0, 80, 0), (2, 86, 2), (0, 80, 0)]);
    assert!(replace(&draw, &won).is_none());
    assert!(replace(&won, &draw).is_none());

    // A legitimate third shop in a different schedule cannot extend this match.
    let mut longer = Timeline::restore(&restored.save()).unwrap();
    longer.meta.config.total_rounds = 3;
    let mut extra = finish(&longer, 0);
    assert!(matches!(extra.phase(), Phase::Shopping { round: 3, .. }));
    assert!(Timeline::restore(&extra.save()).is_ok());
    assert!(restored
        .decode_recovery(&opening, &extra.recovery_bytes(&opening), extra.next_seq)
        .is_none());
    extra.meta.config.total_rounds = 2;
    assert!(Timeline::restore(&extra.save()).is_err());
}

#[test]
fn migration_limit_measures_history_lost_at_election_even_if_host_has_caught_up() {
    let (opening, mut local) = setup();
    tick_to(&mut local, 600);
    let (_, mut host) = setup();
    tick_to(&mut host, 540);
    let bytes = host.recovery_bytes(&opening);
    assert!(local.decode_recovery(&opening, &bytes, 540).is_none());
    assert!(local
        .decode_snapshot(&opening, &bytes, 540, Some(541))
        .is_none());
    let mut restored = local
        .decode_snapshot(&opening, &bytes, 540, Some(540))
        .unwrap();
    tick_to(&mut restored, 600);
    assert!(local.save() == restored.save());
    tick_to(&mut host, 610);
    let bytes = host.recovery_bytes(&opening);
    for fork in [0, 539] {
        assert!(local
            .decode_snapshot(&opening, &bytes, 610, Some(fork))
            .is_none());
    }
    // A fork in combat cannot change a balance fixed at the shop cutoff.
    host.meta.profiles[2].gold -= 1;
    assert!(local
        .decode_snapshot(&opening, &host.recovery_bytes(&opening), 610, Some(540))
        .is_none());
}

#[test]
fn late_previous_match_or_wrong_slots_cannot_commit_a_resync() {
    let (opening, mut state) = setup();
    let (_, mut host) = setup();
    tick_to(&mut host, 33);
    let data = host.recovery_bytes(&opening);
    let mail = Mailbox::default();
    let peer = |id| Peer::Steam { id, conn: None };
    let mut c = ClientLockstep::new(
        MemoryTransport {
            peer: peer(300),
            mail: mail.clone(),
        },
        2,
        peer(100),
    );
    c.set_start_seq(1);
    let send = |id, pkt: Packet| {
        mail.borrow_mut()
            .entry(peer(300))
            .or_default()
            .push_back((peer(id), pkt.encode()))
    };
    let snap = |bytes: Vec<u8>| Packet::Snapshot {
        seq: 33,
        your_index: 2,
        world_bytes: bytes,
    };
    let barrier = Packet::Resync { seq: 33 };
    let mut other = Opening::decode(&opening).unwrap();
    other.match_id += 1;
    let before = state.save();
    let mut buf = vec![0; 256 * 1024];
    for (from, pkt) in [
        (200, snap(data.clone())),
        (100, snap(host.recovery_bytes(&other.encode()))),
        (
            100,
            Packet::Snapshot {
                seq: 33,
                your_index: 1,
                world_bytes: data.clone(),
            },
        ),
        (
            100,
            Packet::SplitSlotSnapshot {
                seq: 33,
                world_slot: 2,
                uplink_slot: 1,
                world_bytes: data.clone(),
            },
        ),
    ] {
        send(from, pkt);
        send(from, barrier.clone());
        assert!(!state.poll_rejoin(&mut c, &opening, 100, &mut buf).unwrap());
        assert!(before == state.save());
        assert_eq!(c.expect_seq(), 1);
        c.send_input(&[]).unwrap();
        let (_, out) = mail
            .borrow_mut()
            .get_mut(&peer(100))
            .unwrap()
            .pop_front()
            .unwrap();
        assert!(matches!(
            Packet::decode(&out),
            Some(Packet::Input { index: 2, .. })
        ));
    }
    send(100, snap(data));
    send(100, Packet::Resync { seq: 32 });
    assert!(!state.poll_rejoin(&mut c, &opening, 100, &mut buf).unwrap());
    send(100, barrier);
    assert!(state.poll_rejoin(&mut c, &opening, 100, &mut buf).unwrap());
    assert!(state.save() == host.save());
    assert_eq!(c.expect_seq(), 33);
    // Host packet delayed until after a successful recovery.
    let (_, old) = setup();
    send(
        100,
        Packet::Snapshot {
            seq: 1,
            your_index: 2,
            world_bytes: old.recovery_bytes(&opening),
        },
    );
    send(100, Packet::Resync { seq: 1 });
    assert!(!state.poll_rejoin(&mut c, &opening, 100, &mut buf).unwrap());
    assert_eq!(c.expect_seq(), 33);
    assert!(state.save() == host.save());
}
