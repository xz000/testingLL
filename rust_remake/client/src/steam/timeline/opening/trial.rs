//! Same challenge on the in-memory wire and in the opt-in Steam run.
//! Only generates this machine's inputs. No client predicts frame contents.
use super::super::{Action, Phase, Rejection, ShopRejection};
use super::*;
use crate::shop_input::{Offers, ShopOrder};
use game_core::item::ItemId::{Boots1, Boots2};
use game_core::shop::ShopCommand::*;
use game_core::skill::{CastKey, SkillId::S008};

mod live;
mod migration;

const BASELINE: u64 = 600;
const MATCH_LIMIT: u64 = 6000;

// The fixed seed and movement schedule below must actually produce this
// boundary in the offline fixture before arming the live transport cut.
const SETTLEMENT_TICK: u64 = 2438;

fn run_out(round: u32, slot: usize) -> Vec<u8> {
    Action::Battle {
        round,
        input: crate::PlayerInput {
            set_target: Some(crate::Vec2::new(
                crate::Fix64::from_num(if slot == 1 { -1500 } else { 1500 }),
                crate::Fix64::ZERO,
            )),
            ..Default::default()
        },
    }
    .encode()
}

impl<T: Transport> super::handoff::Side<T> {
    fn catch_up_after_step(&self, steps: usize) -> bool {
        steps > 0
            && matches!(self, Self::Client(c)
            if crate::should_step_more(0.0, c.pending_len(), steps))
    }
}

fn from_button(slot: u8, order: ShopOrder) -> Action {
    let (round, command) = order.resolve(slot.into()).unwrap();
    Action::Shop { round, command }
}

fn samples(slot: u8, t: &Timeline, last_tick_order: bool) -> Vec<Action> {
    let seq = t.next_seq;
    if seq >= BASELINE {
        return later_samples(slot, t, last_tick_order);
    }
    let mut actions = Vec::new();
    if seq == 1 {
        let menu = Offers::for_player(&t.meta, slot.into()).unwrap();
        // Deliberately enqueue future levels and a duplicate behind the
        // real learn button to exercise the FIFO across several frames.
        let upgrade = |from_level| {
            menu.order(Upgrade {
                skill: S008,
                from_level,
            })
        };
        let commands = match slot {
            0 => vec![
                menu.skill(S008).unwrap(),
                upgrade(1),
                upgrade(1),
                upgrade(2),
            ],
            1 => vec![
                menu.order(BuyItem(Boots1)),
                menu.order(SellItem(Boots1)),
                menu.order(BuyItem(Boots1)),
                menu.order(BuyItem(Boots2)),
            ],
            2 => vec![menu.form(S008).unwrap(), menu.skill(S008).unwrap()],
            _ => unreachable!(),
        };
        actions.extend(commands.into_iter().map(|o| from_button(slot, o)));
    }
    if slot == 0 && seq == 299 {
        let menu = Offers::for_player(&t.meta, slot.into()).unwrap();
        // The second order would need seq 300. Never carry it into battle.
        for cmd in [BuyItem(Boots1), SellItem(Boots1)] {
            actions.push(from_button(slot, menu.order(cmd)));
        }
    }
    if seq == 300 {
        // A deliberately late packet. The GUI no longer offers a button.
        assert!(Offers::for_player(&t.meta, slot.into()).is_none());
        actions.push(Action::Shop {
            round: 1,
            command: BuyItem(Boots1),
        });
    }
    if (500..540).contains(&seq) {
        actions.push(Action::Battle {
            round: 1,
            input: crate::PlayerInput {
                set_target: Some(crate::Vec2::ZERO),
                ..Default::default()
            },
        });
    } else {
        // A real idle sample immediately after a burst of one-shot orders.
        actions.push(Action::Idle);
    }
    actions
}

