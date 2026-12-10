use game_core::fix::{Fix64, Vec2};
use game_core::item::ItemId;
use game_core::meta::{MatchConfig, MatchPhase, MatchState};
use game_core::progress::PlayerConfig;
use game_core::skill::{CastKey, SkillId};
use game_core::world::{PlayerInput, World};
use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, state_hash, world_to_bytes};

#[test]
fn queued_cast_respects_immediate_cast_restrictions() {
    use game_core::player::{BuffKind, Cmd};
    let dt = Fix64::from_num(1.0 / 60.0);
    let skill = SkillId::S002;
    for restriction in [Some(BuffKind::Tied), Some(BuffKind::Silenced), None] {
        let mut queued = World::new(2, 991);
        let player = &mut queued.players[0];
        if let Some(buff) = restriction {
            player.add_buff(buff, 5.0);
        } else {
            player.silenced_trees[skill.tree().index()] = Fix64::from_num(5.0);
        }
        let target = Some(player.pos + Vec2::new(Fix64::from_num(60), Fix64::ZERO));
        let mut immediate = queued.clone();
        immediate.step(vec![PlayerInput { cast: Some((skill, target)), ..Default::default() }, PlayerInput::default()], dt);
        queued.step(vec![PlayerInput { queued: vec![Cmd::Cast(skill, target)], ..Default::default() }, PlayerInput::default()], dt);
        assert!(!immediate.players[0].caster.is_busy(), "immediate cast under {restriction:?}");
        assert!(!queued.players[0].caster.is_busy(), "queued cast under {restriction:?}");
        assert!(queued.players[0].cmd_empty(), "failed queue entries are consumed");
        assert_eq!(queued.players[0].caster.cooldown_remaining(skill), Fix64::ZERO);
    }
}

#[test]
fn queued_f_cast_uses_avatar_and_king_skills() {
    use game_core::player::Cmd;
    let dt = Fix64::from_num(1.0 / 60.0);
    for (mode, expected) in [(3, SkillId::S020), (4, SkillId::S021)] {
        let mut world = World::new(3, 991);
        world.configure_mode(mode);
        if mode == 3 {
            world.set_roles(Some(0), &[]);
        } else {
            world.set_roles(None, &[0, 1]);
        }
        world.step(vec![PlayerInput { queued: vec![Cmd::Cast(SkillId::S001, None)], ..Default::default() }, PlayerInput::default(), PlayerInput::default()], dt);
        for _ in 0..60 { world.step(vec![PlayerInput::default(); 3], dt); }
        assert!(world.players[0].caster.cooldown_remaining(expected) > Fix64::ZERO, "mode {mode} must use {expected:?}");
        assert_eq!(world.players[0].caster.cooldown_remaining(SkillId::S001), Fix64::ZERO);
    }
}

#[test]
fn next_round_starts_without_previous_knockback() {
    let mut world = World::new(3, 991);
    world.players[0].kb_vel = Vec2::new(Fix64::from_num(180), Fix64::ZERO);
    world.players[1].alive = false;
    world.players[2].alive = false;
    assert!(world.round_over());

    world.reset_round();
    let spawn = world.players[0].pos;
    world.step(vec![PlayerInput::default(); 3], Fix64::from_num(1.0 / 60.0));
    assert_eq!(world.players[0].pos, spawn, "no movement input on the first frame");
    assert_eq!(world.players[0].kb_vel, Vec2::ZERO);
}

#[test]
fn next_round_clears_previous_skill_tree_silence() {
    let mut world = World::new(3, 991);
    let tree = game_core::skill::SkillTree::D;
    world.players[0].silenced_trees[tree.index()] = Fix64::from_num(2);
    world.players[1].alive = false;
    world.players[2].alive = false;
    assert!(world.round_over());
    assert!(world.players[0].tree_silenced(tree));

    world.reset_round();
    assert!(!world.players[0].tree_silenced(tree), "the previous round's silence carried over");
}

#[test]
fn next_round_clears_active_dash_and_windwalk_flags() {
    let dt = Fix64::from_num(1.0 / 60.0);
    let target = Vec2::new(Fix64::from_num(360), Fix64::ZERO);
    for (skill, alternate, aim) in [
        (SkillId::S010, false, None),
        (SkillId::S010, true, None),
        (SkillId::S012, false, Some(target)),
    ] {
        let mut world = World::new(3, 991);
        world.configure_shrink(1000.0, 90.0);
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = -target;
        world.players[2].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(360));
        world.players[0].forms[skill.as_u32() as usize] = alternate;
        let active = |world: &World| {
            let player = &world.players[0];
            match (skill, alternate) {
                (SkillId::S010, false) => player.charging,
                (SkillId::S010, true) => player.parry_ready,
                _ => player.burning,
            }
        };
        world.step(
            vec![
                PlayerInput { cast: Some((skill, aim)), ..Default::default() },
                PlayerInput::default(),
                PlayerInput::default(),
            ],
            dt,
        );
        for _ in 0..60 {
            if active(&world) {
                break;
            }
            world.step(vec![PlayerInput::default(); 3], dt);
        }
        assert!(active(&world), "{skill:?} alternate={alternate} must activate");
        for player in &mut world.players[1..] {
            player.pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            player.hp = Fix64::from_num(0.1);
        }
        world.step(vec![PlayerInput::default(); 3], dt);
        assert!(world.round_over() && world.players[0].alive && active(&world));

        world.reset_round();
        let player = &world.players[0];
        assert!(!active(&world), "{skill:?} alternate={alternate} carried a flag across rounds");
        assert!(!player.stealth());
        assert!(player.kick.is_none() && player.control.is_none());
        assert_eq!(player.windwalk_state, Fix64::ZERO);
        assert_eq!(player.parry_cd, Fix64::ZERO);
    }
}

#[test]
fn deathmatch_respawn_ends_active_windwalk() {
    let dt = Fix64::from_num(1.0 / 64.0);
    let windwalk = SkillId::S010;
    let idle = vec![PlayerInput::default(); 3];
    for alternate in [false, true] {
        let mut world = World::new(3, 991);
        world.configure_mode(2);
        world.configure_shrink(1000.0, 90.0);
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].forms[windwalk.as_u32() as usize] = alternate;
        world.players[0].dur_mult = 2.0;
        let mut inputs = idle.clone();
        inputs[0].cast = Some((windwalk, None));
        world.step(inputs, dt);
        assert!(world.players[0].windwalk_state > Fix64::from_num(4.0) + dt);
        assert!(world.players[0].stealth());

        world.players[0].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
        world.players[0].hp = Fix64::from_num(0.1);
        world.step(idle.clone(), dt);
        assert!(!world.players[0].alive && !world.round_over());
        for _ in 0..255 {
            world.step(idle.clone(), dt);
        }
        assert!(!world.players[0].alive && world.players[0].stealth());
        world.step(idle.clone(), dt);

        let player = &world.players[0];
        assert!(player.alive);
        assert!(!player.stealth() && !player.charging && !player.parry_ready);
        assert_eq!(player.windwalk_state, Fix64::ZERO);
        assert_eq!(player.parry_cd, Fix64::ZERO);
        assert!(player.kick.is_none());
    }
}

#[test]
fn next_king_round_clears_the_previous_king_death_penalty() {
    let mut world = World::new(4, 993);
    world.configure_mode(4);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    for (slot, player) in world.players.iter_mut().enumerate() {
        player.team = (slot / 2) as u8;
    }
    world.set_roles(None, &[0, 2]);
    let dt = Fix64::from_num(1.0 / 60.0);
    let lava = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[0].pos = lava;
    world.players[0].hp = Fix64::from_num(0.1);
    world.step(vec![PlayerInput::default(); 4], dt);
    assert!(!world.players[0].alive && !world.round_over());
    assert!(world.players[1].doom_remaining > Fix64::ZERO);
    for player in &mut world.players[2..] {
        player.pos = -lava;
        player.hp = Fix64::from_num(0.1);
    }
    world.step(vec![PlayerInput::default(); 4], dt);
    assert!(world.round_over());

    world.reset_round();
    assert!(world.players.iter().all(|player| player.alive));
    world.step(vec![PlayerInput::default(); 4], dt);
    assert_eq!(world.players[1].hp, world.players[1].max_hp, "old king death must not drain health in the new round");
    assert_eq!(world.players[1].doom_remaining, Fix64::ZERO);
}

#[test]
fn next_round_shrink_delay_uses_the_new_round_player_count() {
    let mut world = World::new(3, 991);
    world.configure_shrink(10.0, 30.0);
    let first_delay = world.shrink_remaining_secs();
    world.players[1].alive = false;
    world.players[2].alive = false;
    assert!(world.round_over());

    world.reset_round();
    assert!(world.players.iter().all(|player| player.alive));
    let next_delay = world.shrink_remaining_secs();
    assert!((next_delay - first_delay).abs() < 0.001, "first round {first_delay:.3}s, next round {next_delay:.3}s");
}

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
fn audit_three_player_team_setup_copies_teams_before_round_start() {
    let mut observed_teams = Vec::new();
    for mode in [1, 4] {
        let config = MatchConfig { game_mode: mode, team_count: 2, ..Default::default() };
        let mut meta = MatchState::new(config, &[0, 1, 2], 8);
        let mut world = World::new(3, 21);
        world.configure_mode(mode);

        // Mirror the Steam setup's decoded configs and teardown, without creating Game or Steam.
        for profile in &mut meta.profiles {
            let cfg = PlayerConfig::from_profile(profile);
            PlayerConfig::decode(&cfg.encode()).unwrap().apply_to(profile);
        }
        let profile_teams: Vec<_> = meta.profiles.iter().map(|p| p.team).collect();
        assert_eq!(profile_teams, vec![0, 0, 1]);
        for (player, profile) in world.players.iter_mut().zip(&meta.profiles) {
            player.apply_profile_sync(profile);
        }
        world.round_number = meta.round;

        // Control: identical setup with the intended profile teams supplied to World.
        let mut control = world.clone();
        for (player, profile) in control.players.iter_mut().zip(&meta.profiles) {
            player.team = profile.team;
        }
        world.reset_round();
        control.reset_round();
        let actual_teams: Vec<_> = world.players.iter().map(|p| p.team).collect();
        assert_eq!(actual_teams, profile_teams);
        let snapshot = pack_snapshot(&world_to_bytes(&world), &meta);
        let (mut restored, restored_meta) = snapshot_from_bytes(&snapshot).expect("restore teams");
        assert_eq!(restored.players.iter().map(|p| p.team).collect::<Vec<_>>(), actual_teams);
        assert_eq!(restored_meta.profiles.iter().map(|p| p.team).collect::<Vec<_>>(), profile_teams);
        for (player, profile) in restored.players.iter_mut().zip(&restored_meta.profiles) {
            player.apply_profile_sync(profile);
        }
        restored.reset_round();
        assert_eq!(restored.players.iter().map(|p| p.team).collect::<Vec<_>>(), actual_teams);
        if mode == 4 {
            assert_eq!(world.kings.len(), 2);
            assert_eq!(control.kings.len(), 2);
        }
        // Model the opponent's death to isolate the team-based end condition.
        world.players[2].alive = false;
        control.players[2].alive = false;
        assert!(world.round_over());
        assert!(control.round_over());
        observed_teams.push((mode, actual_teams, profile_teams));
    }
    assert!(observed_teams.iter().all(|(_, actual, expected)| actual == expected),
        "AUDIT_THREE_PLAYER_TEAM_SETUP: world teams must match configured profile teams: {observed_teams:?}");
}

#[test]
fn audit_king_first_config_does_not_restore_stale_profile_team() {
    // Model a client that joined while the room was FFA, with three profiles already allocated.
    let mut before = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
    before.config.game_mode = 4; // room setting update changes config but does not reassign profiles
    assert_eq!(before.profiles[1].team, 1);
    let old_cfg = PlayerConfig::from_profile(&before.profiles[1]).encode();

    // Final stage creates three two-team king profiles, then applies each participant's config.
    let king_cfg = MatchConfig { game_mode: 4, team_count: 2, ..Default::default() };
    let mut staged = MatchState::new(king_cfg, &[0, 1, 2], 8);
    assert_eq!(staged.profiles.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 0, 1]);
    PlayerConfig::decode(&old_cfg).unwrap().apply_to(&mut staged.profiles[1]);
    assert_eq!(staged.profiles.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 0, 1]);
    let mut world = World::new(3, 21);
    world.configure_mode(4);
    for (player, profile) in world.players.iter_mut().zip(&staged.profiles) {
        player.apply_profile_sync(profile);
    }
    world.reset_round();
    assert_eq!(world.players.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 0, 1]);
    assert_eq!(world.kings.len(), 2);
    assert_eq!(staged.profiles[1].team, 0,
        "AUDIT_STALE_KING_TEAM: the new three-player king assignment should not be replaced by old FFA team 1");
}

