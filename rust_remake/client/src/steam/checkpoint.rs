//! Hash the battle tick at the client comparison point. Commit recovery only
//! after settlement and replay recording have completed.
use super::{
    uses_steam_round_boundary, MatchPhase, MatchState, World, SNAPSHOT_BROADCAST_EVERY,
    SNAPSHOT_EVERY,
};
use game_core::world_ser::{pack_snapshot, state_hash_bytes, world_to_bytes};
use net::{HostLockstep, Transport};

#[must_use]
pub(crate) struct Checkpoint {
    sampled_world: Option<Vec<u8>>,
    broadcast_due: bool,
}

impl Checkpoint {
    pub(crate) fn sample<T: Transport>(
        host: &mut HostLockstep<T>,
        world: &World,
        seq: u64,
        count: u64,
    ) -> Self {
        let sampled_world = (count % SNAPSHOT_EVERY == 0).then(|| {
            let bytes = world_to_bytes(world);
            host.broadcast_state_hash(seq, state_hash_bytes(&bytes));
            bytes
        });
        Self {
            sampled_world,
            broadcast_due: count % SNAPSHOT_BROADCAST_EVERY == 0,
        }
    }

    pub(crate) fn publish<T: Transport>(
        self,
        host: &mut HostLockstep<T>,
        world: &World,
        meta: &MatchState,
        terminal: bool,
    ) {
        let bytes = if terminal {
            // Settlement drains the kill queue. Never pair pre-settlement bytes with new scores.
            world_to_bytes(world)
        } else if let Some(bytes) = self.sampled_world {
            bytes
        } else {
            return;
        };
        let snapshot = pack_snapshot(&bytes, meta);
        let send_result = terminal
            && meta.phase == MatchPhase::Finished
            && uses_steam_round_boundary(true, world, meta);
        if self.broadcast_due || send_result {
            host.broadcast_snapshot(snapshot, host.next_seq(), 0xff);
        } else {
            host.set_snapshot(snapshot, host.next_seq());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam::SteamMigrationOrigin;
    use crate::{authority_inputs, settle_steam_round_frame, Fix64, MatchConfig, MatchPhase, Vec2};
    use net::{ClientLockstep, Packet, Peer};
    use std::{collections::VecDeque, io};

    fn peer(id: u64) -> Peer {
        Peer::Steam { id, conn: None }
    }

    #[derive(Default)]
    struct Wire {
        sent: Vec<(Peer, Vec<u8>)>,
        inbox: VecDeque<Vec<u8>>,
    }

    impl Transport for Wire {
        fn send_to(&mut self, bytes: &[u8], dest: &Peer) -> io::Result<usize> {
            self.sent.push((*dest, bytes.to_vec()));
            Ok(bytes.len())
        }
        fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
            Ok(self.inbox.pop_front().map(|bytes| {
                buf[..bytes.len()].copy_from_slice(&bytes);
                (bytes.len(), peer(100))
            }))
        }
        fn local(&self) -> Peer {
            peer(100)
        }
    }

    // Start one tick before the boundary, including hosts whose local counter
    // restarted on takeover. Both peers receive the real serialized packets.
    fn check_tick(mode: u8, next: u64, count: u64, terminal: bool, last: bool) {
        let mut world = World::new(3, 21);
        world.configure_mode(mode);
        world.obstacles.clear();
        world.ice.clear();
        if terminal {
            for (slot, x) in [(1, 1800), (2, -1800)] {
                let player = &mut world.players[slot];
                player.pos = Vec2::new(Fix64::from_num(x), Fix64::ZERO);
                player.hp = Fix64::from_num(0.05);
                player.last_hit_by = Some(0);
            }
        }
        let config = MatchConfig {
            game_mode: mode,
            total_rounds: if last { 1 } else { 3 },
            ..MatchConfig::default()
        };
        let mut meta = MatchState::new(config, &[0, 1, 2], 8);
        meta.enter_first_round();
        let start = pack_snapshot(&world_to_bytes(&world), &meta);
        let mut host = HostLockstep::takeover(
            ClientLockstep::new(Wire::default(), 0, peer(400)),
            0,
            3,
            vec![1, 2],
            vec![Some(peer(200)), Some(peer(300))],
            vec![false, false],
            vec![Some(200), Some(300)],
            Some((start.clone(), next - 1)),
        );
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, next - 1);
        world.step(authority_inputs(3, frame), Fix64::from_num(1.0 / 60.0));
        let before = world_to_bytes(&world);
        let checkpoint = Checkpoint::sample(&mut host, &world, seq, count);
        let ended = settle_steam_round_frame(&mut world, &mut meta, seq);
        assert_eq!(ended, terminal);
        checkpoint.publish(&mut host, &world, &meta, ended);
        let settled = pack_snapshot(&world_to_bytes(&world), &meta);
        let periodic = count % 30 == 0;
        let broadcast = count % 150 == 0 || (terminal && last);
        if terminal {
            assert_eq!(
                meta.phase,
                if last {
                    MatchPhase::Finished
                } else {
                    MatchPhase::Learning
                }
            );
            assert_eq!(meta.profiles[0].total_kills, 2);
            assert_ne!(
                before,
                world_to_bytes(&world),
                "settlement must drain the kill queue"
            );
        }
        let (bytes, cached_seq) = host.current_snapshot().unwrap();
        if periodic || terminal {
            assert_eq!(*cached_seq, next);
            assert!(
                bytes == &settled,
                "host cache must contain the final World and Meta"
            );
        } else {
            assert_eq!(*cached_seq, seq);
            assert!(bytes == &start);
        }
        for slot in [1u8, 2] {
            let inbox: VecDeque<_> = host
                .transport_ref()
                .sent
                .iter()
                .filter(|(dest, _)| *dest == peer(100 + 100 * u64::from(slot)))
                .map(|(_, bytes)| bytes.clone())
                .collect();
            let snapshots = inbox
                .iter()
                .filter(|b| matches!(Packet::decode(b), Some(Packet::Snapshot { .. })))
                .count();
            assert_eq!(
                snapshots,
                usize::from(broadcast),
                "next={next} count={count} slot={slot}"
            );
            let mut client = ClientLockstep::new(
                Wire {
                    inbox,
                    ..Wire::default()
                },
                slot,
                peer(100),
            );
            client.set_start_seq(seq);
            let mut buf = vec![0; 256 * 1024];
            assert!(client.step_frame(&mut buf).unwrap().is_some());
            assert_eq!(client.expect_seq(), next);
            assert_eq!(
                client.take_state_hash_for(seq),
                periodic.then(|| state_hash_bytes(&before))
            );
            let snapshot = client.take_takeover_world();
            assert_eq!(snapshot.is_some(), broadcast);
            if let Some(recovery) = snapshot {
                assert_eq!(recovery.seq, next);
                assert_eq!(
                    recovery.meta.phase, meta.phase,
                    "next={next} count={count} slot={slot}"
                );
                assert!(pack_snapshot(&world_to_bytes(&recovery.world), &recovery.meta) == settled);
                assert_eq!(recovery.meta.round_placements, meta.round_placements);
                assert_eq!(recovery.meta.profiles[0].score, meta.profiles[0].score);
            }
        }
    }