// The three machines issue only ordinary movement and orders. Lava, deaths,
// winner selection, gold and settlement all come from the game itself.
fn later_samples(slot: u8, t: &Timeline, last_tick_order: bool) -> Vec<Action> {
    let mut actions = Vec::new();
    match t.phase() {
        // Put A's upgrade exactly at cutoff for recovery and handoff trials.
        Phase::Shopping { round, left } => {
            let order_tick = if last_tick_order && round == 2 && slot == 0 {
                1
            } else {
                580
            };
            if left != order_tick {
                return vec![Action::Idle];
            }
            let command = match (round, slot) {
                (2, 0) | (3, 2) => BuyItem(Boots2),
                (2, 1) | (3, 0) => SellItem(Boots2),
                (2, 2) | (3, 1) => BuyItem(Boots1),
                _ => unreachable!(),
            };
            // The older request is affordable and would otherwise succeed.
            actions.push(Action::Shop {
                round: round - 1,
                command,
            });
            let menu = Offers::for_player(&t.meta, slot.into()).unwrap();
            actions.push(from_button(slot, menu.order(command)));
        }
        Phase::Battle => {
            let round = t.meta.round;
            let winner = if round == 2 { 2 } else { 1 };
            let (x, y) = [(1500, 0), (-1500, 0), (0, 1500)][slot as usize];
            let input = crate::PlayerInput {
                set_target: Some(crate::Vec2::new(
                    crate::Fix64::from_num(x),
                    crate::Fix64::from_num(y),
                )),
                ..Default::default()
            };
            if slot != winner && t.world.players[slot as usize].alive {
                return vec![Action::Battle { round, input }];
            }
            if slot == winner && round > 1 && t.next_seq == t.battle_seq + 10 {
                // No following idle sample in this tick to hide a filtering bug.
                return vec![Action::Battle {
                    round: round - 1,
                    input,
                }];
            }
        }
        _ => {}
    }
    actions.push(Action::Idle);
    actions
}

#[derive(Default)]
struct Checks {
    orders: [usize; 3],
    moved: [bool; 3],
    settled: usize,
    missed_cutoff: bool,
}

impl Checks {
    fn verify_result(&self, t: &Timeline, scheduled: u32) {
        assert_eq!(t.phase(), Phase::Finished);
        assert_eq!(t.meta.config.total_rounds, scheduled);
        assert_eq!(self.settled, scheduled as usize);
        let ranks = t.meta.final_standings().collect::<Vec<_>>();
        match scheduled {
            2 => {
                assert!(t.meta.top_score_tied());
                assert_eq!(ranks, [(1, 1, 1), (1, 2, 1), (3, 0, 0)]);
            }
            3 => {
                assert!(!t.meta.top_score_tied());
                assert_eq!(ranks, [(1, 1, 2), (2, 2, 1), (3, 0, 0)]);
            }
            _ => panic!("unsupported trial schedule"),
        }
    }