#[test]
fn avatar_role_teams_survive_snapshot_and_follow_new_avatar_after_reset() {
    let config = MatchConfig { game_mode: 3, ..Default::default() };
    let meta = MatchState::new(config, &[0, 1, 2], 8);
    let mut world = World::new(3, 21);
    world.configure_mode(3);
    world.set_roles(Some(1), &[]);
    assert_eq!(world.players.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 1, 0]);
    assert_eq!(meta.profiles.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 1, 2]);
    let (mut restored, meta) = snapshot_from_bytes(&pack_snapshot(&world_to_bytes(&world), &meta))
        .expect("restore avatar teams");
    assert_eq!(restored.avatar, Some(1));
    assert_eq!(restored.players.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 1, 0]);
    for (player, profile) in restored.players.iter_mut().zip(&meta.profiles) {
        player.apply_profile_sync(profile);
    }
    restored.reset_round();
    let avatar = restored.avatar.expect("reset chooses an avatar");
    for player in &restored.players {
        assert_eq!(player.team, if player.id == avatar { 1 } else { 0 });
    }
}

#[test]
#[ignore = "audit: original rI counts zero-score active players in a final tie"]
fn audit_final_all_eliminated_zero_scores_requests_extra_round() {
    let config = MatchConfig { total_rounds: 1, game_mode: 1, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1], 8);
    meta.enter_first_round();
    let mut world = World::new(2, 21);
    world.obstacles.clear();
    for (i, player) in world.players.iter_mut().enumerate() {
        player.hp = Fix64::from_num(1);
        player.pos = Vec2::new(Fix64::from_num(if i == 0 { -1800 } else { 1800 }), Fix64::ZERO);
    }
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if world.round_over() { break; }
        world.step(vec![PlayerInput::default(); 2], dt);
    }
    assert!(world.round_over());
    assert!(world.round_winners().is_empty(), "both players must be eliminated in the same update");
    assert!(meta.profiles.iter().all(|p| p.score == 0));
    meta.finish_round(world.placement());
    assert_eq!(meta.phase, MatchPhase::Learning, "AUDIT_ORIGINAL_ZERO_SCORE_TIE: original rI requests another round for two active players tied at zero");
    assert_eq!(meta.config.total_rounds, 2);
}

#[test]
#[ignore = "audit: original team victory gold includes eliminated team members"]
fn audit_eliminated_teammate_receives_team_victory_gold() {
    let config = MatchConfig { total_rounds: 3, team_count: 2, gold_per_round_win: 3, gold_per_round: 0, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1, 2], 8);
    meta.enter_first_round();
    let original_gold = meta.profiles[1].gold;
    let mut world = World::new(3, 21);
    world.obstacles.clear();
    for (player, profile) in world.players.iter_mut().zip(&meta.profiles) { player.team = profile.team; }
    assert_eq!(world.players[0].team, world.players[1].team);
    assert_ne!(world.players[0].team, world.players[2].team);
    world.players[0].pos = Vec2::ZERO;
    for (i, player) in world.players.iter_mut().enumerate().skip(1) {
        player.hp = Fix64::from_num(1);
        player.pos = Vec2::new(Fix64::from_num(if i == 2 { -1800 } else { 1800 }), Fix64::from_num(i as i32 * 100));
    }
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if world.round_over() { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.round_over());
    assert_eq!(world.round_winners(), vec![0], "only player 0 survived on the winning team");
    for id in world.round_winners() { meta.register_round_win(id); }
    meta.finish_round(world.placement());
    assert_eq!(meta.profiles[0].gold, original_gold + 3);
    assert_eq!(meta.profiles[1].gold, original_gold + 3, "AUDIT_ORIGINAL_TEAM_WIN_GOLD: eliminated winning teammate should receive victory gold");
}

#[test]
fn audit_deathmatch_single_death_does_not_end_match() {
    let mut world = World::new(2, 21);
    world.configure_mode(2);
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[1].hp = Fix64::from_num(1);
    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 2], dt);
    }
    assert!(world.players[0].alive && !world.players[1].alive);
    assert!(!world.round_over(), "AUDIT_DEATHMATCH_SINGLE_DEATH: deathmatch should wait for the score target, not end the round on one death");
    let mut meta = MatchState::new(MatchConfig { game_mode: 2, ..Default::default() }, &[0, 1], 8);
    meta.enter_first_round();
    world.players[1].pos = Vec2::ZERO;
    for _ in 0..300 {
        if world.players[1].alive { break; }
        assert!(!meta.settle_deathmatch_frame(&mut world));
        world.step(vec![PlayerInput::default(); 2], dt);
    }
    assert!(world.players[1].alive, "play must continue until the victim respawns");
    assert_eq!(meta.phase, MatchPhase::Fighting);
    assert!(meta.round_placements.is_empty());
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

#[test]
fn audit_deathmatch_score_target_settles_only_once() {
    let config = MatchConfig { game_mode: 2, win_score: 1, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1], 8);
    meta.enter_first_round();
    let mut world = World::new(2, 990);
    world.obstacles.clear();
    world.configure_mode(2);
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(5);
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }, PlayerInput::default()], dt);
    for _ in 0..90 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 2], dt);
    }
    assert!(meta.settle_deathmatch_frame(&mut world));
    assert_eq!(meta.phase, MatchPhase::Finished);
    assert_eq!(meta.profiles[0].total_kills, 1);
    assert_eq!(meta.profiles[0].current_streak, 1);
    assert_eq!(meta.profiles[0].score, meta.config.win_score);
    assert!(!meta.settle_deathmatch_frame(&mut world));
    assert!(!world.round_over());
    assert_eq!(meta.round_placements.len(), 1, "AUDIT_DEATHMATCH_DOUBLE_SETTLE: one match should have one terminal settlement");
}

#[test]
fn audit_three_player_deathmatch_terminal_settlement_once() {
    let config = MatchConfig { game_mode: 2, win_score: 1, gold_per_round: 3, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1, 2], 8);
    meta.enter_first_round();
    let mut world = World::new(3, 990);
    world.obstacles.clear();
    world.ice.clear();
    world.configure_mode(2);
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
    world.players[2].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[2].hp = Fix64::from_num(0.1);
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..30 {
        if !world.players[2].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[2].alive && !world.round_over(), "one death must leave two opposing players alive");
    assert!(world.take_kills().is_empty(), "environment death has no killer in this scenario");
    // Preserve earlier damage alongside the final hit.
    world.damage_matrix[0][1] = Fix64::from_num(10);
    // Set up a final attributed kill before the first victim's scheduled respawn.
    world.players[1].hp = Fix64::from_num(5);
    world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }, PlayerInput::default(), PlayerInput::default()], dt);
    for _ in 0..90 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive && !world.players[2].alive && world.players[0].alive);
    let damage = world.round_damage_of(0);
    assert_eq!(damage, 20.0, "includes the earlier hit and the final lethal hit");
    let starting_gold = meta.profiles[0].gold;
    assert!(meta.settle_deathmatch_frame(&mut world));
    assert_eq!(meta.phase, MatchPhase::Finished);
    assert_eq!(meta.profiles[0].total_damage, damage);
    assert_eq!(meta.profiles[0].score, meta.config.win_score);
    assert_eq!(meta.profiles[0].total_kills, 1);
    assert_eq!(meta.profiles[0].gold, starting_gold + meta.config.kill_gold() + 3);
    assert_eq!(meta.round_placements.len(), 1);
    let after_first = (meta.round_placements.len(), meta.profiles[0].gold, meta.profiles[0].score, meta.profiles[0].rounds_survived);
    assert!(!meta.settle_deathmatch_frame(&mut world));
    assert!(!world.round_over());
    assert_eq!(meta.profiles[0].total_damage, damage, "terminal damage must be credited once");
    let after_both = (meta.round_placements.len(), meta.profiles[0].gold, meta.profiles[0].score, meta.profiles[0].rounds_survived);
    assert_eq!(after_both, after_first, "AUDIT_THREE_PLAYER_DM_DOUBLE_SETTLE: one match must not receive a second settlement");
}

#[test]
fn audit_deathmatch_posthumous_kill_does_not_restart_dead_streak() {
    let mut world = World::new(3, 1001);
    world.configure_mode(2);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    world.base_regen = 0.0;
    world.players[0].pos = Vec2::new(Fix64::from_num(-450), Fix64::ZERO);
    world.players[1].pos = Vec2::new(Fix64::from_num(450), Fix64::ZERO);
    world.players[2].pos = Vec2::new(Fix64::from_num(-450), Fix64::from_num(120));
    world.players[0].hp = Fix64::from_num(5);
    world.players[1].hp = Fix64::from_num(5);
    let mut meta = MatchState::new(MatchConfig { game_mode: 2, gold_per_kill: 2, ..Default::default() }, &[0, 1, 2], 8);
    meta.enter_first_round();
    let opening_gold = meta.profiles[0].gold;
    meta.profiles[0].current_streak = 3; // Pre-existing streak isolates its lifecycle.
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput { cast: Some((SkillId::S000, Some(Vec2::new(Fix64::from_num(450), Fix64::ZERO)))), ..Default::default() }, PlayerInput::default(), PlayerInput::default()], dt);
    for _ in 0..60 {
        if world.projectiles.iter().any(|p| p.owner == 0) { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.projectiles.iter().any(|p| p.owner == 0), "0's normal fireball must be in flight");
    world.step(vec![PlayerInput::default(), PlayerInput::default(), PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }], dt);
    let mut recorded = Vec::new();
    for _ in 0..120 {
        let kills = world.clone().take_kills();
        recorded.extend_from_slice(&kills);
        if kills.contains(&(0, 1)) {
            world = game_core::world_ser::world_from_bytes(&world_to_bytes(&world))
                .expect("a snapshot preserves the pending posthumous kill");
        }
        assert!(!meta.settle_deathmatch_frame(&mut world));
        if kills.contains(&(2, 0)) {
            assert_eq!(meta.profiles[0].current_streak, 0, "death clears A's pre-existing streak");
        }
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert_eq!(recorded, vec![(2, 0), (0, 1)], "C must kill A before A's in-flight fireball kills B");
    assert!(!world.players[0].alive && !world.players[1].alive && world.players[2].alive);
    assert_eq!(meta.profiles[0].total_kills, 1, "posthumous kill is still recorded");
    assert_eq!(meta.profiles[0].score, 1);
    assert_eq!(meta.profiles[0].gold, opening_gold + 2);
    assert_eq!(meta.profiles[0].current_streak, 0, "AUDIT_POSTHUMOUS_STREAK: a dead shooter should not restart the streak before respawning");
}

#[test]
fn audit_revived_player_appears_once_in_final_placement() {
    let mut world = World::new(3, 21);
    world.configure_mode(2);
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(100), Fix64::ZERO);
    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(1);
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive);
    assert!(!world.round_over(), "two opposing survivors must keep the match running");
    for _ in 0..300 {
        if world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players[1].alive, "deathmatch player must respawn");
    for i in [0usize, 2] {
        world.players[i].hp = Fix64::from_num(1);
        world.players[i].pos = Vec2::new(Fix64::from_num(if i == 0 { -1800 } else { 1800 }), Fix64::ZERO);
    }
    for _ in 0..600 {
        if !world.players[0].alive && !world.players[2].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[0].alive && !world.players[2].alive);
    assert_eq!(world.round_winners(), vec![1]);
    let placement = world.placement();
    let mut sorted = placement.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![0, 1, 2], "AUDIT_REVIVED_PLAYER_DUPLICATE: placement must contain each player once; actual={placement:?}");
}

