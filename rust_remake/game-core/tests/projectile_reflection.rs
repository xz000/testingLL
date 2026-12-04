use game_core::fix::{bounce_off, Fix64, Vec2};
use game_core::meta::{MatchConfig, MatchState};
use game_core::player::BuffKind;
use game_core::skill::{SkillId, W098bOnHit, W098bProjKind};
use game_core::world::{BoomerangPhase, CombatEvent, Obstacle, PlayerInput, Projectile, ProjectileKind, World};
use game_core::world_ser::{state_hash, world_from_bytes, world_to_bytes};

fn point(x: i32, y: i32) -> Vec2 {
    Vec2::new(Fix64::from_num(x), Fix64::from_num(y))
}

fn step(world: &mut World, cast: Option<(usize, SkillId, Vec2)>) {
    let mut inputs = vec![PlayerInput::default(); world.players.len()];
    if let Some((slot, skill, aim)) = cast {
        inputs[slot].cast = Some((skill, Some(aim)));
    }
    world.step(inputs, Fix64::from_num(1.0 / 60.0));
}

fn arena() -> World {
    let mut world = World::new(3, 8905);
    world.sandbox = true;
    world.obstacles.clear();
    world.ice.clear();
    world.configure_regen(0.0);
    for player in &mut world.players {
        player.move_target = None;
    }
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = point(1000, 0);
    world.players[2].pos = point(1100, 300);
    world
}

fn cast_until(skill: SkillId, condition: impl Fn(&Projectile) -> bool) -> Projectile {
    let mut world = arena();
    if skill == SkillId::S016 {
        world.players[1].pos = point(140, 0);
    }
    step(&mut world, Some((0, skill, point(700, 0))));
    for _ in 0..180 {
        if let Some(projectile) = world.projectiles.iter().find(|p| p.alive && condition(p)) {
            return *projectile;
        }
        step(&mut world, None);
    }
    panic!("missing projectile for {skill:?}");
}

fn at_shield(mut projectile: Projectile, shield_owner: usize) -> World {
    let mut world = arena();
    world.players[0].pos = point(-400, 0);
    world.players[1].pos = point(200, 600);
    world.players[2].pos = point(250, 650);
    world.players[shield_owner].pos = Vec2::ZERO;
    activate_shield(&mut world, shield_owner);
    projectile.pos = point(-35, 0);
    let ProjectileKind::W098b { vel, .. } = &mut projectile.kind else {
        panic!("expected a Warlock projectile");
    };
    *vel = point(600, 0);
    world.projectiles.push(projectile);
    world
}

fn activate_shield(world: &mut World, owner: usize) {
    let pos = world.players[owner].pos;
    step(world, Some((owner, SkillId::S005, pos)));
    for _ in 0..60 {
        if world.players[owner].shield() {
            return;
        }
        step(world, None);
    }
    panic!("S005 did not activate");
}

fn only_projectile(world: &World) -> &Projectile {
    let [projectile] = world.projectiles.as_slice() else {
        panic!("expected exactly one projectile");
    };
    projectile
}

fn fireball_at_shield(pos: Vec2, vel: Vec2) -> World {
    let fireball = cast_until(SkillId::S000, |projectile| {
        matches!(projectile.kind, ProjectileKind::W098b { is_fireball: true, .. })
    });
    let mut world = at_shield(fireball, 1);
    world.projectiles[0].pos = pos;
    let ProjectileKind::W098b { vel: speed, radius, .. } = &mut world.projectiles[0].kind else {
        panic!("expected a fireball");
    };
    assert_eq!(*radius, Fix64::from_num(25));
    *speed = vel;
    world
}

