use game_core::fix::{bounce_off, Fix64, Vec2};
use game_core::player::BuffKind;
use game_core::skill::{SkillId, W098bOnHit, W098bProjKind};
use game_core::world::{BoomerangPhase, Obstacle, PlayerInput, Projectile, ProjectileKind, World};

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