#[test]
fn audit_deathmatch_repeated_deaths_snapshot_roundtrip() {
    let config = MatchConfig { game_mode: 2, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1, 2], 8);
    meta.enter_first_round();
    let mut world = World::new(3, 992);
    world.configure_mode(2);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(100), Fix64::ZERO);
    let dt = Fix64::from_num(1.0 / 60.0);
    for death in 1..=65 {
        // Place the same player outside with low HP to avoid relying on player input or score.
        world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
        world.players[1].hp = Fix64::from_num(0.1);
        for _ in 0..60 {
            if !world.players[1].alive { break; }
            world.step(vec![PlayerInput::default(); 3], dt);
            assert!(!meta.settle_deathmatch_frame(&mut world));
        }
        assert!(!world.players[1].alive, "death {death} must occur");
        assert!(!world.round_over(), "the other two opposing players must remain alive");
        assert_eq!(world.placement(), vec![0, 2, 1]);
        let bytes = pack_snapshot(&world_to_bytes(&world), &meta);
        let (restored, _) = snapshot_from_bytes(&bytes).expect("repeated deaths must remain decodable");
        assert_eq!(world_to_bytes(&restored), world_to_bytes(&world));
        for _ in 0..300 {
            if world.players[1].alive { break; }
            world.step(vec![PlayerInput::default(); 3], dt);
        }
        assert!(world.players[1].alive, "death {death} must be followed by respawn");
    }
}

#[test]
fn deathmatch_respawn_does_not_carry_over_twin_projectile_silence() {
    let mut world = World::new(2, 1005);
    world.configure_mode(2);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    let dt = Fix64::from_num(1.0 / 60.0);
    let victim = Vec2::new(Fix64::from_num(180), Fix64::ZERO);
    world.players[0].pos = victim;
    world.players[1].pos = Vec2::ZERO;
    world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
    world.step(vec![PlayerInput::default(), PlayerInput {
        cast: Some((SkillId::S017, Some(victim))),
        ..Default::default()
    }], dt);

    let tree = SkillId::S000.tree();
    let idle = vec![PlayerInput::default(); 2];
    for _ in 0..60 {
        if world.players[0].tree_silenced(tree) { break; }
        world.step(idle.clone(), dt);
    }
    assert!(world.players[0].silenced_trees[tree.index()] > Fix64::from_num(4.0));
    world.players[0].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[0].hp = Fix64::from_num(0.1);
    world.step(idle.clone(), dt);
    assert!(!world.players[0].alive);
    assert!(world.players[0].respawn_at.is_some());

    let meta = MatchState::new(MatchConfig { game_mode: 2, ..Default::default() }, &[0, 1], 8);
    let snapshot = pack_snapshot(&world_to_bytes(&world), &meta);
    let (mut restored, _) = snapshot_from_bytes(&snapshot).expect("snapshot with pending respawn");
    for _ in 0..250 {
        if world.players[0].alive { break; }
        world.step(idle.clone(), dt);
        restored.step(idle.clone(), dt);
    }
    assert!(world.players[0].alive && restored.players[0].alive);
    let input = vec![PlayerInput {
        cast: Some((SkillId::S000, Some(Vec2::ZERO))),
        ..Default::default()
    }, PlayerInput::default()];
    world.step(input.clone(), dt);
    restored.step(input, dt);
    assert!(world.players[0].caster.is_busy(), "a fresh fireball should cast immediately after respawn");
    assert_eq!(world_to_bytes(&world), world_to_bytes(&restored));
}

#[test]
fn audit_deathmatch_respawn_does_not_reuse_predeath_velocity() {
    let mut world = World::new(3, 993);
    world.configure_mode(2);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    world.players[0].pos = Vec2::new(Fix64::from_num(-300), Fix64::ZERO);
    world.players[1].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(-300), Fix64::from_num(200));
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput::default(), PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO)), ..Default::default() }, PlayerInput::default()], dt);
    for _ in 0..20 { world.step(vec![PlayerInput::default(); 3], dt); }
    assert!(world.players[1].cur_vel.length() > Fix64::from_num(10), "movement input should build velocity");
    // Force a short environment death without manufacturing the velocity itself.
    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(0.1);
    let queued_move = vec![PlayerInput::default(), PlayerInput {
        queued: vec![game_core::player::Cmd::Move(Vec2::ZERO)],
        ..Default::default()
    }, PlayerInput::default()];
    world.step(queued_move.clone(), dt);
    for _ in 0..30 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive && !world.round_over());
    assert!(world.players[1].cmd_empty(), "death cancels the previous life's queued movement");
    let death_velocity = world.players[1].cur_vel;
    assert!(death_velocity.length() > Fix64::from_num(10));
    let meta = MatchState::new(MatchConfig { game_mode: 2, ..Default::default() }, &[0, 1, 2], 8);
    let snapshot = pack_snapshot(&world_to_bytes(&world), &meta);
    let (mut restored, _) = snapshot_from_bytes(&snapshot).expect("dead-world snapshot must decode");
    assert_eq!(restored.players[1].cur_vel, death_velocity);
    // The last frame before revival still carries a dead slot's action sample.
    let aim = world.players[0].pos;
    let cast = game_core::player::Cmd::Cast(SkillId::S000, Some(aim));
    let mut dead_input = queued_move;
    dead_input[1].queued.push(cast);
    dead_input[1].cast = Some((SkillId::S000, Some(aim)));
    for _ in 0..300 {
        if world.players[1].alive { break; }
        world.step(dead_input.clone(), dt);
        restored.step(dead_input.clone(), dt);
    }
    assert!(world.players[1].alive && restored.players[1].alive);
    assert_eq!(world_to_bytes(&world), world_to_bytes(&restored));
    assert_eq!(world.players[1].cur_vel, Vec2::ZERO);
    assert!(world.players[1].cmd_empty(), "commands sent while dead must not execute at respawn");
    assert!(!world.players[1].caster.is_busy());
    assert_eq!(world.players[1].caster.cooldown_remaining(SkillId::S000), Fix64::ZERO);
    let spawn = world.players[1].pos;
    let mut stopped = world.clone();
    stopped.players[1].cur_vel = Vec2::ZERO;
    world.step(vec![PlayerInput::default(); 3], dt);
    stopped.step(vec![PlayerInput::default(); 3], dt);
    assert_eq!(stopped.players[1].pos, spawn, "zero-velocity control should stay at spawn");
    assert_eq!(world.players[1].pos, spawn, "AUDIT_DM_RESPAWN_VELOCITY: no-input respawn should not inherit the prior life movement");
    let mut fresh = vec![PlayerInput::default(); 3];
    fresh[1].queued.push(cast);
    world.step(fresh, dt);
    assert!(world.players[1].caster.is_busy(), "a fresh queued fireball must still be accepted after revival");
}

#[test]
fn audit_deathmatch_death_cancels_pending_rewind() {
    let mut world = World::new(3, 994);
    world.configure_mode(2);
    let mut meta = MatchState::new(MatchConfig { game_mode: 2, starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
    meta.begin_first_round_config();
    assert!(meta.profiles[1].purchase_skill(CastKey::C, SkillId::S006));
    world.players[1].apply_profile_sync(&meta.profiles[1]);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    world.players[0].pos = Vec2::new(Fix64::from_num(-300), Fix64::ZERO);
    world.players[1].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(-300), Fix64::from_num(200));
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput::default(), PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO)), ..Default::default() }, PlayerInput::default()], dt);
    for _ in 0..20 { world.step(vec![PlayerInput::default(); 3], dt); }
    world.step(vec![PlayerInput::default(), PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() }, PlayerInput::default()], dt);
    for _ in 0..60 {
        if world.players[1].rewind.is_some() { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    let rewind = world.players[1].rewind.expect("normal S006 cast must create a rewind");
    assert!(rewind.cur_vel.length() > Fix64::from_num(10), "rewind must capture actual movement");
    world.step(vec![PlayerInput::default(), PlayerInput { stop_move: true, ..Default::default() }, PlayerInput::default()], dt);
    for _ in 0..90 {
        if world.players[1].cur_vel == Vec2::ZERO { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert_eq!(world.players[1].cur_vel, Vec2::ZERO, "player stops normally before death");
    assert!(world.players[1].rewind.is_some(), "rewind must still be pending when player dies");
    // Doom reaches the confirmed-death path, unlike lethal lava which triggers TimeShift.
    world.players[1].doom = 10.0;
    world.players[1].doom_remaining = dt;
    world.players[1].hp = Fix64::from_num(0.1);
    for _ in 0..30 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive && !world.round_over());
    assert!(world.players[1].rewind.is_none(), "confirmed death cancels a pending rewind");
    for _ in 0..300 {
        if world.players[1].alive { break; }
        assert_eq!(world.players[1].hp, Fix64::ZERO, "an old rewind must not restore a dead player's HP");
        assert_eq!(world.players[1].cur_vel, Vec2::ZERO, "an old rewind must not restore velocity");
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players[1].alive);
    let spawn = world.players[1].pos;
    let mut stopped = world.clone();
    stopped.players[1].cur_vel = Vec2::ZERO;
    world.step(vec![PlayerInput::default(); 3], dt);
    stopped.step(vec![PlayerInput::default(); 3], dt);
    assert_eq!(stopped.players[1].pos, spawn);
    assert_eq!(world.players[1].pos, spawn, "AUDIT_S006_DEAD_REWIND: an earlier rewind should not restore movement after death and respawn");
}

#[test]
fn audit_deathmatch_respawn_does_not_resume_old_fire_stream() {
    let mut world = World::new(3, 995);
    world.configure_mode(2);
    world.configure_shrink(1000.0, 90.0);
    let mut meta = MatchState::new(MatchConfig { game_mode: 2, starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
    meta.begin_first_round_config();
    assert!(meta.profiles[1].purchase_skill(CastKey::T, SkillId::S015));
    world.players[1].apply_profile_sync(&meta.profiles[1]);
    world.obstacles.clear();
    world.ice.clear();
    world.players[0].pos = Vec2::new(Fix64::from_num(-400), Fix64::ZERO);
    world.players[1].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(-400), Fix64::from_num(300));
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput::default(), PlayerInput { cast: Some((SkillId::S015, Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO)))), ..Default::default() }, PlayerInput::default()], dt);
    for _ in 0..60 {
        if world.players[1].sweep.is_some() { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players[1].sweep.is_some_and(|s| s.remaining > 0), "normal S015 cast must create the stream");
    // Control death timing to land before the finite stream has finished.
    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(0.1);
    for _ in 0..30 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive && !world.round_over());
    assert!(world.players[1].sweep.is_none(), "death cancels the unfired part of S015");
    for _ in 0..300 {
        if world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players[1].alive);
    let owner_shots = |w: &World| w.projectiles.iter().filter(|p| p.owner == 1).count();
    for _ in 0..10 {
        let old_shots = owner_shots(&world);
        world.step(vec![PlayerInput::default(); 3], dt);
        assert!(owner_shots(&world) <= old_shots, "no new projectiles without a new cast");
    }
    assert!(world.players[1].sweep.is_none(), "AUDIT_S015_STREAM_AFTER_RESPAWN: the old firing sequence must not resume after death");
}

#[test]
fn s015_stream_keeps_actual_owner_and_does_not_self_kill() {
    let dt = Fix64::from_num(1.0 / 60.0);
    let setup = |caster: usize| {
        let mut world = World::new(3, 996);
        world.configure_mode(2);
        world.configure_shrink(1000.0, 90.0);
        world.base_regen = 0.0;
        world.obstacles.clear();
        world.ice.clear();
        let mut meta = MatchState::new(MatchConfig { game_mode: 2, starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        meta.begin_first_round_config();
        assert!(meta.profiles[caster].purchase_skill(CastKey::T, SkillId::S015));
        world.players[caster].apply_profile_sync(&meta.profiles[caster]);
        for (i, p) in world.players.iter_mut().enumerate() {
            p.pos = if i == caster { Vec2::ZERO } else { Vec2::new(Fix64::from_num(-400), Fix64::from_num(i as i32 * 150)) };
        }
        world.players[caster].hp = Fix64::from_num(5);
        world
    };
    let fire = |world: &mut World, caster: usize| {
        let mut inputs = vec![PlayerInput::default(); 3];
        inputs[caster].cast = Some((SkillId::S015, Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO))));
        world.step(inputs, dt);
        let mut saw_projectile = false;
        for _ in 0..60 {
            world.step(vec![PlayerInput::default(); 3], dt);
            for projectile in &world.projectiles {
                saw_projectile = true;
                assert_eq!(projectile.owner, caster as u32);
            }
        }
        assert!(saw_projectile, "a real cast must spawn a stream projectile");
    };
    for caster in 0..3 {
        let mut world = setup(caster);
        let enemy = (caster + 1) % 3;
        world.players[enemy].pos = Vec2::new(Fix64::from_num(100), Fix64::ZERO);
        world.players[enemy].hp = Fix64::ONE;
        fire(&mut world, caster);
        assert!(world.players[caster].alive);
        assert_eq!(world.players[caster].hp, Fix64::from_num(5));
        assert_eq!(world.players[caster].last_hit_by, None);
        assert_eq!(world.players[enemy].last_hit_by, Some(caster as u32));
        assert!(world.damage_matrix[caster][enemy] > Fix64::ZERO);
        assert_eq!(world.take_kills(), vec![(caster as u32, enemy as u32)]);
    }
}

