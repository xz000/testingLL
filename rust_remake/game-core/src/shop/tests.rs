use super::*;
use crate::item::ItemId::*;
use crate::meta::{Mastery, MatchConfig};
use crate::skill::SkillId::*;
use ShopCommand::*;
use ShopRejection::*;

fn shop(gold: i32) -> MatchState {
    let cfg = MatchConfig {
        starting_gold: gold,
        total_rounds: 3,
        ..MatchConfig::default()
    };
    // Player ids deliberately differ from both the array order and UI selection.
    let mut state = MatchState::new(cfg, &[2, 0, 1], 8);
    state.begin_first_round_config();
    state
}

fn rejected(state: &mut MatchState, cmd: ShopCommand) {
    let before = state.to_bytes();
    assert!(state.apply_shop_command(2, 1, cmd).is_err(), "{cmd:?}");
    assert!(
        state.to_bytes() == before,
        "rejection mutated match state: {cmd:?}"
    );
}

#[test]
fn first_purchase_cannot_turn_into_an_upgrade_or_replace_a_spell() {
    let mut m = shop(100);
    let upgrade = Upgrade {
        skill: S002,
        from_level: 1,
    };
    rejected(&mut m, upgrade);
    m.apply_shop_command(2, 1, Learn(S002)).unwrap();
    rejected(&mut m, Learn(S002));
    rejected(&mut m, Learn(S003));
    rejected(
        &mut m,
        Upgrade {
            skill: S003,
            from_level: 1,
        },
    );
    assert_eq!(m.profiles[0].gold, 89);
    let cost = m.profiles[0].upgrade_cost_escalated(S002);
    m.apply_shop_command(2, 1, upgrade).unwrap();
    rejected(&mut m, upgrade);
    assert_eq!(m.profiles[0].gold, 89 - cost);
    assert_eq!(m.profiles[0].skill_level(S002), 2);
    assert_eq!(m.profiles[0].bound_skill(CastKey::D), Some(S002));
    assert_eq!(m.profiles[1].gold, 100);
    assert_eq!(m.profiles[2].gold, 100);
}

#[test]
fn no_free_upgrade_of_role_skill_or_purchase_outside_shop_roster() {
    let mut m = shop(100);
    for skill in [S001, S020, S021, S023, Boost] {
        rejected(&mut m, Learn(skill));
        rejected(
            &mut m,
            Upgrade {
                skill,
                from_level: 1,
            },
        );
        rejected(
            &mut m,
            BreakCap {
                skill,
                from_breaks: 0,
            },
        );
        rejected(
            &mut m,
            SetForm {
                skill,
                alternate: true,
            },
        );
    }
    m.apply_shop_command(
        2,
        1,
        Upgrade {
            skill: S000,
            from_level: 1,
        },
    )
    .unwrap();
    assert_eq!(m.profiles[0].skill_level(S000), 2);
}

#[test]
fn incomplete_profile_cannot_spend_on_an_unrepresentable_skill() {
    let mut m = shop(100);
    m.profiles[0].skill_levels.clear();
    m.profiles[0].forms.clear();
    rejected(&mut m, Learn(S002));
    rejected(
        &mut m,
        Upgrade {
            skill: S000,
            from_level: 1,
        },
    );
    rejected(
        &mut m,
        SetForm {
            skill: S008,
            alternate: true,
        },
    );
}

#[test]
fn purchases_use_authoritative_prices_in_application_order() {
    let mut m = shop(50);
    for skill in [S002, S008, S011] {
        m.apply_shop_command(2, 1, Learn(skill)).unwrap();
    }
    assert_eq!(m.profiles[0].gold, 14);
    // Fourth purchase now costs 15. A stale 14-gold quote cannot spend it.
    rejected(&mut m, Learn(S014));
    m.profiles[0].gold += 1;
    m.apply_shop_command(2, 1, Learn(S014)).unwrap();
    assert_eq!((m.profiles[0].gold, m.profiles[0].gold_spent), (0, 51));
}

