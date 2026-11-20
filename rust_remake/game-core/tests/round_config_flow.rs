use game_core::fix::{Fix64, Vec2};
use game_core::item::ItemId;
use game_core::meta::{MatchConfig, MatchPhase, MatchState};
use game_core::progress::PlayerConfig;
use game_core::skill::{CastKey, SkillId};
use game_core::world::{PlayerInput, World};
use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, state_hash, world_to_bytes};

// Mirrors Game::settle_round for mode 1. Callers exercise the world and match
// state here; client scheduling, rendering and transport are outside this test.
fn settle_default_round(world: &mut World, meta: &mut MatchState) {
    for (killer, victim) in world.take_kills() {
        meta.register_kill(killer);
        meta.register_death(victim);
        if let Some(id) = world.assist_damager_of(victim, killer) {
            meta.register_assists(victim, killer, &[id]);
        }
    }
    for id in 0..world.players.len() {
        let damage = world.round_damage_of(id as u32);
        meta.register_damage_score(id as u32, damage);
        meta.profiles[id].total_damage += damage;
    }
    for id in world.round_winners() { meta.register_round_win(id); }
    meta.finish_round(world.placement());
}

#[test]
fn purchases_survive_config_sync_and_round_reset_on_two_worlds() {
    let mut host_meta = MatchState::new(MatchConfig::default(), &[0, 1], 8);
    host_meta.enter_first_round();
    host_meta.finish_round(vec![0, 1]);
    assert_eq!(host_meta.phase, MatchPhase::Learning);

    // Supply enough gold to focus this scenario on the round/config lifecycle.
    let profile = &mut host_meta.profiles[0];
    profile.gold = 100;
    assert!(profile.purchase_skill(CastKey::D, SkillId::S002));
    assert!(profile.upgrade_skill(SkillId::S002, 5));
    assert!(profile.buy_item(ItemId::Boots1));
    let sent = PlayerConfig::from_profile(profile);
    let received = PlayerConfig::decode(&sent.encode()).expect("decode transmitted config");
    assert_eq!(received, sent);

    let mut client_meta = host_meta.clone();
    client_meta.profiles[0].gold = 0;
    client_meta.profiles[0].items.clear();
    client_meta.profiles[0].skill_levels[SkillId::S002.as_u32() as usize] = 0;
    client_meta.profiles[0].key_slots[CastKey::D.as_u32() as usize] = None;
    received.apply_to(&mut client_meta.profiles[0]);
    assert_eq!(PlayerConfig::from_profile(&client_meta.profiles[0]), sent);

    assert!(host_meta.tick_learning(60.0));
    assert!(client_meta.tick_learning(60.0));
    assert_eq!((host_meta.round, host_meta.phase), (2, MatchPhase::Fighting));
    assert_eq!((client_meta.round, client_meta.phase), (2, MatchPhase::Fighting));
    let mut worlds = [World::new(2, 101), World::new(2, 101)];
    for (world, meta) in worlds.iter_mut().zip([&host_meta, &client_meta]) {
        for (player, profile) in world.players.iter_mut().zip(&meta.profiles) {
            player.apply_profile_sync(profile);
        }
        world.round_number = meta.round;
        world.reset_round();
        assert_eq!(world.players[0].skill_levels[SkillId::S002.as_u32() as usize], 2);
        assert!(world.players[0].item_fx.speed_add > 0.0);
    }
    let dt = Fix64::from_num(1.0 / 60.0);
    for tick in 0..60 {
        let input = PlayerInput {
            set_target: Some(Vec2::new(Fix64::from_num(100), Fix64::ZERO)),
            cast: if tick == 0 { Some((SkillId::S002, Some(Vec2::new(Fix64::from_num(100), Fix64::ZERO)))) } else { None },
            ..Default::default()
        };
        for world in &mut worlds { world.step(vec![input.clone(), PlayerInput::default()], dt); }
        assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "worlds diverged at tick {tick}");
    }
}

#[test]
fn three_round_match_settles_purchases_and_restores_between_rounds() {
    let config = MatchConfig {
        total_rounds: 3,
        starting_gold: 100,
        gold_per_round: 10,
        gold_per_round_win: 0,
        ..Default::default()
    };
    let mut meta = MatchState::new(config, &[0, 1], 8);
    let mut world = World::new(2, 21);
    meta.begin_first_round_config();
    assert_eq!(meta.phase, MatchPhase::Learning);
    assert_eq!(meta.profiles[0].gold, 100);
    assert!(meta.tick_learning(100.0));
    let dt = Fix64::from_num(1.0 / 60.0);

    for (round, winner) in [(1, 0usize), (2, 1usize), (3, 0usize)] {
        assert_eq!((meta.round, meta.phase), (round, MatchPhase::Fighting));
        let loser = 1 - winner;
        world.players[winner].pos = Vec2::ZERO;
        world.players[loser].hp = Fix64::from_num(1);
        world.players[loser].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
        for _ in 0..600 {
            if world.round_over() { break; }
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        assert!(world.round_over(), "round {round} must end");
        assert_eq!(world.round_winners(), vec![winner as u32]);
        let placement = world.placement();
        assert_eq!(placement, vec![winner as u32, loser as u32]);
        for id in world.round_winners() { meta.register_round_win(id); }
        meta.finish_round(placement);
        assert_eq!(meta.round_placements.len(), round as usize);
        if round == 3 {
            assert_eq!(meta.phase, MatchPhase::Finished);
            assert_eq!(meta.final_ranking()[0].0, 0);
            assert_eq!(meta.profiles[0].gold, 125);
            assert_eq!(meta.profiles[1].gold, 130);
            break;
        }
        assert_eq!(meta.phase, MatchPhase::Learning);
        if round == 1 { assert!(meta.profiles[0].buy_item(ItemId::Boots1)); }

        // Reconnect-style serialization during learning: continue from restored data.
        let bytes = pack_snapshot(&world_to_bytes(&world), &meta);
        let (restored_world, restored_meta) = snapshot_from_bytes(&bytes).expect("restore match snapshot");
        assert_eq!(state_hash(&world), state_hash(&restored_world));
        assert_eq!(meta.round_placements, restored_meta.round_placements);
        assert_eq!(PlayerConfig::from_profile(&meta.profiles[0]), PlayerConfig::from_profile(&restored_meta.profiles[0]));
        world = restored_world;
        meta = restored_meta;
        assert!(meta.tick_learning(100.0));
        for (player, profile) in world.players.iter_mut().zip(&meta.profiles) { player.apply_profile_sync(profile); }
        world.round_number = meta.round;
        world.reset_round();
        assert_eq!(world.alive_count(), 2);
        assert!(world.players[0].item_fx.speed_add > 0.0);
    }
}

#[test]
fn audit_normal_mode_damage_does_not_grant_avatar_points() {
    let config = MatchConfig { game_mode: 1, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1], 8);
    meta.register_damage_score(0, 40.0);
    assert_eq!(meta.profiles[0].damage_this_round, 40.0, "damage must remain available for damage-gold settlement");
    assert_eq!(meta.profiles[0].score, 0, "AUDIT_NORMAL_DAMAGE_POINTS: normal damage alone should not award avatar-mode points");
}

#[test]
fn avatar_mode_keeps_damage_points() {
    let config = MatchConfig { game_mode: 3, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1], 8);
    meta.register_damage_score(0, 40.0);
    assert_eq!(meta.profiles[0].damage_this_round, 40.0);
    assert_eq!(meta.profiles[0].score, 2);
}