#[test]
fn s015_stream_does_not_damage_teammate() {
    let mut world = World::new(3, 997);
    world.configure_mode(1);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    world.base_regen = 0.0;
    let mut meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
    meta.begin_first_round_config();
    assert!(meta.profiles[1].purchase_skill(CastKey::T, SkillId::S015));
    world.players[1].apply_profile_sync(&meta.profiles[1]);
    world.players[0].team = 0;
    world.players[1].team = 0;
    world.players[2].team = 1;
    world.players[0].pos = Vec2::new(Fix64::from_num(100), Fix64::ZERO);
    world.players[1].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(-300), Fix64::ZERO);
    let mut enemy_control = world.clone();
    enemy_control.players[0].team = 1;
    let dt = Fix64::from_num(1.0 / 60.0);
    let mut input = vec![PlayerInput::default(); 3];
    input[1].cast = Some((SkillId::S015, Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO))));
    world.step(input.clone(), dt);
    enemy_control.step(input, dt);
    for _ in 0..60 {
        world.step(vec![PlayerInput::default(); 3], dt);
        enemy_control.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(enemy_control.players[0].hp < enemy_control.players[0].max_hp, "enemy control must be hit");
    assert_eq!(enemy_control.players[0].last_hit_by, Some(1));
    assert!(enemy_control.damage_matrix[1][0] > Fix64::ZERO);
    assert_eq!(world.players[0].hp, world.players[0].max_hp);
    assert_eq!(world.players[0].last_hit_by, None);
    assert_eq!(world.damage_matrix[1][0], Fix64::ZERO);
}

fn s015_first_enemy_hit() -> (Fix64, Fix64, Fix64) {
    let mut world = World::new(3, 998);
    world.configure_mode(1);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    world.base_regen = 0.0;
    let mut meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
    meta.begin_first_round_config();
    assert!(meta.profiles[0].purchase_skill(CastKey::T, SkillId::S015));
    world.players[0].apply_profile_sync(&meta.profiles[0]);
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(200), Fix64::ZERO);
    world.players[2].pos = Vec2::new(Fix64::from_num(-400), Fix64::ZERO);
    let dt = Fix64::from_num(1.0 / 60.0);
    let mut inputs = vec![PlayerInput::default(); 3];
    inputs[0].cast = Some((SkillId::S015, Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO))));
    world.step(inputs, dt);
    let mut radius = None;
    for _ in 0..90 {
        world.step(vec![PlayerInput::default(); 3], dt);
        for p in &world.projectiles {
            if let game_core::world::ProjectileKind::Bullet { radius: r, .. } = p.kind { radius.get_or_insert(r); }
        }
        if world.players[1].hp < world.players[1].max_hp { break; }
    }
    assert!(world.players[1].hp < world.players[1].max_hp, "real stream must hit the enemy");
    assert_eq!(world.players[1].last_hit_by, Some(0));
    (radius.expect("observe stream projectile before hit"), world.players[1].kb_vel.length(), world.players[1].max_hp - world.players[1].hp)
}

#[test]
#[ignore = "audit: compare S015 stream projectile radius with 098c Xc; gameplay choice remains open"]
fn audit_original_s015_stream_projectile_radius() {
    let (radius, _, _) = s015_first_enemy_hit();
    assert_eq!(radius, Fix64::from_num(22), "AUDIT_ORIGINAL_S015_RADIUS: 098c Xc sets the projectile radius to 22");
}

#[test]
#[ignore = "audit: compare S015 stream knockback with 098c nc -> KI; gameplay choice remains open"]
fn audit_original_s015_stream_hit_has_knockback() {
    let (_, kb_speed, damage) = s015_first_enemy_hit();
    assert!(damage > Fix64::ZERO);
    assert!(kb_speed > Fix64::ZERO, "AUDIT_ORIGINAL_S015_KNOCKBACK: 098c nc routes the hit through KI with a nonzero push factor");
}

#[test]
#[ignore = "audit: compare S015 stream spread with 098c Xc alternating offsets"]
fn audit_original_s015_stream_aim_offsets() {
    let mut world = World::new(3, 999);
    world.configure_mode(1);
    world.configure_shrink(1000.0, 90.0);
    world.obstacles.clear();
    world.ice.clear();
    let mut meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
    meta.begin_first_round_config();
    assert!(meta.profiles[0].purchase_skill(CastKey::T, SkillId::S015));
    world.players[0].apply_profile_sync(&meta.profiles[0]);
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(-400), Fix64::ZERO);
    world.players[2].pos = Vec2::new(Fix64::from_num(-400), Fix64::from_num(200));
    let dt = Fix64::from_num(1.0 / 60.0);
    let mut input = vec![PlayerInput::default(); 3];
    input[0].cast = Some((SkillId::S015, Some(Vec2::new(Fix64::from_num(500), Fix64::ZERO))));
    world.step(input, dt);
    for _ in 0..60 {
        if world.players[0].sweep.is_some() { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert_eq!(world.players[0].sweep.unwrap().remaining, 6, "level 1 stream should start with six shots");
    let mut angles = Vec::new();
    for _ in 0..60 {
        let before = world.players[0].sweep.expect("first three shots must remain");
        world.step(vec![PlayerInput::default(); 3], dt);
        let after = world.players[0].sweep.expect("first three shots do not finish the stream");
        if after.remaining < before.remaining {
            assert_eq!(after.remaining + 1, before.remaining);
            angles.push(before.dir.y.to_num::<f64>().atan2(before.dir.x.to_num::<f64>()));
            if angles.len() == 3 { break; }
        }
    }
    assert_eq!(angles.len(), 3);
    // 098c Xc, stationary caster: starting with six shots, offsets alternate ±0.20, ∓0.15, ±0.10 rad.
    let magnitudes_match = angles.iter().zip([0.20_f64, 0.15, 0.10]).all(|(actual, expected)| (actual.abs() - expected).abs() < 0.01);
    let alternate = angles[0] * angles[1] < 0.0 && angles[1] * angles[2] < 0.0;
    assert!(magnitudes_match && alternate, "AUDIT_ORIGINAL_S015_SPREAD: expected alternating offsets of 0.20, 0.15, 0.10 rad; actual={angles:?}");
}

#[test]
fn audit_last_survivor_recent_hits_do_not_finish_round() {
    let mut world = World::new(3, 991);
    world.configure_mode(5);
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
    world.players[2].pos = Vec2::new(Fix64::from_num(-120), Fix64::ZERO);
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }, PlayerInput::default(), PlayerInput::default()], dt);
    for _ in 0..60 {
        assert!(!world.round_over(), "scenario must stay active during initial hit");
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players.iter().all(|p| p.alive), "initial area hit must not eliminate anyone");
    assert_eq!(world.players[1].last_hit_by, Some(0));
    assert_eq!(world.players[2].last_hit_by, Some(0));
    assert!(!world.round_over(), "scenario must remain active before attacker is eliminated");
    world.players[0].hp = Fix64::from_num(1);
    world.players[0].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    for _ in 0..600 {
        if !world.players[0].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[0].alive && world.players[1].alive && world.players[2].alive);
    assert!(!world.round_over(), "AUDIT_LMS_RECENT_HITS: two alive opponents merely hit by the same eliminated player must not end the round");
}

#[test]
fn audit_last_survivor_waits_for_victim_respawn_after_killer_dies() {
    let mut world = World::new(3, 991);
    world.configure_mode(5);
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(5);
    world.players[2].pos = Vec2::new(Fix64::from_num(500), Fix64::ZERO);
    let dt = Fix64::from_num(1.0 / 60.0);
    world.step(vec![PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }, PlayerInput::default(), PlayerInput::default()], dt);
    for _ in 0..90 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive && world.players[0].alive && world.players[2].alive);
    assert_eq!(world.players[1].last_hit_by, Some(0));
    assert!(!world.round_over(), "two opponents remain after first kill");
    world.players[2].pos = Vec2::ZERO;
    world.players[0].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
    world.players[0].hp = Fix64::from_num(5);
    world.step(vec![PlayerInput::default(), PlayerInput::default(), PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() }], dt);
    for _ in 0..90 {
        if !world.players[0].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[0].alive && !world.players[1].alive && world.players[2].alive);
    assert_eq!(world.players[0].last_hit_by, Some(2));
    assert!(world.players[1].respawn_at.is_some(), "victim is scheduled to revive after its killer dies");
    assert!(!world.round_over(), "AUDIT_LMS_PENDING_REVIVAL: do not end while a prior victim is scheduled to revive");
    let mut meta = MatchState::new(MatchConfig { game_mode: 5, ..Default::default() }, &[0, 1, 2], 8);
    meta.enter_first_round();
    let (mut restored, restored_meta) =
        snapshot_from_bytes(&pack_snapshot(&world_to_bytes(&world), &meta)).expect("revival snapshot");
    assert_eq!(restored_meta.round, meta.round);
    assert_eq!(restored_meta.phase, MatchPhase::Fighting);
    assert_eq!(restored.players[1].respawn_at, world.players[1].respawn_at);
    for _ in 0..200 {
        if world.players[1].alive { break; }
        assert!(!world.round_over());
        assert!(!restored.round_over());
        world.step(vec![PlayerInput::default(); 3], dt);
        restored.step(vec![PlayerInput::default(); 3], dt);
        assert_eq!(restored.players[1].alive, world.players[1].alive);
    }
    assert!(world.players[1].alive && world.players[2].alive);
    assert_eq!(world_to_bytes(&restored), world_to_bytes(&world));
    assert!(!world.round_over());

    world.players[2].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[2].hp = Fix64::from_num(0.1);
    world.step(vec![PlayerInput::default(); 3], dt);
    // Player 2's victim can still return. Until then, each slot appears only once.
    assert!(!world.round_over());
    assert_eq!(world.placement(), vec![1, 2, 0]);
    for _ in 0..200 {
        if world.players[0].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players[0].alive);
    assert_eq!(world.placement(), vec![0, 1, 2]);

    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(0.1);
    world.step(vec![PlayerInput::default(); 3], dt);
    assert!(world.round_over());
    assert_eq!(world.round_winners(), vec![0]);
    assert_eq!(world.placement(), vec![0, 1, 2]);
}

#[test]
#[ignore = "audit: original 098c deathmatch so is ten seconds"]
fn audit_original_deathmatch_respawn_delay() {
    let mut world = World::new(2, 21);
    world.configure_mode(2);
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(1);
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 2], dt);
    }
    let remaining = (world.players[1].respawn_at.expect("deathmatch respawn scheduled") - world.time()).to_num::<f64>();
    assert!((remaining - 10.0).abs() < 0.05, "AUDIT_ORIGINAL_DM_RESPAWN: remaining={remaining}, original so=10");
}