#[test]
fn cap_break_is_a_distinct_paid_action_even_when_upgrade_key_is_repeated() {
    let mut m = shop(1000);
    let cap = DefTable::max_level(S000);
    let unlock = BreakCap {
        skill: S000,
        from_breaks: 0,
    };
    rejected(&mut m, unlock);
    for from_level in 1..cap {
        m.apply_shop_command(
            2,
            1,
            Upgrade {
                skill: S000,
                from_level,
            },
        )
        .unwrap();
    }
    rejected(
        &mut m,
        Upgrade {
            skill: S000,
            from_level: cap - 1,
        },
    );
    let next = Upgrade {
        skill: S000,
        from_level: cap,
    };
    rejected(&mut m, next);
    let gold = m.profiles[0].gold;
    m.apply_shop_command(2, 1, unlock).unwrap();
    rejected(&mut m, unlock);
    assert_eq!(m.profiles[0].gold, gold - 5);
    assert_eq!(m.profiles[0].cap_bonus_for_skill(S000), 2);
    m.apply_shop_command(2, 1, next).unwrap();
    m.apply_shop_command(
        2,
        1,
        Upgrade {
            skill: S000,
            from_level: cap + 1,
        },
    )
    .unwrap();
    rejected(&mut m, unlock);
    m.apply_shop_command(
        2,
        1,
        BreakCap {
            skill: S000,
            from_breaks: 1,
        },
    )
    .unwrap();
    assert_eq!(m.profiles[0].cap_bonus_for_skill(S000), 4);
}

#[test]
fn setting_form_twice_never_flips_back_and_preselection_is_free() {
    let mut m = shop(20);
    let alternate = SetForm {
        skill: S008,
        alternate: true,
    };
    rejected(
        &mut m,
        SetForm {
            skill: S000,
            alternate: true,
        },
    );
    m.apply_shop_command(2, 1, alternate).unwrap();
    rejected(&mut m, alternate);
    assert_eq!(m.profiles[0].gold, 20);
    m.apply_shop_command(2, 1, Learn(S008)).unwrap();
    assert!(m.profiles[0].forms[S008.as_u32() as usize]);
    m.apply_shop_command(
        2,
        1,
        SetForm {
            skill: S008,
            alternate: false,
        },
    )
    .unwrap();
    assert!(!m.profiles[0].forms[S008.as_u32() as usize]);
}

#[test]
fn research_checks_each_original_level_and_cap() {
    let mut m = shop(1000);
    for (index, kind) in [
        MasteryKind::Life,
        MasteryKind::Area,
        MasteryKind::Range,
        MasteryKind::Backpack,
    ]
    .into_iter()
    .enumerate()
    {
        for from_level in 0..Mastery::CAPS[index] {
            let cmd = Research { kind, from_level };
            let gold = m.profiles[0].gold;
            let price = m.profiles[0].mastery_cost(index);
            m.apply_shop_command(2, 1, cmd).unwrap();
            rejected(&mut m, cmd);
            assert_eq!(m.profiles[0].mastery.at(index), from_level + 1);
            assert_eq!(m.profiles[0].gold, gold - price);
        }
        rejected(
            &mut m,
            Research {
                kind,
                from_level: Mastery::CAPS[index],
            },
        );
    }
}

#[test]
fn item_resale_blood_sword_returns_seven_per_tier_even_after_repurchase() {
    let mut m = shop(20);
    for start in [20, 18, 16] {
        m.apply_shop_command(2, 1, BuyItem(BloodSword1)).unwrap();
        assert_eq!(m.profiles[0].gold, start - 8);
        m.apply_shop_command(2, 1, BuyItem(BloodSword2)).unwrap();
        assert_eq!(m.profiles[0].gold, start - 16);
        m.apply_shop_command(2, 1, SellItem(BloodSword2)).unwrap();
        assert_eq!(m.profiles[0].gold, start - 2);
        assert!(m.profiles[0].items.is_empty());
        rejected(&mut m, SellItem(BloodSword2));
    }
    // With 14 left we can buy the first tier, but cannot upgrade again.
    m.apply_shop_command(2, 1, BuyItem(BloodSword1)).unwrap();
    rejected(&mut m, BuyItem(BloodSword2));
    m.apply_shop_command(2, 1, SellItem(BloodSword1)).unwrap();
    assert_eq!(m.profiles[0].gold, 13);
}