    fn check(&mut self, t: &Timeline, seq: u64, frame: &FrameData, rejected: &[(u8, Rejection)]) {
        assert_eq!(t.next_seq, seq + 1);
        if seq == 3 {
            assert_eq!(rejected, [(0, Rejection::Shop(ShopRejection::StaleOffer))]);
        } else {
            assert!(rejected.is_empty(), "seq {seq}: {rejected:?}");
        }
        for (slot, bytes) in frame {
            match Action::decode(bytes).unwrap() {
                Action::Shop { round, .. } => {
                    assert_eq!(round as usize, self.settled + 1);
                    assert!(seq + 180 < t.battle_seq);
                    self.orders[*slot as usize] += 1;
                }
                Action::Battle { round, input } => {
                    assert_eq!(round as usize, self.settled + 1);
                    assert!(seq >= 480);
                    self.moved[*slot as usize] |= input.set_target == Some(crate::Vec2::ZERO);
                }
                Action::Idle => {}
            }
        }
        if seq == 299 || seq == 599 {
            assert_eq!(self.orders, [5, 4, 2]);
            let p = &t.meta.profiles;
            assert_eq!(p[0].bound_skill(CastKey::E), Some(S008));
            assert_eq!(p[0].skill_level(S008), 3);
            assert_eq!(
                p[0].gold,
                60 - S008.learn_cost()
                    - 2 * S008.upgrade_cost()
                    - S008.upgrade_cost_per_level()
                    - Boots1.def().cost
            );
            assert_eq!(
                p[1].gold,
                60 - 2 * Boots1.def().cost + Boots1.def().sell - Boots2.def().cost
            );
            assert_eq!(p[2].bound_skill(CastKey::E), Some(S008));
            assert_eq!(p[2].gold, 60 - S008.learn_cost());
            let players = &t.world.players;
            assert_eq!(players[0].items, [Boots1]);
            assert_eq!(players[1].items, [Boots2]);
            assert!(players[2].items.is_empty());
            assert!(players[2].forms[S008.as_u32() as usize]);
        }
        if seq == 299 {
            assert_eq!(t.phase(), Phase::Transition { left: 180 });
        }
        if seq == 479 {
            assert_eq!(t.world.time(), crate::Fix64::ZERO);
        }
        if seq == 599 {
            assert_eq!(self.moved, [true; 3]);
            assert_eq!(t.world.time(), crate::Fix64::from_num(crate::TICK) * 120);
        }
        if t.meta.round_placements.len() != self.settled {
            self.settled += 1;
            assert_eq!(t.meta.round_placements.len(), self.settled);
            assert_eq!(t.world.round_winners(), [[1], [2], [1]][self.settled - 1]);
            let scores = t.meta.profiles.iter().map(|p| p.score).collect::<Vec<_>>();
            assert_eq!(scores, [[0, 1, 0], [0, 1, 1], [0, 2, 1]][self.settled - 1]);
            assert_eq!(
                t.meta.profiles.iter().map(|p| p.gold).collect::<Vec<_>>(),
                [[36, 59, 56], [41, 77, 61], [59, 82, 66]][self.settled - 1]
            );
            assert_eq!(t.phase() == Phase::Finished, self.settled == t.meta.config.total_rounds as usize);
        }
        if t.phase() == (Phase::Transition { left: 180 }) && self.settled > 0 {
            let mut expected = [5, 4, 2].map(|v| v + self.settled);
            if self.missed_cutoff {
                expected[0] -= 1;
            }
            assert_eq!(self.orders, expected);
            let players = &t.world.players;
            assert!(players.iter().all(|p| p.alive && p.move_target.is_none()));
            if self.settled == 1 {
                assert_eq!(players[0].items, [Boots2]);
                assert!(players[1].items.is_empty());
                assert_eq!(players[2].items, [Boots1]);
            } else {
                assert!(players[0].items.is_empty());
                assert_eq!(players[1].items, [Boots1]);
                assert_eq!(players[2].items, [Boots2]);
            }
        }
    }
}

#[test]
fn real_input_fifo_charges_once_per_valid_offer_across_all_three_slots() {
    run_match(3, None);
}

#[test]
fn tied_last_round_stops_all_three_slots_even_after_a_missed_cutoff() {
    for gap in [None, Some(200), Some(351)] {
        run_match(2, gap);
    }
}

#[test]
fn rejoin_around_second_cutoff_preserves_orders_and_scheduled_third_round() {
    // C stops 120 ticks before cutoff. Return during shopping, frozen
    // transition, or battle. All gaps are beyond the 60-frame history.
    for gap in [100, 120, 200, 300, 351] {
        run_match(3, Some(gap));
    }
}