#[test]
fn audit_environment_death_clears_deathmatch_streak() {
    let config = MatchConfig { game_mode: 2, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1, 2], 8);
    meta.enter_first_round();
    meta.profiles[1].current_streak = 3;
    meta.profiles[1].score = 3;
    let mut world = World::new(3, 21);
    world.configure_mode(2);
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[2].pos = Vec2::new(Fix64::from_num(200), Fix64::ZERO);
    world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[1].hp = Fix64::from_num(1);
    assert!(world.players[1].last_hit_by.is_none());
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if !world.players[1].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[1].alive);
    assert!(!world.round_over(), "two opposing players remain alive");
    let snapshot = pack_snapshot(&world_to_bytes(&world), &meta);
    let (mut world, mut meta) = snapshot_from_bytes(&snapshot).expect("restore an unattributed death before settling");
    assert!(!meta.settle_deathmatch_frame(&mut world));
    assert_eq!(meta.profiles[1].current_streak, 0, "AUDIT_UNATTRIBUTED_DEATH: death should reset the victim's streak");
    assert_eq!(meta.profiles[1].score, 2);
    assert!(!meta.settle_deathmatch_frame(&mut world));
    assert_eq!(meta.profiles[1].score, 2, "one death is penalized once");
    assert!(meta.profiles.iter().all(|p| p.total_kills == 0));
}

#[test]
#[ignore = "historical model: settle_default_round omits the client fallback for unattributed deaths"]
fn audit_default_ffa_death_clears_earned_streak() {
    const A: usize = 0;
    const B: usize = 1;
    const C: usize = 2;
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32| Vec2::new(Fix64::from_num(x), Fix64::ZERO);
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
    let mut world = World::new(3, 21);
    meta.enter_first_round();
    world.obstacles.clear();
    world.ice.clear();
    world.players[C].pos = pos(0);
    world.players[A].pos = pos(-120);
    world.players[B].pos = pos(120);
    for id in [A, B] { world.players[id].hp = Fix64::from_num(3); }
    let mut inputs = vec![PlayerInput::default(); 3];
    inputs[C].cast = Some((SkillId::S001, None));
    world.step(inputs, dt);
    for _ in 0..90 {
        if world.round_over() { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert_eq!(world.round_winners(), vec![C as u32]);
    settle_default_round(&mut world, &mut meta);
    assert_eq!(meta.profiles[C].current_streak, 2);
    assert!(meta.tick_learning(31.0));
    world.round_number = meta.round;
    world.reset_round();
    world.obstacles.clear();
    world.ice.clear();
    world.players[A].pos = pos(-500);
    world.players[B].pos = pos(450);
    world.players[C].pos = pos(0);
    assert_eq!(world.players[C].last_hit_by, None);

    enum Death { SmiteAfterFireball, LavaAfterFireball, LavaWithoutHit }
    for death in [Death::SmiteAfterFireball, Death::LavaAfterFireball, Death::LavaWithoutHit] {
        let mut w = world.clone();
        let mut m = meta.clone();
        if !matches!(death, Death::LavaWithoutHit) {
            let mut inputs = vec![PlayerInput::default(); 3];
            inputs[B].cast = Some((SkillId::S000, Some(w.players[C].pos)));
            w.step(inputs, dt);
            for _ in 0..180 {
                if w.players[C].last_hit_by == Some(B as u32) { break; }
                w.step(vec![PlayerInput::default(); 3], dt);
            }
            assert!(w.players[C].alive && w.damage_matrix[B][C] > Fix64::ZERO);
            assert_eq!(w.players[C].last_hit_by, Some(B as u32));
        }
        let mut inputs = vec![PlayerInput::default(); 3];
        w.players[C].hp = Fix64::from_num(0.1);
        if matches!(death, Death::SmiteAfterFireball) {
            w.players[A].pos = w.players[C].pos + pos(-120);
            inputs[A].cast = Some((SkillId::S001, None));
        } else {
            w.players[C].pos = pos(1800);
        }
        let b_damage_before_death = w.damage_matrix[B][C];
        w.step(inputs, dt);
        if matches!(death, Death::LavaAfterFireball) {
            assert!(!w.players[C].alive, "isolate the lethal lava tick");
            assert!(w.damage_matrix[B][C] > b_damage_before_death);
        }
        for _ in 0..90 {
            if !w.players[C].alive { break; }
            w.step(vec![PlayerInput::default(); 3], dt);
        }
        assert!(!w.players[C].alive && !w.round_over());
        assert_eq!(m.profiles[C].current_streak, 2);
        let expected_killer = match death {
            Death::SmiteAfterFireball => Some(A as u32),
            Death::LavaAfterFireball => Some(B as u32),
            Death::LavaWithoutHit => None,
        };
        assert_eq!(w.players[C].last_hit_by, expected_killer);
        assert_eq!(m.profiles[A].total_kills + m.profiles[B].total_kills, 0);
        // End the round independently of C's death. B has no attacker this round.
        assert_eq!(w.players[B].last_hit_by, None);
        w.players[B].hp = Fix64::from_num(0.1);
        w.players[B].pos = pos(1800);
        w.step(vec![PlayerInput::default(); 3], dt);
        assert!(w.round_over());
        assert_eq!(w.round_winners(), vec![A as u32]);
        settle_default_round(&mut w, &mut m);
        assert_eq!(m.profiles[C].total_kills, 2);
        assert_eq!(m.profiles[A].total_kills, u32::from(matches!(death, Death::SmiteAfterFireball)));
        assert_eq!(m.profiles[B].total_kills, u32::from(matches!(death, Death::LavaAfterFireball)));
        // B's score isolates the assist or kill: damage remains below one point.
        assert!(w.round_damage_of(B as u32) < 20.0);
        assert_eq!(m.profiles[B].score, u32::from(expected_killer.is_some()));
        assert_eq!(m.profiles[C].current_streak, 0, "AUDIT_DEFAULT_FFA_DEATH_STREAK: C died this round");
    }
}

#[test]
#[ignore = "audit: lava assist credit changes default-mode damage totals, points and damage gold"]
fn audit_lava_credit_does_not_change_damage_awards() {
    let mut world = World::new(3, 21);
    let pos = |x: i32| Vec2::new(Fix64::from_num(x), Fix64::ZERO);
    world.obstacles.clear();
    world.ice.clear();
    world.base_regen = 0.0;
    world.players[0].pos = pos(-420);
    world.players[1].pos = pos(420);
    world.players[2].pos = Vec2::ZERO;
    let dt = Fix64::from_num(1.0 / 60.0);
    for attacker in [0, 1] {
        let mut inputs = vec![PlayerInput::default(); 3];
        inputs[attacker].cast = Some((SkillId::S000, Some(world.players[2].pos)));
        world.step(inputs, dt);
        for _ in 0..120 {
            if world.players[2].last_hit_by == Some(attacker as u32) { break; }
            world.step(vec![PlayerInput::default(); 3], dt);
        }
        assert_eq!(world.players[2].last_hit_by, Some(attacker as u32));
    }
    let direct = world.round_damage_of(0);
    assert!(direct > 0.0 && direct < 20.0);
    assert_eq!(world.round_damage_of(1), direct);
    // C has the same final lava tick in both runs. Only the preceding
    // nonlethal ticks change; B is the most recent attacker throughout.
    let mut results = Vec::new();
    for extra_lava in [false, true] {
        let mut w = world.clone();
        if extra_lava { w.players[2].pos = pos(1800); }
        for _ in 0..200 { w.step(vec![PlayerInput::default(); 3], dt); }
        assert!(w.players[2].alive);
        w.players[2].pos = pos(1800);
        w.players[2].hp = Fix64::from_num(0.05);
        w.step(vec![PlayerInput::default(); 3], dt);
        assert!(!w.players[2].alive && !w.round_over());
        assert_eq!(w.assist_damager_of(2, 1), Some(0));
        w.players[0].pos = pos(-1800);
        w.players[0].hp = Fix64::from_num(0.05);
        w.step(vec![PlayerInput::default(); 3], dt);
        assert_eq!(w.round_winners(), vec![1]);
        let mut meta = MatchState::new(MatchConfig { gold_per_most_damage: 3, ..Default::default() }, &[0, 1, 2], 8);
        meta.enter_first_round();
        settle_default_round(&mut w, &mut meta);
        let a = &meta.profiles[0];
        let b = &meta.profiles[1];
        assert_eq!((a.total_kills, a.score, b.total_kills), (0, 1, 1));
        assert_eq!(a.total_damage, direct);
        results.push((b.total_damage, b.score, a.gold, b.gold));
    }
    let (short, long) = (results[0], results[1]);
    eprintln!("direct per attacker={direct}, (B damage, B score, A gold, B gold): short={short:?}, long={long:?}");
    // Under the reference rule both direct hitters tie for damage gold.
    // B independently earns a kill point and a round-win point.
    let expected = (direct, 2, 33, 33);
    assert_eq!([short, long], [expected; 2], "AUDIT_LAVA_DAMAGE_AWARDS: assist-only lava credit changed damage settlement");
}

#[test]
#[ignore = "audit: original S017A root contributes to assist selection without dealing damage"]
fn audit_root_contribution_can_assist_fireball_kill() {
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32| Vec2::new(Fix64::from_num(x), Fix64::ZERO);
    let mut world = World::new(3, 21);
    world.obstacles.clear();
    world.ice.clear();
    world.base_regen = 0.0;
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], world.players[0].skill_levels.len());
    meta.begin_first_round_config();
    assert!(meta.profiles[0].purchase_skill(CastKey::Y, SkillId::S017));
    world.players[0].apply_profile_sync(&meta.profiles[0]);
    assert!(meta.tick_learning(41.0));
    world.players[0].pos = pos(-240);
    world.players[1].pos = pos(300);
    world.players[2].pos = Vec2::ZERO;
    let hp_before = world.players[2].hp;
    let growth_before = world.players[0].growth;
    let mut inputs = vec![PlayerInput::default(); 3];
    inputs[0].cast = Some((SkillId::S017, Some(Vec2::ZERO)));
    world.step(inputs, dt);
    for _ in 0..120 {
        if world.players[2].tied() { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(world.players[2].tied());
    assert_eq!(world.players[2].hp, hp_before);
    assert_eq!(world.players[2].last_hit_by, Some(0));
    let root_credit = world.damage_matrix[0][2];
    let growth_after = world.players[0].growth;
    world.players[2].hp = Fix64::from_num(5);
    let mut inputs = vec![PlayerInput::default(); 3];
    inputs[1].cast = Some((SkillId::S000, Some(world.players[2].pos)));
    world.step(inputs, dt);
    for _ in 0..120 {
        if !world.players[2].alive { break; }
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    assert!(!world.players[2].alive && !world.round_over());
    assert_eq!(world.take_kills(), vec![(1, 2)]);
    assert_eq!(world.round_damage_of(1), 7.0);
    let assist = world.assist_damager_of(2, 1);
    eprintln!("root contribution={root_credit:?}, caster growth={growth_before} -> {growth_after}, assist={assist:?}");
    assert_eq!(assist, Some(0), "AUDIT_ROOT_ASSIST: level-one root contributes 8.5 in the reference calculation");
}

#[test]
#[ignore = "audit: 098c credits a successful area root to its caster before lava death"]
fn audit_root_area_hit_updates_lava_killer() {
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let idle = vec![PlayerInput::default(); 3];
    let mut base = World::new(3, 21);
    base.obstacles.clear();
    base.ice.clear();
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], base.players[0].skill_levels.len());
    meta.begin_first_round_config();
    let profile = &mut meta.profiles[0];
    assert!(profile.purchase_skill(CastKey::Y, SkillId::S017));
    assert!(profile.buy_mastery(1));
    assert_eq!(profile.gold, 2);
    base.players[0].apply_profile_sync(profile);
    assert!(meta.tick_learning(41.0));
    base.players[0].pos = pos(0, -400);
    base.players[1].pos = pos(300, 0);
    base.players[2].pos = Vec2::ZERO;

    let mut observed = Vec::new();
    for previous_hit in [false, true] {
        let mut ready = base.clone();
        let mut inputs = idle.clone();
        if previous_hit {
            inputs[1].cast = Some((SkillId::S000, Some(Vec2::ZERO)));
        }
        ready.step(inputs, dt);
        for _ in 0..180 { ready.step(idle.clone(), dt); }
        assert_eq!(ready.players[2].last_hit_by, previous_hit.then_some(1));
        assert_eq!(ready.round_damage_of(1), if previous_hit { 7.0 } else { 0.0 });
        ready.players[0].pos = pos(420, 55);
        ready.players[1].pos = pos(615, 110);
        ready.players[2].pos = pos(665, 0);
        ready.players[2].hp = Fix64::from_num(9);
        for aim in [2, 1] {
            // Only the aim changes. C stays in lava for the entire cast.
            let mut w = ready.clone();
            let mut inputs = idle.clone();
            inputs[0].cast = Some((SkillId::S017, Some(w.players[aim].pos)));
            w.step(inputs, dt);
            for _ in 0..90 {
                if w.players[2].tied() { break; }
                w.step(idle.clone(), dt);
            }
            assert!(w.players[1].tied() && w.players[2].tied() && w.players[2].alive);
            assert_eq!(w.players[aim].last_hit_by, Some(0));
            let root_source = w.players[2].last_hit_by;
            for _ in 0..120 {
                if !w.players[2].alive { break; }
                w.step(idle.clone(), dt);
            }
            assert!(!w.players[2].alive && !w.round_over());
            assert_eq!(w.placement().last(), Some(&2));
            let kills = w.take_kills();
            let assist = kills.first().and_then(|&(killer, victim)| w.assist_damager_of(victim, killer));
            eprintln!("previous B fireball={previous_hit}, aim={aim}, C source={root_source:?}, kills={kills:?}, assist={assist:?}");
            observed.push((root_source, kills));
        }
    }
    // eC calls yc for both successful roots. An[C] is A in all four cases.
    assert_eq!(observed, vec![(Some(0), vec![(0, 2)]); 4],
        "AUDIT_ROOT_AREA_LAVA: area root failed to replace the source of C's lava death");
}

#[test]
#[ignore = "audit: 098c area mastery triggers a root around a struck pillar"]
fn audit_root_area_triggers_on_pillar_contact() {
    use game_core::world::Obstacle;
    let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let mut base = World::new(3, 21);
    base.ice.clear();
    base.obstacles = vec![Obstacle::new(pos(260, 0), 30.0)];
    base.players[0].pos = Vec2::ZERO;
    base.players[1].pos = pos(-450, 0);
    base.players[2].pos = pos(215, 120);
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], base.players[0].skill_levels.len());
    meta.begin_first_round_config();
    assert!(meta.profiles[0].purchase_skill(CastKey::Y, SkillId::S017));
    assert!(meta.profiles[0].buy_mastery(1));
    base.players[0].apply_profile_sync(&meta.profiles[0]);
    assert!(meta.tick_learning(41.0));
    let dt = Fix64::from_num(1.0 / 60.0);
    let idle = vec![PlayerInput::default(); 3];
    let mut outcomes = Vec::new();
    for (pillar, target_on_line) in [(false, false), (true, false), (false, true)] {
        let mut w = base.clone();
        if !pillar { w.obstacles.clear(); }
        if target_on_line { w.players[1].pos = pos(260, 0); }
        let mut inputs = idle.clone();
        inputs[0].cast = Some((SkillId::S017, Some(pos(450, 0))));
        w.step(inputs, dt);
        let mut last_x = None;
        for _ in 0..150 {
            if let Some(p) = w.projectiles.iter().find(|p| p.alive && p.owner == 0) {
                last_x = Some(p.pos.x);
            } else if last_x.is_some() { break; }
            w.step(idle.clone(), dt);
        }
        assert!(w.projectiles.iter().all(|p| !p.alive));
        let x = last_x.expect("cast produced a moving projectile").to_num::<f64>();
        assert!(if pillar || target_on_line { (150.0..260.0).contains(&x) } else { x > 450.0 });
        if pillar { assert_eq!(w.obstacles[0].hp, 40); }
        assert_eq!(w.players[1].tied(), target_on_line);
        outcomes.push(w.players[2].tied());
        eprintln!("pillar={pillar}, target on line={target_on_line}, last projectile x={x}, nearby C tied={}", w.players[2].tied());
    }
    assert_eq!(outcomes, [false, true, true], "AUDIT_ROOT_PILLAR_AREA: pillar contact should trigger the area root in 098c");
}