    #[test]
    fn stale_fighting_snapshot_cannot_undo_settlement_on_promotion() {
        let mut world = World::new(3, 21);
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        meta.enter_first_round();
        for p in &mut world.players[1..] {
            p.alive = false;
        }
        let stale = Packet::Snapshot {
            world_bytes: pack_snapshot(&world_to_bytes(&world), &meta),
            seq: 900,
            your_index: 0xff,
        }
        .encode();
        assert!(settle_steam_round_frame(&mut world, &mut meta, 899));
        let settled = pack_snapshot(&world_to_bytes(&world), &meta);
        // A peer that missed frame 899 only knows the outcome via the first
        // snapshot. A late pre-settlement copy must not erase that evidence.
        let mut behind = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        behind.enter_first_round();
        let mut cli = ClientLockstep::new(Wire::default(), 1, peer(100));
        cli.set_start_seq(899);
        let mut buf = vec![0; 256 * 1024];
        cli.transport_mut().inbox.push_back(
            Packet::Snapshot {
                seq: 900,
                your_index: 0xff,
                world_bytes: settled.clone(),
            }
            .encode(),
        );
        cli.pump_frames(&mut buf).unwrap();
        let mut origin = SteamMigrationOrigin::capture(&mut cli, 1);
        cli.transport_mut().inbox.push_back(stale.clone());
        cli.pump_frames(&mut buf).unwrap();
        let recovered = origin.take_baseline(&mut cli, &behind, 1).unwrap();
        assert_eq!(
            (recovered.seq, recovered.meta.phase),
            (900, MatchPhase::Learning)
        );
        assert!(recovered.meta.to_bytes() == meta.to_bytes());

        for slot in [1u8, 2] {
            for leave in [false, true] {
                let mut packets = vec![stale.clone()];
                if leave {
                    packets.push((Packet::Leave { identity: 100 }).encode());
                }
                let mut cli = ClientLockstep::new(
                    Wire {
                        inbox: packets.into(),
                        ..Wire::default()
                    },
                    slot,
                    peer(100),
                );
                cli.set_start_seq(900);
                let mut buf = vec![0; 256 * 1024];
                cli.pump_learning(&mut buf).unwrap();
                assert_eq!(cli.take_host_left(), leave.then_some(100));
                let mut origin = SteamMigrationOrigin::capture(&mut cli, slot);
                assert!(origin.baseline.is_some());
                // A second copy can be queued between selection and promotion.
                cli.transport_mut().inbox.push_back(stale.clone());
                cli.pump_learning(&mut buf).unwrap();
                assert!(cli.cached_snapshot().is_some());
                assert!(origin.take_baseline(&mut cli, &meta, slot).is_none());
                let host = HostLockstep::takeover(
                    cli,
                    slot,
                    3,
                    vec![0, 3 - slot],
                    vec![None, None],
                    vec![true, true],
                    vec![Some(100), Some(100 * u64::from(4 - slot))],
                    Some((settled.clone(), 900)),
                );
                assert!(host.current_snapshot().unwrap().0 == settled);
                assert_eq!(host.next_seq(), 900);
            }
        }
    }

