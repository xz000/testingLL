use super::*;
use crate::{Vec2, STEAM_SEED};
use game_core::item::ItemId::{Boots1, Boots2};
use game_core::shop::ShopCommand;
use game_core::shop::ShopCommand::{BuyItem, Learn, SellItem, SetForm};
use game_core::skill::{CastKey, SkillId::S008};

mod lockstep;

pub(super) fn config() -> MatchConfig {
    MatchConfig {
        first_round_time_secs: 5.0,
        between_rounds_time_secs: 10.0,
        total_rounds: 2,
        starting_gold: 60,
        gold_per_round_win: 0,
        ..MatchConfig::default()
    }
}

fn start() -> Timeline {
    Timeline::start(config(), 3, STEAM_SEED).unwrap()
}

#[test]
fn gui_shop_and_authoritative_frames_build_the_same_battle_world() {
    use crate::shop_input::{Offers, ShopOrder};
    let settings = MatchConfig {
        starting_gold: 500,
        ..config()
    };
    let mut peer = Timeline::start(settings.clone(), 3, STEAM_SEED).unwrap();
    let (mut world, mut local) = initial_steam_state(
        3,
        STEAM_SEED,
        settings.game_mode,
        settings.base_regen,
        settings,
    );
    local.begin_first_round_config();
    // A non-host slot, with the same displayed button surviving a keyboard
    // confirmation. Feed bytes into apply_frame, including rejected orders.
    let slot = 2;
    let mut tick =
        |order: ShopOrder, meta: &mut MatchState, expected: Result<(), ShopRejection>| {
            assert_eq!(order.apply_local(slot, meta, &mut world), expected);
            let (round, command) = order.resolve(slot).unwrap();
            let frame = vec![
                (0, Action::Idle.encode()),
                (1, Action::Idle.encode()),
                (2, Action::Shop { round, command }.encode()),
            ];
            let rejected = peer.apply_frame(peer.next_seq, &frame).unwrap();
            let wanted: Vec<_> = expected
                .err()
                .map(|r| (2, Rejection::Shop(r)))
                .into_iter()
                .collect();
            assert_eq!(rejected, wanted);
            assert_eq!(peer.meta.profiles, meta.profiles);
        };
    let menu = |m: &MatchState| Offers::for_player(m, slot).unwrap().skill(S008).unwrap();
    let form = Offers::for_player(&local, slot)
        .unwrap()
        .form(S008)
        .unwrap();
    tick(form, &mut local, Ok(()));
    tick(form, &mut local, Err(ShopRejection::StaleOffer));
    for _ in 0..=game_core::skill::DefTable::max_level(S008) {
        let displayed = menu(&local);
        tick(displayed, &mut local, Ok(()));
        tick(displayed, &mut local, Err(ShopRejection::StaleOffer));
    }
    for index in 0..4 {
        let order = Offers::for_player(&local, slot)
            .unwrap()
            .research(index)
            .unwrap();
        tick(order, &mut local, Ok(()));
        tick(order, &mut local, Err(ShopRejection::StaleOffer));
    }
    for command in [
        BuyItem(Boots1),
        SellItem(Boots1),
        BuyItem(Boots1),
        BuyItem(Boots2),
    ] {
        let order = Offers::for_player(&local, slot).unwrap().order(command);
        tick(order, &mut local, Ok(()));
    }
    assert_eq!(world.players[2].items, [Boots2]);
    assert_eq!(world.players[2].mastery, [1, 1, 1]);
    assert!(world.players[2].forms[S008.as_u32() as usize]);
    assert!(peer.world.players[2].items.is_empty());
    idle_until(&mut peer, 300);
    local.learn_remaining = 0.0;
    local.finish_first_round_config();
    prepare_battle_world(&mut world, &local);
    assert!(peer.meta.to_bytes() == local.to_bytes());
    assert!(world_to_bytes(&peer.world) == world_to_bytes(&world));
}

fn shop(round: u32, command: ShopCommand) -> Action {
    Action::Shop { round, command }
}

fn move_to(round: u32, pos: Vec2) -> Action {
    Action::Battle {
        round,
        input: PlayerInput {
            set_target: Some(pos),
            ..PlayerInput::default()
        },
    }
}

fn idle_until(t: &mut Timeline, next: u64) {
    while t.next_seq < next {
        assert!(t.apply(t.next_seq, &[]).unwrap().is_empty());
    }
    assert_eq!(t.next_seq, next);
}