#[test]
fn fireball_blast_contribution_in_default_round() {
    use game_core::world::{CombatEvent, Obstacle};
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let idle = vec![PlayerInput::default(); 3];
    let mut base = World::new(3, 21);
    let config = MatchConfig {
        gold_rewards_enabled: true,
        gold_per_round: 0,
        gold_per_assist: 5,
        gold_per_kill: 3,
        gold_per_most_damage: 7,
        ..Default::default()
    };
    let mut meta = MatchState::new(config, &[0, 1, 2], base.players[0].skill_levels.len());
    meta.begin_first_round_config();
    assert!(meta.profiles[0].buy_mastery(1));
    for (p, profile) in base.players.iter_mut().zip(&meta.profiles) {
        p.apply_profile_sync(profile);
    }
    assert!(meta.tick_learning(41.0));
    base.reset_round();
    base.base_regen = 0.0;
    base.obstacles.clear();
    base.ice.clear();
    base.players[0].pos = pos(-500, -200);
    base.players[1].pos = pos(250, 350);
    base.players[2].pos = pos(-250, -110);

    // Observe the actual shot and its burst, including a bystander near the
    // natural end of flight. Stop on disappearance, before any later lava hit.
    let fire = |w: &mut World, owner: usize, aim: Vec2| {
        let mut last_airborne = None;
        for frame in 0..150 {
            let mut inputs = idle.clone();
            if frame == 0 { inputs[owner].cast = Some((SkillId::S000, Some(aim))); }
            w.step(inputs, dt);
            if let Some(pr) = w.projectiles.iter().find(|p| p.alive && p.owner == owner as u32) {
                last_airborne = Some(pr.pos);
            } else if let Some(last) = last_airborne {
                let burst = w.combat_events.iter().find_map(|e| match e {
                    CombatEvent::Explode { pos, .. } => Some(*pos),
                    _ => None,
                });
                return (last, burst);
            }
        }
        panic!("fireball did not complete its flight");
    };
    let aim = pos(500, -200);
    let contact = pos(-200, -200);
    let mut direct = base.clone();
    direct.players[1].pos = contact;
    let (_, direct_burst) = fire(&mut direct, 0, aim);
    let center = direct_burst.expect("unit impact burst");
    let b_loss = base.players[1].hp - direct.players[1].hp;
    let c_loss = base.players[2].hp - direct.players[2].hp;
    assert_eq!(b_loss, Fix64::from_num(3.5));
    assert_eq!(direct.damage_matrix[0][1], b_loss);
    assert_eq!(direct.players[2].last_hit_by, Some(0));

    // When the direct hit kills, swapping the two enemy slot IDs should
    // still hit the surviving bystander at the same coordinates.
    for (hit, bystander) in [(1, 2), (2, 1)] {
        let mut w = base.clone();
        w.players[hit].pos = contact;
        w.players[hit].hp = Fix64::ONE;
        w.players[bystander].pos = base.players[2].pos;
        fire(&mut w, 0, aim);
        assert_eq!(w.take_kills(), vec![(0, hit as u32)]);
        assert_eq!(base.players[bystander].hp - w.players[bystander].hp, c_loss);
        assert_eq!(w.players[bystander].last_hit_by, Some(0));
    }

    let mut pillar = base.clone();
    pillar.obstacles.push(Obstacle::new(contact, 30.0));
    let mut lethal = pillar.clone();
    lethal.players[2].hp = Fix64::ONE;
    let (_, pillar_burst) = fire(&mut pillar, 0, aim);
    assert_eq!(pillar_burst, Some(center));
    assert_eq!(pillar.obstacles[0].hp, 33);
    let splash = base.players[2].hp - pillar.players[2].hp;
    assert!(splash > Fix64::ZERO && pillar.players[2].alive);
    assert_eq!(pillar.players[2].last_hit_by, Some(0));
    fire(&mut lethal, 0, aim);
    assert!(!lethal.players[2].alive);
    assert_eq!(lethal.take_kills(), vec![(0, 2)]);

    let mut miss = base.clone();
    miss.players[2].pos = pos(500, -110);
    let (last, burst) = fire(&mut miss, 0, aim);
    assert!((last - miss.players[2].pos).length() < Fix64::from_num(160));
    assert_eq!(burst, None);
    assert_eq!(miss.players[2].hp, base.players[2].hp);
    assert_eq!(miss.players[2].last_hit_by, None);

    // A hits C via the same pillar twice. B then finishes C with a basic
    // fireball. Restore C's position only after the first knockback expires.
    for _ in 0..360 { pillar.step(idle.clone(), dt); }
    assert_eq!(pillar.players[2].hp, base.players[2].hp - splash);
    pillar.players[2].pos = base.players[2].pos;
    fire(&mut pillar, 0, aim);
    let splash_total = base.players[2].hp - pillar.players[2].hp;
    assert_eq!(splash_total, splash + splash);
    let recorded = pillar.damage_matrix[0][2];
    for _ in 0..360 { pillar.step(idle.clone(), dt); }
    assert_eq!(base.players[2].hp - pillar.players[2].hp, splash_total);
    pillar.players[2].hp = Fix64::ONE;
    let target = pillar.players[2].pos;
    fire(&mut pillar, 1, target);
    assert_eq!(pillar.clone().take_kills(), vec![(1, 2)]);
    let finisher = pillar.damage_matrix[1][2];
    assert!(splash_total > finisher && finisher > Fix64::ZERO);
    let assist = pillar.assist_damager_of(2, 1);
    // B has never been hit in this branch. An unattributed lava death ends
    // the round without supplying further damage or kill credit to A.
    pillar.players[1].hp = Fix64::from_num(0.05);
    pillar.players[1].pos = pos(1800, 0);
    pillar.step(idle, dt);
    assert_eq!(pillar.round_winners(), vec![0]);
    let before_gold = [meta.profiles[0].gold, meta.profiles[1].gold, meta.profiles[2].gold];
    settle_default_round(&mut pillar, &mut meta);
    let a = &meta.profiles[0];
    assert_eq!(a.total_kills, 0);
    assert_eq!(meta.profiles[1].total_kills, 1);
    eprintln!("center={center:?}, unit: B={b_loss}, C={c_loss}, C recorded={}, pillar: C={splash}, lethal A total={}, two blasts={splash_total}, recorded={recorded}, B finisher={finisher}, assist={assist:?}, A settled damage={}, score={}", direct.damage_matrix[0][2], lethal.round_damage_of(0), a.total_damage, a.score);
    assert_eq!((direct.damage_matrix[0][2], recorded, assist, a.total_damage, a.score),
        (c_loss, splash_total, Some(0), splash_total.to_num::<f64>(), 2),
        "AUDIT_FIREBALL_BLAST_CREDIT: bystander damage is missing from the damage and assist ledger");
    assert_eq!(meta.profiles[0].gold - before_gold[0], 12, "assist and most damage rewards belong to A");
    assert_eq!(meta.profiles[1].gold - before_gold[1], 3, "only the kill reward belongs to B");
    assert_eq!(meta.profiles[2].gold, before_gold[2]);
}

#[test]
fn s016a_return_does_not_remove_another_attackers_hit() {
    use game_core::skill::W098bProjKind;
    use game_core::world::ProjectileKind;

    let dt = Fix64::from_num(1.0 / 60.0);
    let x = |n: i32| Vec2::new(Fix64::from_num(n), Fix64::ZERO);
    let mut world = World::new(3, 1016);
    world.sandbox = true;
    world.obstacles.clear();
    world.ice.clear();
    world.configure_regen(0.0);
    world.knockback_mult = Fix64::ZERO;
    for (player, pos) in world.players.iter_mut().zip([0, 62, -190]) {
        player.pos = x(pos);
        player.move_target = None;
    }
    for (slot, skill, aim) in [(2, SkillId::S000, 0), (0, SkillId::S016, 62)] {
        let mut inputs = vec![PlayerInput::default(); 3];
        inputs[slot].cast = Some((skill, Some(x(aim))));
        world.step(inputs, dt);
    }
    for _ in 2..8 {
        world.step(vec![PlayerInput::default(); 3], dt);
    }
    let [fireball, bounce] = world.projectiles.as_slice() else {
        panic!("expected both projectiles immediately before impact");
    };
    assert_eq!(fireball.owner, 2);
    assert!(matches!(bounce.kind, ProjectileKind::W098b {
        proj: W098bProjKind::Bounce, gx, blast_dmg, target: Some(1), remaining, ..
    } if gx <= blast_dmg * Fix64::from_num(0.2) && remaining > Fix64::from_num(0.77)));

    for hp in [100, 5] {
        for fireball_first in [true, false] {
            let mut impact = world.clone();
            impact.players[0].hp = Fix64::from_num(hp);
            if !fireball_first {
                impact.projectiles.swap(0, 1);
            }

            impact.step(vec![PlayerInput::default(); 3], dt);

            assert!(!impact.projectiles.iter().any(|p| p.owner == 2));
            assert!(impact.projectiles.iter().any(|p| matches!(p.kind, ProjectileKind::W098b {
                proj: W098bProjKind::Bounce, target: Some(0), ..
            })));
            assert_eq!(impact.players[0].hp, Fix64::from_num((hp - 7).max(0)));
            assert_eq!(impact.players[0].last_hit_by, Some(2));
            assert_eq!(impact.damage_matrix[2][0], Fix64::from_num(7));
            assert_eq!(impact.damage_matrix[0][0], Fix64::ZERO);
            assert_eq!(impact.players[0].alive, hp > 7);
            let kills = if hp <= 7 { vec![(2, 0)] } else { vec![] };
            assert_eq!(impact.take_kills(), kills);
        }
    }
}