#[test]
fn fireball_sweeps_the_shield_edge_without_reflecting_near_misses() {
    let mut graze = fireball_at_shield(
        Vec2::new(Fix64::from_num(-8), Fix64::from_num(549) / 10),
        point(1000, 0),
    );
    let mut near_miss = graze.clone();
    near_miss.projectiles[0].pos.y = Fix64::from_num(56);
    let mut leaving = graze.clone();
    leaving.projectiles[0].pos = point(50, 0);
    let mut inward = leaving.clone();
    inward.projectiles[0].pos.x = Fix64::from_num(-50);
    let hp = graze.players[1].hp;

    step(&mut graze, None);
    step(&mut near_miss, None);
    step(&mut leaving, None);
    step(&mut inward, None);

    let reflected = only_projectile(&graze);
    assert_eq!(reflected.owner, 1);
    assert!(reflected.pos.length() > Fix64::from_num(55));
    assert!(matches!(reflected.kind, ProjectileKind::W098b { vel, .. } if vel.y > Fix64::ZERO));
    assert_eq!(graze.players[1].hp, hp);
    assert_eq!(only_projectile(&near_miss).owner, 0);
    assert_eq!(only_projectile(&leaving).owner, 0);
    assert_eq!(only_projectile(&inward).owner, 1);
    assert!(only_projectile(&inward).pos.x < Fix64::from_num(-55));
    assert_eq!(inward.players[1].hp, hp);
}

#[test]
fn point_blank_fireball_uses_the_actual_body_radius() {
    for (radius, contact_distance) in [(30, 55), (50, 75)] {
        let mut world = arena();
        world.players[1].radius = Fix64::from_num(radius);
        world.players[1].pos = point(30 + radius, 0);
        activate_shield(&mut world, 1);
        let shield_hp = world.players[1].hp;
        let mut away = world.clone();
        let near_miss = fireball_at_shield(point(-8, contact_distance + 1), point(1000, 0));

        step(&mut world, Some((0, SkillId::S000, point(500, 0))));
        step(&mut away, Some((0, SkillId::S000, point(-500, 0))));

        assert!(world.projectiles.is_empty(), "the reflected fireball reaches its caster within the same tick");
        assert_eq!(world.players[1].hp, shield_hp);
        assert_eq!(world.players[0].last_hit_by, Some(1));
        assert_eq!(world.damage_matrix[1][0], Fix64::from_num(7));
        assert_eq!(only_projectile(&away).owner, 0);
        assert!(only_projectile(&away).pos.x < Fix64::ZERO);

        let mut near_miss = near_miss;
        near_miss.players[1].radius = Fix64::from_num(radius);
        let mut graze = near_miss.clone();
        graze.projectiles[0].pos.y = Fix64::from_num(contact_distance) - Fix64::from_num(0.1);
        step(&mut near_miss, None);
        step(&mut graze, None);
        assert_eq!(only_projectile(&near_miss).owner, 0);
        assert_eq!(only_projectile(&graze).owner, 1);
    }
}

#[test]
fn reflected_fireball_hits_within_its_remaining_lifetime() {
    for (lifetime_ms, hit) in [(100, true), (15, true), (11, false)] {
        let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
        world.players[2].pos = point(-118, 0);
        world.players[2].team = world.players[0].team;
        let ProjectileKind::W098b { remaining, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a fireball");
        };
        *remaining = Fix64::from_num(lifetime_ms) / 1000;
        let shield_hp = world.players[1].hp;
        step(&mut world, None);
        assert!(world.projectiles.is_empty());
        assert_eq!(world.players[1].hp, shield_hp);
        assert_eq!(world.players[2].last_hit_by, hit.then_some(1), "lifetime {lifetime_ms} ms");
    }
}

#[test]
fn reflected_fireball_credits_lethal_damage_to_the_shield_owner() {
    let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
    world.players[0].pos = point(-118, 0);
    world.players[0].hp = Fix64::from_num(10);
    world.players[0].growth = 0.5;
    world.players[1].growth = 1.5;
    let shield_hp = world.players[1].hp;

    step(&mut world, None);

    assert!(!world.players[0].alive);
    assert_eq!(world.players[0].last_hit_by, Some(1));
    assert_eq!(world.players[1].hp, shield_hp);
    assert_eq!(world.damage_matrix[1][0], Fix64::from_num(10.5));
    assert_eq!(world.damage_matrix[0], [Fix64::ZERO; 3]);
    assert_eq!(world.take_kills(), [(1, 0)]);
}