fn restore(t: &mut Timeline) {
    let saved = t.save();
    *t = Timeline::restore(&saved).unwrap();
    assert!(t.save() == saved, "restore changed state at {}", t.next_seq);
}

#[test]
fn room_durations_and_initial_gold_use_the_committed_settings() {
    assert_eq!(TICK, 1.0 / HZ as f64);
    assert_eq!(TRANSITION, 180);
    for seconds in (5..=180).step_by(5) {
        let cfg = MatchConfig {
            first_round_time_secs: seconds as f64,
            ..config()
        };
        let t = Timeline::start(cfg, 3, STEAM_SEED).unwrap();
        assert_eq!(
            t.phase(),
            Phase::Shopping {
                round: 1,
                left: seconds * 60
            }
        );
        assert!(t.meta.profiles.iter().all(|p| p.gold == 60));
    }
    for bad in [0.0, -1.0, f64::INFINITY, f64::NAN, 180.5] {
        let cfg = MatchConfig {
            between_rounds_time_secs: bad,
            ..config()
        };
        assert!(matches!(
            Timeline::start(cfg, 3, STEAM_SEED),
            Err(FrameError::InvalidSetup)
        ));
    }
    for n in [0, 1, 65] {
        assert!(matches!(
            Timeline::start(config(), n, STEAM_SEED),
            Err(FrameError::InvalidSetup)
        ));
    }
}

#[test]
fn last_purchase_is_included_then_180_frozen_frames_then_first_input() {
    let mut t = start();
    let initial = world_to_bytes(&t.world);
    restore(&mut t);
    let target = Vec2::new(Fix64::from_num(360), Fix64::ZERO);
    let first = [
        shop(
            1,
            SetForm {
                skill: S008,
                alternate: true,
            },
        ),
        shop(1, BuyItem(Boots1)),
        move_to(1, target),
    ];
    assert_eq!(t.apply(0, &first).unwrap(), [(2, Rejection::WrongPhase)]);
    idle_until(&mut t, 299);
    assert_eq!(t.phase(), Phase::Shopping { round: 1, left: 1 });
    assert_eq!(world_to_bytes(&t.world), initial);
    restore(&mut t);
    let last = [
        shop(1, Learn(S008)),
        shop(1, BuyItem(Boots2)),
        shop(1, BuyItem(Boots1)),
    ];
    assert!(t.apply(299, &last).unwrap().is_empty());
    assert_eq!(t.phase(), Phase::Transition { left: 180 });
    assert_eq!(t.meta.profiles[0].bound_skill(CastKey::E), Some(S008));
    assert!(t.world.players[0].forms[S008.as_u32() as usize]);
    assert_eq!(t.world.players[1].items, [Boots2]);
    assert_eq!(t.world.players[2].items, [Boots1]);
    assert_eq!(t.world.round_seed, STEAM_SEED + 1);
    assert_eq!(
        t.meta.profiles[1].gold,
        60 - Boots1.def().cost - Boots2.def().cost
    );

    // Same committed profiles as v116's late construction, same terrain and spawn layout.
    let cfg = config();
    let (mut legacy, _) = initial_steam_state(3, STEAM_SEED, cfg.game_mode, cfg.base_regen, cfg);
    prepare_battle_world(&mut legacy, &t.meta);
    assert!(world_to_bytes(&legacy) == world_to_bytes(&t.world));
    let frozen = t.save().packed;
    restore(&mut t);
    let late = [Action::Idle, shop(1, SellItem(Boots2)), move_to(1, target)];
    assert_eq!(
        t.apply(300, &late).unwrap(),
        [(1, Rejection::WrongPhase), (2, Rejection::WrongPhase)]
    );
    idle_until(&mut t, 479);
    assert_eq!(t.phase(), Phase::Transition { left: 1 });
    restore(&mut t);
    assert_eq!(t.apply(479, &late).unwrap().len(), 2);
    assert_eq!(t.phase(), Phase::Battle);
    assert!(t.save().packed == frozen);
    restore(&mut t);
    assert_eq!(t.apply(480, &late).unwrap(), [(1, Rejection::WrongPhase)]);
    assert_eq!(t.world.time(), Fix64::from_num(TICK));
    assert_eq!(t.world.players[1].items, [Boots2]);
    assert_eq!(t.world.players[2].move_target, Some(target));
    assert!(t.world.players[0].move_target.is_none());
    restore(&mut t);
}