fn run_match(rounds: u32, gap: Option<u64>) {
    use crate::steam::test_wire::{Mailbox, MemoryTransport};
    let mail = Mailbox::default();
    let peer = |id| Peer::Steam { id, conn: None };
    let wire = |id| MemoryTransport {
        peer: peer(id),
        mail: mail.clone(),
    };
    let mut host = HostLockstep::new(wire(100), 3, true);
    host.set_client_identities(&[Some(200), Some(300)]);
    let mut b = ClientLockstep::new(wire(200), 1, peer(100));
    let mut c = ClientLockstep::new(wire(300), 2, peer(100));
    let (mut a_state, mut b_state, mut c_state, opening) =
        super::tests::start_trio(&mut host, &mut b, &mut c, rounds);
    let mut checks = Checks::default();
    let mut buf = vec![0; 256 * 1024];
    let mut away = false;
    let mut recovered = false;
    let bad = Action::Shop {
        round: 1,
        command: BuyItem(Boots1),
    }
    .encode();
    // C claims B's slot. A delayed RoomState also tries to submit an order.
    c.transport_mut()
        .send_to(
            &net::Packet::Input {
                index: 1,
                bytes: bad.clone(),
            }
            .encode(),
            &peer(100),
        )
        .unwrap();
    c.send_room_state(true, false, &bad).unwrap();
    c.send_input(
        &Action::Shop {
            round: 2,
            command: BuyItem(Boots1),
        }
        .encode(),
    )
    .unwrap();
    c.send_input(&bad[..13]).unwrap();
    for seq in 1..MATCH_LIMIT {
        if gap.is_some()
            && a_state.phase()
                == (Phase::Shopping {
                    round: 2,
                    left: 120,
                })
        {
            c.send_leave(300).unwrap();
            away = true;
        }
        if away && Some(seq - c.expect_seq()) == gap {
            assert!(seq - c.expect_seq() > host.frame_buf_capacity as u64);
            c.send_reconnect_req(300).unwrap();
            a_state.poll_host(&mut host, &opening, &mut buf).unwrap();
            assert!(c_state
                .poll_rejoin(&mut c, &opening, 100, &mut buf)
                .unwrap());
            assert_eq!(c.expect_seq(), seq);
            assert!(c_state.save() == a_state.save());
            recovered = true;
            away = false;
        }
        for action in samples(0, &a_state, gap.is_some()) {
            host.set_local_input(Some(action.encode()));
        }
        for action in samples(1, &b_state, gap.is_some()) {
            b.send_input(&action.encode()).unwrap();
        }
        if !away {
            for action in samples(2, &c_state, gap.is_some()) {
                c.send_input(&action.encode()).unwrap();
            }
        }
        a_state.poll_host(&mut host, &opening, &mut buf).unwrap();
        if seq == 1 {
            assert!(a_state.meta.profiles.iter().all(|p| p.gold == 60));
        }
        let (emitted, entries) = host.try_emit().unwrap();
        assert_eq!(emitted, seq);
        let rejected = a_state.apply_host_frame(&mut host, seq, &entries).unwrap();
        checks.check(&a_state, seq, &entries, &rejected);
        for (client, t) in [(&mut b, &mut b_state), (&mut c, &mut c_state)]
            .into_iter()
            .take(if away { 1 } else { 2 })
        {
            let frame = client.step_frame(&mut buf).unwrap().unwrap();
            assert_eq!(frame, entries);
            assert_eq!(t.apply_frame(seq, &frame).unwrap(), rejected);
            assert!(t.save() == a_state.save());
        }
        if a_state.phase() == Phase::Finished {
            break;
        }
    }
    assert_eq!(recovered, gap.is_some());
    for t in [&a_state, &b_state, &c_state] {
        checks.verify_result(t, rounds);
    }
    assert!(host.try_emit().is_none());
}

#[test]
fn malformed_authority_frames_are_atomic() {
    let mut t = Timeline::start(super::super::tests::config(), 3, crate::STEAM_SEED).unwrap();
    t.apply(0, &[]).unwrap();
    let before = t.save();
    let buy = Action::Shop {
        round: 1,
        command: BuyItem(Boots1),
    }
    .encode();
    for last in [
        (2, vec![b'S']),
        (1, Action::Idle.encode()),
        (3, Action::Idle.encode()),
    ] {
        let frame = vec![(0, buy.clone()), (1, Action::Idle.encode()), last];
        assert_eq!(t.apply_frame(1, &frame), Err(FrameError::InvalidSlot));
        assert!(before == t.save());
    }
}