#[test]
fn posthumous_reflected_fireball_scores_once_for_the_shield_owner() {
    let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
    world.configure_mode(2);
    world.configure_shrink(60.0, 30.0);
    let mut meta = MatchState::new(MatchConfig { game_mode: 2, ..Default::default() }, &[0, 1, 2], 8);
    meta.enter_first_round();
    let shield_gold = meta.profiles[1].gold;
    let shooter_gold = meta.profiles[0].gold;
    meta.profiles[1].current_streak = 3;

    step(&mut world, None);
    assert_eq!(only_projectile(&world).owner, 1);
    world.sandbox = false;
    world.players[1].pos = point(1800, 0);
    world.players[1].hp = Fix64::from_num(0.1);
    step(&mut world, None);
    assert!(!world.players[1].alive && world.players[0].alive);
    assert!(!meta.settle_deathmatch_frame(&mut world));
    assert_eq!(meta.profiles[1].current_streak, 0);

    world.players[0].pos = only_projectile(&world).pos + point(-58, 0);
    world.players[0].hp = Fix64::from_num(3);
    step(&mut world, None);
    assert!(!world.players[0].alive && !world.players[1].alive);
    assert_eq!(world.players[0].last_hit_by, Some(1));

    // A rejoining node can recover between damage and score settlement.
    let snapshot = game_core::world_ser::pack_snapshot(&world_to_bytes(&world), &meta);
    let (mut world, mut meta) = game_core::world_ser::snapshot_from_bytes(&snapshot).unwrap();
    for _ in 0..2 {
        assert!(!meta.settle_deathmatch_frame(&mut world));
        assert_eq!(meta.profiles[1].total_kills, 1);
        assert_eq!(meta.profiles[1].score, meta.config.score_per_kill);
        assert_eq!(meta.profiles[1].gold, shield_gold + meta.config.kill_gold());
        assert_eq!(meta.profiles[1].current_streak, 0);
        assert_eq!(meta.profiles[0].total_kills, 0);
        assert_eq!(meta.profiles[0].gold, shooter_gold);
    }
}

#[test]
fn reflected_fireball_can_intercept_its_original_owners_other_fireball() {
    let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
    let mut incoming = world.projectiles[0];
    incoming.pos = point(-113, 0);
    let ProjectileKind::W098b { vel, .. } = &mut incoming.kind else {
        panic!("expected a fireball");
    };
    *vel = Vec2::ZERO;
    world.projectiles.push(incoming);
    step(&mut world, None);
    assert!(world.projectiles.is_empty());
}

#[test]
fn reflected_fireball_blast_starts_at_interception_instead_of_frame_end() {
    let mut base = fireball_at_shield(point(-59, 0), point(1000, 0));
    base.players[0].pos = point(-500, 0);
    base.players[1].mastery[1] = 2;
    base.players[2].team = base.players[0].team;
    let mut blocker = base.projectiles[0];
    blocker.pos = point(-113, 0);
    let ProjectileKind::W098b { vel, .. } = &mut blocker.kind else {
        panic!("expected a fireball");
    };
    *vel = Vec2::ZERO;
    base.projectiles.push(blocker);

    for (target_x, hit) in [(-260, true), (-262, false)] {
        let mut world = base.clone();
        world.players[2].pos = point(target_x, 0);
        step(&mut world, None);
        assert!(world.projectiles.is_empty());
        let blasts: Vec<_> = world.combat_events.iter().filter_map(|event| match event {
            CombatEvent::Explode { pos, radius } => Some((*pos, *radius)),
            _ => None,
        }).collect();
        assert_eq!(blasts.len(), 1);
        assert!((blasts[0].0.x - Fix64::from_num(-63)).abs() < Fix64::from_num(0.001));
        assert_eq!(blasts[0].1, Fix64::from_num(198.4));
        assert_eq!(world.players[2].last_hit_by, hit.then_some(1));
        assert_eq!(world.damage_matrix[0][2], Fix64::ZERO);
    }
}

