use super::*;
use crate::{ui::HitRegistry, LearnAction, MatchConfig};
use game_core::item::ItemId::{Boots1, Boots2};
use game_core::skill::{CastKey, SkillId::*};
use ggez::{graphics::Rect, mint::Point2};
use ShopCommand::*;

fn shop() -> MatchState {
    let cfg = MatchConfig {
        starting_gold: 500,
        total_rounds: 2,
        ..Default::default()
    };
    let mut meta = MatchState::new(cfg, &[2, 0, 1], 8);
    meta.begin_first_round_config();
    meta
}

fn offers(m: &MatchState) -> Offers<'_> {
    Offers::for_player(m, 2).unwrap()
}

fn apply(m: &mut MatchState, order: ShopOrder) -> Result<(), ShopRejection> {
    let (round, command) = order.resolve(2).unwrap();
    m.apply_shop_command(2, round, command)
}

#[test]
fn mouse_after_keyboard_cannot_turn_learn_into_upgrade_or_upgrade_into_break() {
    let mut m = shop();
    let mut hits = HitRegistry::new();
    let cap = DefTable::max_level(S008);
    for step in 0..=cap {
        let displayed = offers(&m).skill(S008).unwrap();
        hits.clear();
        hits.push((Rect::new(0., 0., 80., 40.), LearnAction::Order(displayed)));
        let keyboard = offers(&m).skill(S008).unwrap();
        apply(&mut m, keyboard).unwrap();
        let after_keyboard = m.to_bytes();
        let LearnAction::Order(click) = hits.hits_at(Point2 { x: 5., y: 5. })[0] else {
            panic!()
        };
        // Reinterpreting the selection after the key press would buy the next offer.
        assert_ne!(click, offers(&m).skill(S008).unwrap());
        assert_eq!(apply(&mut m, click), Err(ShopRejection::StaleOffer));
        assert!(m.to_bytes() == after_keyboard);
        assert_eq!(m.profiles[0].skill_level(S008), (step + 1).min(cap));
        assert_eq!(
            m.profiles[0].jordan_breaks_for(CastKey::E),
            u8::from(step == cap)
        );
    }
    assert_eq!(m.profiles[1].bound_skill(CastKey::E), None);
    assert!(offers(&m).skill(S001).is_none());
    assert!(offers(&m).skill(S009).is_none());
}

#[test]
fn stale_form_and_mastery_clicks_cannot_toggle_back_or_buy_twice() {
    let mut m = shop();
    let form = offers(&m).form(S008).unwrap();
    assert!(offers(&m).form(S001).is_none());
    apply(&mut m, form).unwrap();
    assert_eq!(apply(&mut m, form), Err(ShopRejection::StaleOffer));
    assert!(m.profiles[0].forms[S008.as_u32() as usize]);
    for (index, kind) in MasteryKind::ALL.into_iter().enumerate() {
        let research = offers(&m).research(index).unwrap();
        assert_eq!(
            research.command,
            Research {
                kind,
                from_level: 0
            }
        );
        apply(&mut m, research).unwrap();
        let before_click = m.to_bytes();
        assert_eq!(apply(&mut m, research), Err(ShopRejection::StaleOffer));
        assert!(m.to_bytes() == before_click);
        assert_eq!(kind.level(&m.profiles[0]), 1);
    }
    assert!(offers(&m).research(4).is_none());
}

#[test]
fn old_button_cannot_spend_in_another_slot_or_the_next_shop() {
    let mut m = shop();
    let first = offers(&m).order(BuyItem(Boots1));
    assert!(first.resolve(1).is_none());
    assert!(Offers::for_player(&m, 3).is_none());
    m.finish_first_round_config();
    assert!(Offers::for_player(&m, 2).is_none());
    assert_eq!(apply(&mut m, first), Err(ShopRejection::Closed));
    m.finish_round(vec![2, 0, 1]);
    assert_eq!(m.shop_round(), Some(2));
    assert_eq!(apply(&mut m, first), Err(ShopRejection::WrongRound));
    for command in [BuyItem(Boots1), BuyItem(Boots2), SellItem(Boots2)] {
        let order = offers(&m).order(command);
        assert_eq!(order.resolve(2), Some((2, command)));
        apply(&mut m, order).unwrap();
        let gold = m.profiles[0].gold;
        assert_eq!(apply(&mut m, order), Err(ShopRejection::Unavailable));
        assert_eq!(m.profiles[0].gold, gold);
    }
    assert!(m.profiles[0].items.is_empty());
}