#[test]
fn lightning_fireball_splash_records_damage_and_commits_death_before_regen() {
    use game_core::world::CombatEvent;

    let dt = Fix64::from_num(1.0 / 60.0);
    let point = |x, y| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let aim = point(1000, 0);
    let idle = vec![PlayerInput::default(); 3];
    let mut base = World::new(3, 2102);
    base.sandbox = true;
    base.obstacles.clear();
    base.ice.clear();
    base.players[0].pos = Vec2::ZERO;
    base.players[1].pos = point(250, 350);
    base.players[2].pos = point(250, 100);

    let mut expected_damage = None;
    for (hp, regen) in [(100, 0.0), (5, 0.0), (5, 0.5)] {
        let mut world = base.clone();
        world.configure_regen(regen);
        world.players[2].hp = Fix64::from_num(hp);

        let mut inputs = idle.clone();
        inputs[0].cast = Some((SkillId::S000, Some(aim)));
        world.step(inputs, dt);
        for _ in 0..36 {
            if !world.players[0].caster.is_busy()
                && world.projectiles.iter().any(|p| p.owner == 0 && p.pos.x >= Fix64::from_num(130))
            {
                break;
            }
            world.step(idle.clone(), dt);
        }
        assert!(!world.players[0].caster.is_busy());
        assert_eq!(world.projectiles.len(), 1);

        let mut inputs = idle.clone();
        inputs[0].cast = Some((SkillId::S002, Some(aim)));
        world.step(inputs, dt);
        for _ in 0..12 {
            if world.combat_events.iter().any(|event| matches!(event, CombatEvent::Splash { .. })) {
                break;
            }
            world.step(idle.clone(), dt);
        }
        assert!(world.combat_events.iter().any(|event| matches!(event, CombatEvent::Splash { .. })));
        assert!(world.projectiles.is_empty());
        assert_eq!(world.players[2].last_hit_by, Some(0));
        assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
        let damage = world.damage_matrix[0][2];

        if hp == 100 {
            assert_eq!(damage, Fix64::from_num(100) - world.players[2].hp);
            assert!(damage > Fix64::from_num(5));
            assert_eq!(world.assist_damager_of(2, 1), Some(0));
            expected_damage = Some(damage);
        } else {
            assert_eq!(Some(damage), expected_damage);
            assert!(!world.players[2].alive);
            assert_eq!(world.players[2].hp, Fix64::ZERO);
            assert_eq!(world.take_kills(), vec![(0, 2)]);
            world.step(idle.clone(), dt);
            assert!(world.take_kills().is_empty(), "death must be committed only once");
        }
    }
}

#[test]
#[ignore = "audit: 098c fire staff burn stays on the struck unit rather than burning a later entrant"]
fn audit_fire_staff_burn_follows_victim() {
    use game_core::world::CombatEvent;
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let idle = vec![PlayerInput::default(); 3];
    let base = World::new(3, 21);
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], base.players[0].skill_levels.len());
    meta.begin_first_round_config();
    assert!(meta.profiles[0].buy_item(ItemId::FireStaff));
    assert_eq!(meta.profiles[0].gold, 13);
    // Isolate the instantaneous blast by changing only A's purchased mastery.
    let mut impact = None;
    let center = pos(-150, 0);
    for mastery in [false, true] {
        let mut w = base.clone();
        let mut match_state = meta.clone();
        if mastery { assert!(match_state.profiles[0].buy_mastery(1)); }
        assert!(match_state.tick_learning(41.0));
        for (p, profile) in w.players.iter_mut().zip(&match_state.profiles) {
            p.apply_profile_sync(profile);
        }
        w.reset_round();
        w.base_regen = 0.0;
        w.obstacles.clear();
        w.ice.clear();
        w.players[0].pos = pos(-400, 0);
        w.players[1].pos = pos(-100, 0);
        w.players[2].pos = pos(-150, 160);
        for frame in 0..90 {
            let mut inputs = idle.clone();
            if frame == 0 { inputs[0].cast = Some((SkillId::S000, Some(w.players[1].pos))); }
            w.step(inputs, dt);
            if w.players[1].last_hit_by.is_some() { break; }
        }
        assert_eq!(w.players[1].last_hit_by, Some(0));
        assert_eq!(w.damage_matrix[0][1], Fix64::from_num(2.75));
        assert_eq!(base.players[1].hp - w.players[1].hp, w.damage_matrix[0][1]);
        let area_credit = w.damage_matrix[0][2];
        let area_loss = base.players[2].hp - w.players[2].hp;
        assert_eq!(w.combat_events.iter().any(|e| matches!(e, CombatEvent::Explode { .. })), mastery);
        assert_eq!(area_loss > Fix64::ZERO, mastery);
        assert_eq!(w.players[2].last_hit_by, mastery.then_some(0));
        eprintln!("mastery={mastery}, C at impact: loss={area_loss}, credit={area_credit}");
        if !mastery { impact = Some(w); }
    }
    let mut field = impact.unwrap();
    // A's direct hit has already resolved. Only the continuing burn can
    // finish B in this clone, before knockback carries B out of range.
    let mut burn_finish = field.clone();
    burn_finish.players[1].hp = Fix64::from_num(0.01);
    for _ in 0..30 {
        burn_finish.step(idle.clone(), dt);
        if !burn_finish.players[1].alive { break; }
    }
    assert_eq!(burn_finish.take_kills(), vec![(0, 1)]);
    assert_eq!(burn_finish.assist_damager_of(1, 0), None);
    let mut outside = field.clone();
    let mut inputs = idle.clone();
    inputs[2].set_target = Some(center);
    field.step(inputs, dt);
    outside.step(idle.clone(), dt);
    for _ in 0..60 {
        field.step(idle.clone(), dt);
        outside.step(idle.clone(), dt);
    }
    let b_early = field.damage_matrix[0][1];
    assert!(b_early > Fix64::from_num(2.75));
    assert!((field.players[1].pos - center).length() > Fix64::from_num(105));
    let entrant_credit = field.damage_matrix[0][2];
    assert_eq!(outside.players[2].hp, base.players[2].hp);
    assert_eq!(outside.damage_matrix[0][2], Fix64::ZERO);
    assert_eq!(base.players[2].hp - field.players[2].hp, entrant_credit);
    assert_eq!(field.players[2].pos, center);
    // B has left the impact point. C intercepts B head-on while the burn
    // still has time left, and A's earlier direct hit qualifies for an assist.
    let mut intercept = outside.clone();
    intercept.players[1].hp = Fix64::ONE;
    intercept.players[2].pos = pos(350, 0);
    for frame in 0..80 {
        let mut inputs = idle.clone();
        if frame == 0 { inputs[2].cast = Some((SkillId::S000, Some(intercept.players[1].pos))); }
        intercept.step(inputs, dt);
        if !intercept.players[1].alive { break; }
    }
    assert_eq!(intercept.take_kills(), vec![(2, 1)]);
    assert_eq!(intercept.assist_damager_of(1, 2), Some(0));
    for _ in 0..120 { outside.step(idle.clone(), dt); }
    let b_final = outside.damage_matrix[0][1];
    // B fires an ordinary fireball at C. Find its collision frame with both
    // players healthy, then replay that single frame at two controlled HPs.
    let mut inputs = idle.clone();
    inputs[1].cast = Some((SkillId::S000, Some(field.players[2].pos)));
    field.step(inputs, dt);
    let mut before = field.clone();
    for _ in 0..90 {
        before = field.clone();
        field.step(idle.clone(), dt);
        if field.damage_matrix[1][2] > Fix64::ZERO { break; }
    }
    let direct = field.damage_matrix[1][2];
    let tick = field.damage_matrix[0][2] - before.damage_matrix[0][2];
    assert_eq!(direct, Fix64::from_num(3.5));
    let mut results = Vec::new();
    for hp in [direct, direct + Fix64::from_num(0.006)] {
        let mut w = before.clone();
        w.players[2].hp = hp;
        w.step(idle.clone(), dt);
        let kills = w.take_kills();
        assert_eq!(kills.len(), usize::from(!w.players[2].alive));
        assert!(!w.round_over());
        results.push(kills.first().map(|&(killer, victim)| {
            assert_eq!(victim, 2);
            (killer, w.assist_damager_of(victim, killer))
        }));
    }
    eprintln!("B credit including direct: {b_early} -> {b_final}, late entrant C={entrant_credit}, B finisher={direct}, A tick on C={tick}, (kill, assist)={results:?}");
    assert_eq!((entrant_credit, b_final > b_early, results),
        (Fix64::ZERO, true, vec![Some((1, None)), None]),
        "AUDIT_FIRE_STAFF_BURN_TARGET: the burn should stay on B and give no credit against the late entrant C under the Rust death threshold");
}