#[test]
fn gaps_duplicates_and_partial_rosters_never_mutate_or_advance() {
    let mut t = start();
    idle_until(&mut t, 299);
    let before = t.save();
    let slots = [
        shop(1, BuyItem(Boots1)),
        shop(2, BuyItem(Boots1)),
        Action::Idle,
    ];
    assert_eq!(
        t.apply(300, &slots),
        Err(FrameError::OutOfOrder { expected: 299 })
    );
    assert_eq!(t.apply(299, &slots[..2]), Err(FrameError::WrongSlotCount));
    assert!(t.save() == before);
    assert_eq!(
        t.apply(299, &slots).unwrap(),
        [(1, Rejection::Shop(ShopRejection::WrongRound))]
    );
    let after = t.save();
    assert_eq!(
        t.apply(299, &slots),
        Err(FrameError::OutOfOrder { expected: 300 })
    );
    assert!(t.save() == after);
    assert_eq!(t.meta.profiles[0].items, [Boots1]);
    assert!(t.meta.profiles[1].items.is_empty());
}

#[test]
fn recovery_does_not_guess_a_phase_from_world_and_meta_alone() {
    let mut t = start();
    idle_until(&mut t, 290);
    let mut bad = t.save();
    bad.next_seq += 1;
    assert!(matches!(
        Timeline::restore(&bad),
        Err(FrameError::InvalidRecovery)
    ));
    idle_until(&mut t, 300);
    let first = t.save();
    idle_until(&mut t, 480);
    let last = t.save();
    assert!(first.packed == last.packed);
    assert_eq!(
        Timeline::restore(&first).unwrap().phase(),
        Phase::Transition { left: 180 }
    );
    assert_eq!(Timeline::restore(&last).unwrap().phase(), Phase::Battle);
    let mut bad = last;
    bad.battle_seq = 0;
    assert!(matches!(
        Timeline::restore(&bad),
        Err(FrameError::InvalidRecovery)
    ));
    bad.packed.truncate(16);
    assert!(matches!(
        Timeline::restore(&bad),
        Err(FrameError::InvalidRecovery)
    ));
}

#[test]
fn recovery_rejects_a_battle_world_paired_with_the_adjacent_sequence() {
    let mut t = start();
    idle_until(&mut t, 487);
    let snapshot = t.save();
    for wrong in [486, 488, u64::MAX] {
        let mut mismatched = snapshot.clone();
        mismatched.next_seq = wrong;
        assert!(
            matches!(
                Timeline::restore(&mismatched),
                Err(FrameError::InvalidRecovery)
            ),
            "seq={wrong}"
        );
    }
}

#[test]
fn second_round_needs_a_phase_cursor_even_when_next_seq_and_snapshot_match() {
    fn second_shop(delay: u64) -> Timeline {
        let mut t = start();
        idle_until(&mut t, 480 + delay);
        let goals: Vec<_> = t
            .world
            .players
            .iter()
            .map(|p| p.pos * Fix64::from_num(2))
            .collect();
        for _ in 0..1000 {
            let mut walk = vec![Action::Idle; 3];
            for slot in [0, 1] {
                if t.world.players[slot].alive {
                    walk[slot] = move_to(1, goals[slot]);
                }
            }
            t.apply(t.next_seq, &walk).unwrap();
            if t.phase() != Phase::Battle {
                break;
            }
        }
        assert_eq!(
            t.phase(),
            Phase::Shopping {
                round: 2,
                left: 600
            }
        );
        t
    }
    let mut early = second_shop(0);
    let mut late = second_shop(1);
    assert_eq!(early.battle_seq + 1, late.battle_seq);
    let seq = early.battle_seq;
    idle_until(&mut early, seq);
    idle_until(&mut late, seq);
    let a = early.save();
    let b = late.save();
    assert_eq!(a.next_seq, b.next_seq);
    assert!(a.packed == b.packed);
    assert_eq!(Timeline::restore(&a).unwrap().phase(), Phase::Battle);
    assert_eq!(
        Timeline::restore(&b).unwrap().phase(),
        Phase::Transition { left: 1 }
    );
    early.apply(seq, &[]).unwrap();
    late.apply(seq, &[]).unwrap();
    assert_eq!(early.world.time(), Fix64::from_num(TICK));
    assert_eq!(late.world.time(), Fix64::ZERO);
}