    #[test]
    fn late_same_sequence_shop_trade_is_preserved_on_promotion() {
        use game_core::item::ItemId;
        let world = World::new(3, 21);
        let mut current = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        current.enter_first_round();
        current.finish_round(vec![0, 1, 2]);
        let snapshot = |m: &MatchState| {
            Packet::Snapshot {
                seq: 900,
                your_index: 0xff,
                world_bytes: pack_snapshot(&world_to_bytes(&world), m),
            }
            .encode()
        };
        let mut cli = ClientLockstep::new(Wire::default(), 2, peer(100));
        cli.set_start_seq(900);
        let mut buf = vec![0; 256 * 1024];
        cli.transport_mut().inbox.push_back(snapshot(&current));
        cli.pump_learning(&mut buf).unwrap();
        let mut origin = SteamMigrationOrigin::capture(&mut cli, 1);
        let mut updated = current.clone();
        assert!(updated.profiles[2].buy_item(ItemId::Boots1));
        cli.transport_mut().inbox.push_back(snapshot(&updated));
        cli.pump_learning(&mut buf).unwrap();
        let accepted = origin.take_baseline(&mut cli, &current, 1).unwrap();
        assert_eq!(
            accepted.index, 1,
            "preserve the World slot rather than the uplink slot"
        );
        assert_eq!(accepted.meta.profiles[2].items, [ItemId::Boots1]);
        assert!(cli.cached_snapshot().is_none());
    }

