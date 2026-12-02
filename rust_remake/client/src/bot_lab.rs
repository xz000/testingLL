use super::{
    settle_round, Fix64, MatchConfig, MatchState, PlayerInput, SkillId, Vec2, World, TICK,
};
use game_core::meta::PlayerProfile;
use game_core::netcode::encode_player_input;
use game_core::world_ser::state_hash;
use std::io::{self, Write};
use std::sync::OnceLock;

// Training dummies have no shop profile. They use the same starting bindings as a new player.
static STARTER: OnceLock<PlayerProfile> = OnceLock::new();

pub(super) fn decide(world: &World, meta: &MatchState, slot: usize) -> PlayerInput {
    let me = &world.players[slot];
    let mut cmd = PlayerInput::default();
    if !me.alive || me.tied() || me.caster.is_busy() {
        return cmd;
    }
    let Some(target) = world
        .players
        .iter()
        .filter(|p| p.alive && p.team != me.team && !p.stealth())
        .min_by_key(|p| ((p.pos - me.pos).length_squared(), p.id))
    else {
        return cmd;
    };
    let distance = (target.pos - me.pos).length();
    let profile = meta
        .profiles
        .iter()
        .find(|p| p.player_id == me.id)
        .unwrap_or_else(|| {
            STARTER.get_or_init(|| PlayerProfile::new(0, game_core::MAX_SKILL_SLOTS))
        });
    let can_cast = |s: SkillId| {
        profile.key_slots.contains(&Some(s))
            && !me.silenced()
            && !me.tree_silenced(s.tree())
            && me.caster.cooldown_remaining(s) <= Fix64::ZERO
    };
    if distance > Fix64::ZERO && distance < Fix64::from_num(650) && can_cast(SkillId::S000) {
        cmd.cast = Some((SkillId::S000, Some(target.pos)));
    } else if distance < Fix64::from_num(190) && can_cast(SkillId::S001) {
        cmd.cast = Some((SkillId::S001, None));
    } else if me.pos.length() > world.arena_radius * Fix64::from_num(0.83) {
        cmd.set_target = Some(Vec2::ZERO);
    } else {
        cmd.set_target =
            Some(target.pos - (target.pos - me.pos).normalized() * Fix64::from_num(135));
    }
    cmd
}

#[derive(Debug, PartialEq)]
struct Outcome {
    ticks: u32,
    damage: Vec<f64>,
    casts: Vec<u32>,
    placement: Vec<u32>,
    scores: Vec<u32>,
    world_hash: u64,
    input_hash: u64,
}

fn duel(seed: u64, count: u32, trace: &mut impl Write) -> Result<Outcome, String> {
    writeln!(
        trace,
        "seed={seed} players={count}\ntick slot encoded_input_hex"
    )
    .map_err(|e| e.to_string())?;
    let (mut world, mut meta) = initial_state(seed, count);
    let ids: Vec<_> = (0..count).collect();
    let mut input_hash = 0xcbf29ce484222325u64;
    let mut casts = vec![0; ids.len()];
    let mut hit_opponent = vec![false; ids.len()];
    for tick in 1..=10800 {
        let inputs: Vec<_> = (0..ids.len()).map(|p| decide(&world, &meta, p)).collect();
        for (slot, input) in inputs.iter().enumerate() {
            casts[slot] += u32::from(input.cast.is_some());
            write!(trace, "{tick} {slot} ").map_err(|e| e.to_string())?;
            for b in encode_player_input(input) {
                write!(trace, "{b:02x}").map_err(|e| e.to_string())?;
                input_hash = (input_hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
            }
            writeln!(trace).map_err(|e| e.to_string())?;
        }
        world.step(inputs, Fix64::from_num(TICK));
        for victim in &world.players {
            if let Some(attacker) = victim.last_hit_by.filter(|&id| id != victim.id) {
                hit_opponent[attacker as usize] = true;
            }
        }
        if world.round_over() {
            let damage: Vec<_> = ids.iter().map(|&id| world.round_damage_of(id)).collect();
            if hit_opponent
                .iter()
                .zip(&damage)
                .filter(|(hit, d)| **hit && **d > 0.0)
                .count()
                < 2
            {
                return Err(format!(
                    "insufficient reciprocal combat at tick {tick}: {damage:?}"
                ));
            }
            let placement = world.placement();
            settle_round(&mut world, &mut meta);
            return Ok(Outcome {
                ticks: tick,
                placement,
                damage,
                casts,
                input_hash,
                scores: meta.profiles.iter().map(|p| p.score).collect(),
                world_hash: state_hash(&world),
            });
        }
    }
    Err("no round settlement within 10800 ticks".into())
}

fn initial_state(seed: u64, count: u32) -> (World, MatchState) {
    let mut world = World::new(count, seed);
    world.configure_terrain(0, 0);
    world.configure_shrink(12.0, 25.0);
    let ids: Vec<_> = (0..count).collect();
    let mut meta = MatchState::new(MatchConfig::default(), &ids, game_core::MAX_SKILL_SLOTS);
    meta.enter_first_round();
    (world, meta)
}

mod analysis;
pub(super) use analysis::analyze;

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let usage = "usage: --bot-duel [seed] [players: 2..4] [new trace file]";
    if args.len() > 3 {
        return Err(usage.into());
    }
    let seed = args
        .first()
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| usage)?
        .unwrap_or(42);
    let count = args
        .get(1)
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| usage)?
        .unwrap_or(2);
    if !(2..=4).contains(&count) {
        return Err(usage.into());
    }
    let mut trace: Box<dyn Write> = match args.get(2) {
        Some(path) => Box::new(io::BufWriter::new(
            std::fs::File::create_new(path).map_err(|e| e.to_string())?,
        )),
        None => Box::new(io::sink()),
    };
    let outcome = duel(seed, count, &mut trace);
    trace.flush().map_err(|e| e.to_string())?;
    println!("seed={seed} players={count} {:?}", outcome?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_duels_repeat_inputs_damage_and_settlement() {
        for count in [2, 3, 4] {
            let mut first = Vec::new();
            let mut second = Vec::new();
            let outcome = duel(42, count, &mut first).unwrap();
            assert_eq!(outcome, duel(42, count, &mut second).unwrap());
            assert_eq!(first, second);
            assert!(outcome.casts.iter().all(|&c| c > 0));
        }
    }
}