#[test]
#[ignore = "audit: repeated staff hits by the same caster refresh a single burn in 098c"]
fn audit_fire_staff_repeated_hits_refresh_one_burn() {
    use game_core::player::BuffKind;
    use game_core::world::ProjectileKind;
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let mut base = World::new(3, 21);
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], base.players[0].skill_levels.len());
    meta.begin_first_round_config();
    for profile in &mut meta.profiles[..2] {
        assert!(profile.buy_item(ItemId::FireStaff));
        assert_eq!(profile.gold, 13);
    }
    assert!(meta.tick_learning(41.0));
    for (p, profile) in base.players.iter_mut().zip(&meta.profiles) {
        p.apply_profile_sync(profile);
    }
    base.reset_round();
    base.obstacles.clear();
    base.ice.clear();
    base.base_regen = 0.0;
    base.players[0].pos = pos(-350, 0);
    base.players[1].pos = pos(350, 0);
    base.players[2].pos = Vec2::ZERO;
    let inputs = || {
        let mut inputs = vec![PlayerInput::default(); 3];
        // C continually walks back to the starting point after each knockback.
        inputs[2].set_target = Some(Vec2::ZERO);
        inputs
    };
    let burns = |w: &World| {
        w.projectiles.iter().filter_map(|p| match p.kind {
            ProjectileKind::Star { owner, damage_per_sec, remaining, .. } =>
                Some((owner, damage_per_sec, remaining)),
            _ => None,
        }).collect::<Vec<_>>()
    };
    let mut repeated_tick = None;
    let mut single_tick = None;
    for empowered in [false, true] {
        let mut w = base.clone();
        if empowered {
            let mut cast = inputs();
            cast[0].cast = Some((SkillId::S001, None));
            w.step(cast, dt);
            for _ in 0..90 {
                if w.players[0].has_buff(BuffKind::FireStaffWindow) && !w.players[0].caster.is_busy() { break; }
                w.step(inputs(), dt);
            }
            assert!(w.players[0].has_buff(BuffKind::FireStaffWindow));
            assert_eq!(w.players[2].hp, base.players[2].hp);
        }
        let mut hit_frames = Vec::new();
        let mut shots = 0;
        let mut first_dps = Fix64::ZERO;
        for frame in 0..420 {
            let mut cast = inputs();
            if shots < 2 && !w.players[0].caster.is_busy()
                && w.players[0].caster.cooldown_remaining(SkillId::S000) == Fix64::ZERO {
                cast[0].cast = Some((SkillId::S000, Some(w.players[2].pos)));
                shots += 1;
            }
            let old_credit = w.damage_matrix[0][2];
            w.step(cast, dt);
            // Direct hits exceed 2 HP. All burn ticks here are below 0.1 HP.
            if w.damage_matrix[0][2] - old_credit <= Fix64::from_num(2) { continue; }
            hit_frames.push(frame);
            let fields = burns(&w);
            if hit_frames.len() == 1 {
                first_dps = fields[0].1;
                continue;
            }
            assert_eq!(hit_frames.len(), 2);
            assert!(!w.players[0].has_buff(BuffKind::FireStaffWindow));
            let credit = w.damage_matrix[0][2];
            let gn = Fix64::from_num(w.players[0].gn_factor());
            w.step(inputs(), dt);
            let tick = w.damage_matrix[0][2] - credit;
            eprintln!("empowered={empowered}, hit frames={hit_frames:?}, fields after hit 2={fields:?}, next tick={tick}");
            if empowered {
                repeated_tick = Some(tick);
                single_tick = Some(first_dps * dt * gn);
            } else {
                assert_eq!(fields.len(), 1);
                assert_eq!(tick, first_dps * dt * gn);
            }
            break;
        }
        assert_eq!(hit_frames.len(), 2);
    }

    // Two casters hit from opposite sides. Reverse the firing order without
    // changing slot IDs, and compare two HP thresholds on the next shared tick.
    for first in [0, 1] {
        let second = 1 - first;
        let mut w = base.clone();
        for frame in 0..90 {
            let mut cast = inputs();
            for (slot, fire_on) in [(first, 0), (second, 3)] {
                if frame == fire_on { cast[slot].cast = Some((SkillId::S000, Some(w.players[2].pos))); }
            }
            w.step(cast, dt);
            if w.damage_matrix[second][2] > Fix64::ZERO { break; }
        }
        assert!(w.damage_matrix[first][2] > Fix64::from_num(2.75));
        assert_eq!(w.damage_matrix[second][2], Fix64::from_num(2.75));
        let before = w.clone();
        w.step(inputs(), dt);
        let tick = w.damage_matrix[first][2] - before.damage_matrix[first][2];
        assert!(tick > Fix64::ZERO);
        assert_eq!(tick, w.damage_matrix[second][2] - before.damage_matrix[second][2]);
        let mut attributed = Vec::new();
        for hp in [tick / Fix64::from_num(2), tick + tick / Fix64::from_num(2)] {
            let mut lethal = before.clone();
            lethal.players[2].hp = hp;
            lethal.step(inputs(), dt);
            let kills = lethal.take_kills();
            assert_eq!(kills.len(), 1);
            let (killer, victim) = kills[0];
            assert_eq!(victim, 2);
            let assist = lethal.assist_damager_of(victim, killer);
            assert_eq!(assist, Some(1 - killer));
            attributed.push((killer, assist));
        }
        eprintln!("first caster={first}, damage per caster on shared tick={tick}, (killer, assist)={attributed:?}");
    }
    assert_eq!(repeated_tick.unwrap(), single_tick.unwrap(),
        "AUDIT_FIRE_STAFF_REFRESH: the second ordinary hit should refresh the first empowered burn without adding another tick");
}

#[test]
#[ignore = "audit: fire staff burn duration uses both players' pocket-watch factors in 098c"]
fn audit_fire_staff_pocket_watch_duration() {
    use game_core::player::BuffKind;
    use game_core::world::ProjectileKind;
    let dt = Fix64::from_num(1.0 / 60.0);
    let idle = vec![PlayerInput::default(); 3];
    let mut observed = Vec::new();
    let mut reference = Vec::new();
    for (attacker_watch, victim_watch) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut base = World::new(3, 21);
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], base.players[0].skill_levels.len());
        meta.begin_first_round_config();
        let p = &mut meta.profiles[0];
        assert!(p.buy_item(ItemId::FireStaff));
        if attacker_watch {
            assert!(p.buy_mastery(3));
            assert!(p.buy_item(ItemId::PocketWatch1));
            assert_eq!(p.gold, 3);
        }
        if victim_watch { assert!(meta.profiles[2].buy_item(ItemId::PocketWatch1)); }
        assert!(meta.tick_learning(41.0));
        for (p, profile) in base.players.iter_mut().zip(&meta.profiles) { p.apply_profile_sync(profile); }
        base.reset_round();
        base.base_regen = 0.0;
        base.obstacles.clear();
        base.ice.clear();
        base.players[0].pos = Vec2::new(Fix64::from_num(-350), Fix64::ZERO);
        base.players[1].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(400));
        base.players[2].pos = Vec2::ZERO;
        let attacker_jn = base.players[0].jn();
        let ratio = attacker_jn / base.players[2].jn();
        for empowered in [false, true] {
            let mut w = base.clone();
            if empowered {
                let mut cast = idle.clone();
                cast[0].cast = Some((SkillId::S001, None));
                w.step(cast, dt);
                for _ in 0..90 {
                    if w.players[0].has_buff(BuffKind::FireStaffWindow) && !w.players[0].caster.is_busy() { break; }
                    w.step(idle.clone(), dt);
                }
                assert!(w.players[0].has_buff(BuffKind::FireStaffWindow));
            }
            let mut cast = idle.clone();
            cast[0].cast = Some((SkillId::S000, Some(Vec2::ZERO)));
            w.step(cast, dt);
            for _ in 0..90 {
                if w.players[2].last_hit_by == Some(0) { break; }
                w.step(idle.clone(), dt);
            }
            assert_eq!(w.damage_matrix[0][2], Fix64::from_num(2.75));
            let duration = w.projectiles.iter().find_map(|p| match p.kind {
                ProjectileKind::Star { remaining, .. } if p.owner == 0 => Some(remaining.to_num::<f64>()),
                _ => None,
            }).expect("burn field created on hit");
            // Compare assigned duration, not time to the final damage tick.
            let original = if empowered { 5.0 * attacker_jn * ratio } else { 2.5 * ratio };
            let milliseconds = |seconds: f64| (seconds * 1000.0).round() as i64;
            observed.push(milliseconds(duration));
            reference.push(milliseconds(original));
            eprintln!("watch A={attacker_watch} C={victim_watch}, empowered={empowered}: Rust {duration:.4}s, JASS {original:.4}s");
        }
    }
    assert_eq!(observed, reference, "AUDIT_FIRE_STAFF_WATCH: assigned burn duration differs from ab/Eb");
}

#[test]
#[ignore = "audit: reflected fireball explosion uses reflector mastery in 098c"]
fn audit_reflected_staff_fireball_uses_reflector_mastery() {
    use game_core::world::{CombatEvent, ProjectileKind};
    let dt = Fix64::from_num(1.0 / 60.0);
    let pos = |x: i32, y: i32| Vec2::new(Fix64::from_num(x), Fix64::from_num(y));
    let mut outcomes = Vec::new();
    for (shooter_mastery, reflector_mastery) in [(false, false), (true, false), (false, true)] {
        let mut w = World::new(3, 21);
        let mut m = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        m.begin_first_round_config();
        assert!(m.profiles[0].buy_item(ItemId::FireStaff));
        assert!(m.profiles[1].purchase_skill(CastKey::C, SkillId::S005));
        if shooter_mastery { assert!(m.profiles[0].buy_mastery(1)); }
        if reflector_mastery { assert!(m.profiles[1].buy_mastery(1)); }
        assert!(m.tick_learning(41.0));
        for (p, profile) in w.players.iter_mut().zip(&m.profiles) { p.apply_profile_sync(profile); }
        w.reset_round();
        w.obstacles.clear();
        w.ice.clear();
        w.base_regen = 0.0;
        w.players[0].pos = pos(-200, 0);
        w.players[1].pos = pos(200, 0);
        w.players[2].pos = pos(-150, 130);
        let mut inputs = vec![PlayerInput::default(); 3];
        inputs[1].cast = Some((SkillId::S005, None));
        w.step(inputs, dt);
        for _ in 0..120 {
            if w.players[1].shield() { break; }
            w.step(vec![PlayerInput::default(); 3], dt);
        }
        assert!(w.players[1].shield());
        let mut inputs = vec![PlayerInput::default(); 3];
        inputs[0].cast = Some((SkillId::S000, Some(w.players[1].pos)));
        w.step(inputs, dt);
        let mut reflected = false;
        let mut exploded = false;
        for _ in 0..120 {
            w.step(vec![PlayerInput::default(); 3], dt);
            reflected |= w.projectiles.iter().any(|p| p.alive && p.owner == 1 && matches!(p.kind, ProjectileKind::W098b { .. }));
            exploded |= w.combat_events.iter().any(|e| matches!(e, CombatEvent::Explode { .. }));
            if w.players[0].last_hit_by == Some(1) { break; }
        }
        assert!(reflected);
        assert_eq!(w.players[0].last_hit_by, Some(1));
        assert_eq!(w.players[1].hp, Fix64::from_num(100));
        assert!(w.damage_matrix[1][0] > Fix64::ZERO);
        let bystander_loss = Fix64::from_num(100) - w.players[2].hp;
        assert_eq!(w.damage_matrix[1][2], Fix64::ZERO, "AUDIT_PRECONDITION_REFLECTED_FIREBALL_LEDGER: bystander already has ledger damage before comparing mastery");
        let field_owner = w.projectiles.iter().find_map(|p| match p.kind {
            ProjectileKind::Star { owner, .. } => Some(owner),
            _ => None,
        });
        assert_eq!(field_owner, Some(1));
        eprintln!("shooter mastery={shooter_mastery}, reflector mastery={reflector_mastery}, explosion={exploded}, C loss={bystander_loss}, burn owner={field_owner:?}");
        outcomes.push((exploded, bystander_loss > Fix64::ZERO));
    }
    assert_eq!(outcomes, [(false, false), (false, false), (true, true)],
        "AUDIT_REFLECTED_FIREBALL_MASTERY: 098c reads the reflector's area mastery at destruction");
}

#[test]
#[ignore = "audit: avatar environment death can be recorded as a self-kill"]
fn audit_avatar_environment_death_does_not_award_self_kill() {
    let config = MatchConfig { game_mode: 3, ..Default::default() };
    let mut meta = MatchState::new(config, &[0, 1], 8);
    let mut world = World::new(2, 21);
    world.configure_mode(3);
    world.set_roles(Some(0), &[]);
    world.obstacles.clear();
    world.players[0].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
    world.players[0].hp = Fix64::from_num(1);
    world.players[1].pos = Vec2::ZERO;
    let dt = Fix64::from_num(1.0 / 60.0);
    for _ in 0..600 {
        if !world.players[0].alive { break; }
        world.step(vec![PlayerInput::default(); 2], dt);
    }
    assert!(!world.players[0].alive);
    assert_eq!(world.players[0].last_hit_by, Some(0), "avatar self-credit is initialized by set_roles");
    for (killer, victim) in world.take_kills() {
        meta.register_kill(killer);
        meta.register_death(victim);
    }
    assert_eq!(meta.profiles[0].total_kills, 0, "AUDIT_AVATAR_SELF_KILL: environment death must not award the avatar a kill against itself");
}

#[test]
#[ignore = "audit: per-update kill queue consumption affects serialized world hash"]
fn audit_deathmatch_kill_consumption_does_not_change_world_hash() {
    let mut worlds = [World::new(3, 990), World::new(3, 990)];
    for world in &mut worlds {
        world.configure_mode(2);
        world.obstacles.clear();
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
        world.players[1].hp = Fix64::from_num(5);
        world.players[2].pos = Vec2::new(Fix64::from_num(500), Fix64::ZERO);
    }
    let dt = Fix64::from_num(1.0 / 60.0);
    let mut first = true;
    for _ in 0..90 {
        let inputs = vec![PlayerInput { cast: if first { Some((SkillId::S001, None)) } else { None }, ..Default::default() }, PlayerInput::default(), PlayerInput::default()];
        first = false;
        for world in &mut worlds { world.step(inputs.clone(), dt); }
        assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]));
        if !worlds[0].players[1].alive { break; }
    }
    assert!(!worlds[0].players[1].alive && !worlds[0].round_over());
    assert_eq!(worlds[0].take_kills(), vec![(0, 1)], "host consumes kill after an update");
    // The client is catching up and has not yet reached its end-of-update consumption.
    for world in &mut worlds { world.step(vec![PlayerInput::default(); 3], dt); }
    assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "AUDIT_PER_UPDATE_KILL_HASH: identical simulation frames should hash identically despite update grouping");
}