    #[test]
    fn takeover_preserves_both_round_winners_and_finishes_in_a_draw() {
        use crate::{prepare_battle_world, PlayerInput, STEAM_SEED};
        use game_core::world_ser::snapshot_from_bytes;
        // Recreate the historical 900 + 783 tick FFA. B wins the first,
        // C the second. Dropping B's win would incorrectly give C sole first place.
        let cfg = MatchConfig {
            total_rounds: 2,
            gold_per_round_win: 0,
            ..MatchConfig::default()
        };
        let mut world = World::new(3, STEAM_SEED);
        world.configure_mode(cfg.game_mode);
        world.configure_shrink(cfg.shrink_delay_secs, cfg.shrink_total_secs);
        world.configure_regen(cfg.base_regen);
        world.configure_mults(cfg.damage_mult, cfg.knockback_mult, cfg.lava_damage_mult);
        world.configure_terrain(cfg.pillar_mode, cfg.ice_mode);
        let mut meta = MatchState::new(cfg, &[0, 1, 2], 8);
        meta.begin_first_round_config();
        assert!(meta.tick_learning(75.0));
        prepare_battle_world(&mut world, &meta);
        let targets: Vec<_> = world
            .players
            .iter()
            .map(|p| p.pos * Fix64::from_num(2))
            .collect();
        let dt = Fix64::from_num(1.0 / 60.0);
        for tick in 0..900 {
            let mut inputs = vec![PlayerInput::default(); 3];
            for (id, start) in [117, 104, 103].into_iter().enumerate() {
                if tick >= start && world.players[id].alive {
                    inputs[id].set_target = Some(targets[id]);
                }
            }
            world.step(inputs, dt);
            assert_eq!(world.round_over(), tick == 899, "tick={tick}");
        }
        let old = pack_snapshot(&world_to_bytes(&world), &meta);
        assert!(settle_steam_round_frame(&mut world, &mut meta, 899));
        assert_eq!(meta.profiles[1].score, 1);
        let committed = pack_snapshot(&world_to_bytes(&world), &meta);
        let mut reference = None;
        for (slot, packet) in [(1, &committed), (1, &old), (2, &old), (2, &committed)] {
            let inbox = [Packet::Snapshot {
                seq: 900,
                your_index: 0xff,
                world_bytes: packet.clone(),
            }
            .encode()]
            .into();
            let mut cli = ClientLockstep::new(
                Wire {
                    inbox,
                    ..Wire::default()
                },
                slot,
                peer(100),
            );
            cli.set_start_seq(900);
            cli.pump_learning(&mut vec![0; 256 * 1024]).unwrap();
            let mut origin = SteamMigrationOrigin::capture(&mut cli, slot);
            let selection = origin.take_baseline(&mut cli, &meta, slot);
            assert_eq!(selection.is_some(), packet == &committed);
            let chosen = selection
                .map(|r| pack_snapshot(&world_to_bytes(&r.world), &r.meta))
                .unwrap_or_else(|| committed.clone());
            let (mut next_world, mut next_meta) = snapshot_from_bytes(&chosen).unwrap();
            assert!(next_meta.tick_learning(75.0));
            prepare_battle_world(&mut next_world, &next_meta);
            let goals: Vec<_> = next_world
                .players
                .iter()
                .map(|p| p.pos * Fix64::from_num(2))
                .collect();
            let mut trace = Vec::new();
            for tick in 0..783 {
                let mut inputs = vec![PlayerInput::default(); 3];
                for id in [0, 1] {
                    if next_world.players[id].alive {
                        inputs[id].set_target = Some(goals[id]);
                    }
                }
                trace.push(
                    inputs
                        .iter()
                        .map(game_core::netcode::encode_player_input)
                        .collect::<Vec<_>>(),
                );
                next_world.step(inputs, dt);
                assert_eq!(next_world.round_over(), tick == 782, "tick={tick}");
            }
            assert!(settle_steam_round_frame(
                &mut next_world,
                &mut next_meta,
                1682
            ));
            assert_eq!(
                next_meta
                    .profiles
                    .iter()
                    .map(|p| p.score)
                    .collect::<Vec<_>>(),
                [0, 1, 1]
            );
            assert_eq!(
                (next_meta.phase, next_meta.config.total_rounds),
                (MatchPhase::Finished, 2)
            );
            assert!(next_meta.top_score_tied());
            let result = (trace, next_meta.to_bytes(), world_to_bytes(&next_world));
            assert!(&result == reference.get_or_insert_with(|| result.clone()));
        }
    }

    #[test]
    fn periodic_terminal_only_broadcasts_settled_round() {
        for mode in [1, 5] {
            for n in [899, 900, 901, 1499, 1500, 1501] {
                check_tick(mode, n, n, true, false);
            }
            check_tick(mode, 937, 150, true, false);
            check_tick(mode, 900, 30, true, false);
        }
    }

    #[test]
    fn finished_result_sent_once_even_on_broadcast_tick() {
        for mode in [1, 5] {
            for n in [899, 900, 901] {
                check_tick(mode, n, n, true, true);
            }
        }
    }

    #[test]
    fn nonterminal_keeps_host_counter_cadence_across_takeover() {
        for (next, count) in [(900, 29), (901, 30), (902, 150)] {
            check_tick(1, next, count, false, false);
        }
    }
}
