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