#[test]
fn reflection_invalidates_the_fireballs_original_interception() {
    let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
    let mut other = world.projectiles[0];
    other.owner = 1;
    other.pos = Vec2::ZERO;
    let ProjectileKind::W098b { vel, .. } = &mut other.kind else {
        panic!("expected a fireball");
    };
    *vel = Vec2::ZERO;
    world.projectiles.push(other);
    step(&mut world, None);
    assert_eq!(world.projectiles.len(), 2);
    assert!(world.projectiles.iter().all(|projectile| projectile.owner == 1));
}

#[test]
fn second_shield_reflects_but_ends_fireball_travel_for_the_tick() {
    let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
    let fireball = world.projectiles.pop().expect("first fireball");
    world.players[2].pos = point(-120, 0);
    world.players[2].team = world.players[0].team;
    activate_shield(&mut world, 2);
    world.projectiles.push(fireball);
    step(&mut world, None);
    let fireball = only_projectile(&world);
    assert_eq!(fireball.owner, 2);
    assert!((fireball.pos.x + Fix64::from_num(65)).abs() < Fix64::from_num(0.01));
    assert!(matches!(fireball.kind, ProjectileKind::W098b { vel, .. } if vel.x > Fix64::ZERO));
}

#[test]
fn reflected_fireball_can_hit_a_pillar_in_the_same_tick() {
    let mut world = fireball_at_shield(point(-59, 0), point(1000, 0));
    world.obstacles.push(Obstacle::new(point(-118, 0), 30.0));
    step(&mut world, None);
    assert!(world.projectiles.is_empty());
    assert_eq!(world.obstacles[0].hp, 33);
}

#[test]
fn fireball_resolves_only_the_first_pillar_or_shield_contact() {
    let base = fireball_at_shield(point(-38, 44), point(1000, 0));
    let mut shield_first = base.clone();
    let mut pillar_first = base.clone();
    let mut tied = base;
    // Both circles intersect during the same frame. Only the pillar changes.
    let pillar_y = Fix64::from_num(18.02);
    shield_first.obstacles.push(Obstacle::new(Vec2::new(Fix64::from_num(-31), pillar_y), 1.0));
    pillar_first.obstacles.push(Obstacle::new(Vec2::new(Fix64::from_num(-36), pillar_y), 1.0));
    tied.obstacles.push(Obstacle::new(point(0, 88), 30.0));
    let mut restored = world_from_bytes(&world_to_bytes(&shield_first)).expect("restore before impact");
    step(&mut shield_first, None);
    step(&mut pillar_first, None);
    step(&mut tied, None);
    step(&mut restored, None);
    assert_eq!(shield_first.obstacles[0].hp, 40);
    assert_eq!(only_projectile(&shield_first).owner, 1);
    assert_eq!(pillar_first.obstacles[0].hp, 33);
    assert!(pillar_first.projectiles.iter().all(|projectile| projectile.owner != 1));
    assert_eq!(tied.obstacles[0].hp, 33, "pillar retains precedence at equal distance");
    assert_eq!(state_hash(&restored), state_hash(&shield_first));
}

#[test]
fn fireball_can_hit_a_player_only_within_its_remaining_lifetime() {
    let mut reaches = fireball_at_shield(point(-65, 0), point(1000, 0));
    reaches.players[1].remove_buff(BuffKind::Reflect);
    reaches.projectiles[0].pos.x =
        -(reaches.players[1].radius + Fix64::from_num(25 + 5));
    let mut expires = reaches.clone();
    for (world, ms) in [(&mut reaches, 10), (&mut expires, 2)] {
        let ProjectileKind::W098b { remaining, .. } = &mut world.projectiles[0].kind else {
            panic!("expected a fireball");
        };
        *remaining = Fix64::from_num(ms) / 1000;
        step(world, None);
        assert!(world.projectiles.is_empty());
    }
    assert_eq!(reaches.players[1].last_hit_by, Some(0));
    assert!(reaches.damage_matrix[0][1] > Fix64::ZERO);
    assert_eq!(expires.players[1].last_hit_by, None);
    assert_eq!(expires.damage_matrix[0][1], Fix64::ZERO);
}