#[test]
fn trades_require_exact_tier_and_respect_capacity_and_resale_price() {
    let mut m = shop(100);
    rejected(&mut m, BuyItem(Boots2));
    m.apply_shop_command(2, 1, BuyItem(Boots1)).unwrap();
    rejected(&mut m, BuyItem(Boots1));
    rejected(&mut m, BuyItem(FireStaff));
    m.apply_shop_command(2, 1, BuyItem(Boots2)).unwrap();
    rejected(&mut m, BuyItem(Boots2));
    rejected(&mut m, SellItem(Boots1));
    m.apply_shop_command(2, 1, SellItem(Boots2)).unwrap();
    rejected(&mut m, SellItem(Boots2));
    assert_eq!(
        m.profiles[0].gold,
        100 - Boots1.def().cost - Boots2.def().cost + Boots2.def().sell
    );
    m.apply_shop_command(2, 1, BuyItem(FireStaff)).unwrap();
    rejected(&mut m, BuyItem(FireStaff));
    m.apply_shop_command(
        2,
        1,
        Research {
            kind: MasteryKind::Backpack,
            from_level: 0,
        },
    )
    .unwrap();
    m.apply_shop_command(2, 1, BuyItem(FireMask)).unwrap();
    assert_eq!(m.profiles[0].items, [FireStaff, FireMask]);
}

#[test]
fn phase_round_and_player_are_checked_before_mutation() {
    let mut m = shop(100);
    let cmd = BuyItem(Boots1);
    let original = m.to_bytes();
    assert_eq!(m.apply_shop_command(99, 1, cmd), Err(UnknownPlayer));
    assert_eq!(m.apply_shop_command(2, 2, cmd), Err(WrongRound));
    assert!(m.to_bytes() == original);
    assert!(m.tick_learning(75.0));
    assert_eq!(m.apply_shop_command(2, 1, cmd), Err(Closed));
    m.finish_round(vec![2, 0, 1]);
    assert_eq!(m.round, 1);
    assert_eq!(m.apply_shop_command(2, 1, cmd), Err(WrongRound));
    m.apply_shop_command(2, 2, cmd).unwrap();
    m.phase = MatchPhase::Finished;
    assert_eq!(m.apply_shop_command(2, 2, SellItem(Boots1)), Err(Closed));
}

#[test]
fn three_independent_profiles_stay_identical_through_a_mid_shop_restore() {
    let mut nodes = [shop(60), shop(60), shop(60)];
    let commands = [
        (1, Learn(S002)),
        (1, Learn(S002)),
        (0, BuyItem(Boots1)),
        (
            2,
            Research {
                kind: MasteryKind::Range,
                from_level: 0,
            },
        ),
        (0, SellItem(Boots1)),
        (
            2,
            Research {
                kind: MasteryKind::Range,
                from_level: 0,
            },
        ),
        (
            1,
            Upgrade {
                skill: S002,
                from_level: 1,
            },
        ),
        (0, BuyItem(Boots1)),
    ];
    for (i, (player, cmd)) in commands.into_iter().enumerate() {
        if i == 4 {
            nodes[2] = MatchState::from_bytes(&nodes[2].to_bytes()).unwrap();
        }
        let results = nodes
            .each_mut()
            .map(|m| m.apply_shop_command(player, 1, cmd));
        assert_eq!(results, [results[0]; 3]);
        assert_eq!(results[0].is_ok(), !matches!(i, 1 | 5));
        assert!(nodes
            .windows(2)
            .all(|pair| pair[0].to_bytes() == pair[1].to_bytes()));
    }
}
