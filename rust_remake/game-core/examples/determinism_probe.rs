//! Headless replay fingerprint for comparing builds. It is not a cross-platform proof.
use game_core::fix::{Fix64, Vec2};
use game_core::world::{PlayerInput, World};
use game_core::world_ser::state_hash;

fn main() {
    let mut world = World::new(2, 0x4d595df4);
    world.sandbox = true;
    world.obstacles.clear();
    world.players[0].pos = Vec2::ZERO;
    world.players[1].pos = Vec2::new(Fix64::from_num(1500), Fix64::from_num(1500));
    world.players[0].phoenix_remaining = Fix64::from_num(20);
    world.ice = vec![(Vec2::ZERO, Fix64::from_num(250))];
    let dt = Fix64::from_num(1.0 / 60.0);
    println!("probe=v1 protocol={} frames=600", game_core::PROTOCOL_VERSION);
    println!("initial={:016x}", state_hash(&world));
    for frame in 0..600 {
        let target = match (frame / 40) % 4 {
            0 => Vec2::new(Fix64::from_num(500), Fix64::ZERO),
            1 => Vec2::new(Fix64::ZERO, Fix64::from_num(500)),
            2 => Vec2::new(Fix64::from_num(-500), Fix64::ZERO),
            _ => Vec2::new(Fix64::ZERO, Fix64::from_num(-500)),
        };
        let first = PlayerInput {
            set_target: Some(target),
            phoenix_order: frame % 19 == 0,
            ..Default::default()
        };
        world.step(vec![first, PlayerInput::default()], dt);
        if (frame + 1) % 100 == 0 {
            println!("frame={:03} hash={:016x}", frame + 1, state_hash(&world));
        }
    }
}