#[test]
fn reflected_homing_projectile_reacquires_from_shield_owners_team() {
    let mut projectile = cast_until(SkillId::S003, |_| true);
    let ProjectileKind::W098b { target, .. } = &mut projectile.kind else {
        panic!("expected S003 projectile");
    };
    *target = Some(1);
    let mut world = at_shield(projectile, 1);
    let shield_hp = world.players[1].hp;

    step(&mut world, None);

    let reflected = only_projectile(&world);
    assert_eq!(reflected.owner, 1);
    assert!(
        matches!(reflected.kind, ProjectileKind::W098b { target: None, vel, .. } if vel.x < Fix64::ZERO)
    );
    assert_eq!(world.players[1].hp, shield_hp);

    step(&mut world, None);
    assert!(matches!(
        only_projectile(&world).kind,
        ProjectileKind::W098b {
            target: Some(0),
            ..
        }
    ));
}

#[test]
fn reflected_bounce_keeps_the_previous_victim_excluded() {
    let projectile = cast_until(SkillId::S016, |p| {
        matches!(
            p.kind,
            ProjectileKind::W098b {
                proj: W098bProjKind::Bounce,
                target: Some(1),
                ..
            }
        )
    });
    let mut world = at_shield(projectile, 2);

    step(&mut world, None);

    let reflected = only_projectile(&world);
    assert_eq!(reflected.owner, 2);
    assert!(matches!(
        reflected.kind,
        ProjectileKind::W098b {
            target: Some(1),
            ..
        }
    ));
    world.players[1].pos = reflected.pos + point(-10, 0);
    let hp = world.players[1].hp;

    step(&mut world, None);

    assert_eq!(world.players[1].hp, hp);
    assert_eq!(world.damage_matrix[2][1], Fix64::ZERO);
    assert!(matches!(
        only_projectile(&world).kind,
        ProjectileKind::W098b {
            target: Some(1),
            ..
        }
    ));
}

#[test]
fn reflected_drain_slow_does_not_reopen_a_spent_redirect() {
    let mut projectile = cast_until(SkillId::S014, |p| {
        matches!(
            p.kind,
            ProjectileKind::W098b {
                on_hit: W098bOnHit::DrainSlow,
                target: Some(_),
                ..
            }
        )
    });
    let ProjectileKind::W098b {
        target, remaining, ..
    } = &mut projectile.kind
    else {
        panic!("expected S014A projectile");
    };
    let previous_target = *target;
    *remaining = Fix64::from_num(0.02);
    let mut world = at_shield(projectile, 1);

    step(&mut world, None);

    let reflected = only_projectile(&world);
    assert_eq!(reflected.owner, 1);
    assert!(
        matches!(reflected.kind, ProjectileKind::W098b { target, .. } if target == previous_target)
    );

    step(&mut world, None);
    assert!(world.projectiles.is_empty());
}

#[test]
fn reflected_boomerang_enters_home_with_mirrored_velocity_and_original_owner() {
    let projectile = cast_until(SkillId::S004, |_| true);
    let mut world = at_shield(projectile, 1);
    let shield_hp = world.players[1].hp;
    let mut unreflected = world.clone();
    unreflected.players[1].pos = point(0, 500);
    unreflected.players[1].remove_buff(BuffKind::Reflect);
    step(&mut unreflected, None);
    let incoming = only_projectile(&unreflected);
    let ProjectileKind::W098b { vel, .. } = incoming.kind else {
        panic!("expected S004 projectile");
    };
    let expected = bounce_off(vel, world.players[1].pos - incoming.pos, Fix64::ONE);
    assert!(expected.x < -Fix64::from_num(500));

    step(&mut world, None);

    let reflected = only_projectile(&world);
    assert_eq!(reflected.owner, 0);
    assert_eq!(world.players[1].hp, shield_hp);
    assert!(matches!(reflected.kind, ProjectileKind::W098b {
        bob_phase: BoomerangPhase::Home, vel, remaining, ..
    } if vel == expected && remaining == Fix64::ZERO));
}