#[test]
fn two_round_draw_survives_restores_on_both_sides_of_each_boundary() {
    scheduled_rounds(2);
}

#[test]
fn a_scheduled_third_round_still_runs_after_a_tied_second_round() {
    scheduled_rounds(3);
}

fn scheduled_rounds(total_rounds: u32) {
    let cfg = MatchConfig { total_rounds, ..config() };
    let mut reference = Timeline::start(cfg.clone(), 3, STEAM_SEED).unwrap();
    let mut recovered = Timeline::start(cfg, 3, STEAM_SEED).unwrap();
    let mut seq = 0;
    for (round, shop_ticks, ticks, winner) in [(1, 300, 900, 1), (2, 600, 783, 2), (3, 600, 797, 1)]
        .into_iter()
        .take(total_rounds as usize)
    {
        assert_eq!(
            reference.phase(),
            Phase::Shopping {
                round,
                left: shop_ticks
            }
        );
        let before = world_to_bytes(&reference.world);
        restore(&mut recovered);
        for left in (1..=shop_ticks).rev() {
            let actions = if round > 1 && left == 2 {
                vec![shop(round - 1, BuyItem(Boots1)), Action::Idle, Action::Idle]
            } else {
                vec![]
            };
            let a = reference.apply(seq, &actions).unwrap();
            let b = recovered.apply(seq, &actions).unwrap();
            assert_eq!(a, b);
            if !actions.is_empty() {
                assert_eq!(a, [(0, Rejection::Shop(ShopRejection::WrongRound))]);
                assert_eq!(world_to_bytes(&reference.world), before);
            }
            seq += 1;
        }
        assert_eq!(reference.phase(), Phase::Transition { left: 180 });
        restore(&mut recovered);
        seq += TRANSITION;
        idle_until(&mut reference, seq);
        idle_until(&mut recovered, seq);
        assert!(reference.save() == recovered.save());
        assert_eq!(reference.phase(), Phase::Battle);
        assert_eq!(reference.world.round_seed, STEAM_SEED + u64::from(round));
        assert_eq!(reference.world.round_number, round);
        let targets: Vec<_> = reference
            .world
            .players
            .iter()
            .map(|p| p.pos * Fix64::from_num(2))
            .collect();
        for tick in 0..ticks {
            let mut actions = vec![Action::Idle; 3];
            for slot in 0..3 {
                let walk = if round == 1 {
                    tick >= [117, 104, 103][slot]
                } else {
                    slot != winner
                };
                if walk && reference.world.players[slot].alive {
                    actions[slot] = move_to(round, targets[slot]);
                }
            }
            if round > 1 && tick == 0 {
                actions[winner] = move_to(round - 1, targets[winner]);
            }
            if tick == ticks - 1 {
                restore(&mut recovered);
            }
            let a = reference.apply(seq, &actions).unwrap();
            assert_eq!(recovered.apply(seq, &actions).unwrap(), a);
            if round > 1 && tick == 0 {
                assert_eq!(a, [(winner as u8, Rejection::WrongRound)]);
            }
            assert!(
                reference.save() == recovered.save(),
                "divergence at seq {seq}"
            );
            assert_eq!(reference.phase() == Phase::Battle, tick != ticks - 1);
            seq += 1;
        }
        assert_eq!(reference.meta.round_placements.len(), round as usize);
        assert_eq!(reference.world.round_winners(), [winner as u32]);
        if round == 2 {
            assert_eq!(reference.meta.config.total_rounds, total_rounds);
            assert_eq!(reference.phase() == Phase::Finished, total_rounds == 2);
            assert_eq!(
                reference
                    .meta
                    .profiles
                    .iter()
                    .map(|p| p.score)
                    .collect::<Vec<_>>(),
                [0, 1, 1]
            );
        }
        restore(&mut recovered);
        assert!(reference.save() == recovered.save());
    }
    assert_eq!(seq, if total_rounds == 2 { 2943 } else { 4520 });
    assert_eq!(reference.phase(), Phase::Finished);
    assert_eq!(
        reference
            .meta
            .profiles
            .iter()
            .map(|p| p.score)
            .collect::<Vec<_>>(),
        if total_rounds == 2 { [0, 1, 1] } else { [0, 2, 1] }
    );
    let result = reference.save();
    assert_eq!(reference.apply(seq, &[]), Err(FrameError::Finished));
    assert!(reference.save() == result);
}