#[test]
fn reflected_lightning_hits_original_caster_and_credits_shield_owner() {
    let mut world = arena();
    world.players[1].pos = point(250, 0);
    world.players[0].hp = Fix64::from_num(5);
    activate_shield(&mut world, 1);
    let shield_hp = world.players[1].hp;
    let mut without_shield = world.clone();
    without_shield.players[1].remove_buff(BuffKind::Reflect);

    let cast = Some((0, SkillId::S002, point(500, 0)));
    step(&mut world, cast);
    step(&mut without_shield, cast);

    let [(_, impact, _), (reflected_from, reflected_to, _)] = world.lightning_visual.as_slice()
    else {
        panic!("expected one incident and one reflected segment");
    };
    assert_eq!(*impact, point(220, 0));
    assert_eq!(*reflected_from, *impact);
    assert_eq!(*reflected_to, point(30, 0));
    assert_eq!(world.players[1].hp, shield_hp);
    assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
    assert_eq!(world.damage_matrix[1][0], Fix64::from_num(7));
    assert!(!world.players[0].alive);
    assert_eq!(world.take_kills(), vec![(1, 0)]);
    assert_eq!(without_shield.damage_matrix[0][1], Fix64::from_num(7));
    assert!(without_shield.players[0].alive);
}

#[test]
fn lightning_uses_the_body_edge_and_passes_outside_it() {
    let mut base = arena();
    base.players[1].pos = point(250, 0);
    activate_shield(&mut base, 1);
    for (y, reflects) in [(29, true), (30, false), (31, false), (90, false)] {
        let mut world = base.clone();
        world.players[0].pos = point(0, y);
        step(&mut world, Some((0, SkillId::S002, point(500, y))));
        assert_eq!(world.lightning_visual.len(), if reflects { 2 } else { 1 }, "offset {y}");
        assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
        if reflects {
            let (_, impact, _) = world.lightning_visual[0];
            let (reflected_from, reflected_to, _) = world.lightning_visual[1];
            assert_eq!(reflected_from, impact);
            assert!(((impact - world.players[1].pos).length() - world.players[1].radius).abs() < Fix64::from_num(0.001));
            assert!(reflected_to.y > impact.y);
        } else {
            assert_eq!(world.lightning_visual[0].1, point(630, y));
        }
    }
}

#[test]
fn lightning_stops_at_pillar_or_shield_when_it_cannot_continue() {
    for (shield_x, pillar_first, expected_end) in [(250, true, 95), (650, false, 620)] {
        let mut world = arena();
        world.players[1].pos = point(shield_x, 0);
        activate_shield(&mut world, 1);
        if pillar_first {
            world.obstacles.push(Obstacle::new(point(120, 0), 25.0));
        }

        step(&mut world, Some((0, SkillId::S002, point(800, 0))));

        let [(_, end, _)] = world.lightning_visual.as_slice() else {
            panic!("expected one terminal segment with shield at {shield_x}");
        };
        assert_eq!(*end, point(expected_end, 0));
        assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
        assert_eq!(world.damage_matrix[1][0], Fix64::ZERO);
    }
}

#[test]
fn lightning_stops_on_an_enemy_shield_at_point_blank_and_passes_a_friendly_one() {
    let mut world = arena();
    world.players[1].pos = point(60, 0);
    world.players[2].pos = point(350, 0);
    activate_shield(&mut world, 1);
    let mut friendly = world.clone();
    friendly.players[1].team = friendly.players[0].team;

    let cast = Some((0, SkillId::S002, point(500, 0)));
    step(&mut world, cast);
    step(&mut friendly, cast);

    assert!(world.lightning_visual.is_empty());
    assert_eq!(world.damage_matrix[0][1], Fix64::ZERO);
    assert_eq!(world.damage_matrix[0][2], Fix64::ZERO);
    assert_eq!(friendly.lightning_visual.len(), 1);
    assert_eq!(friendly.damage_matrix[0][1], Fix64::ZERO);
    assert_eq!(friendly.damage_matrix[0][2], Fix64::from_num(7));
}
