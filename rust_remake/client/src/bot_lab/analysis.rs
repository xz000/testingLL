use super::*;
use game_core::{netcode::decode_player_input, world::CombatEvent};
use std::io::BufRead;

fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

pub(crate) fn analyze(args: &[String]) -> io::Result<()> {
    let [input, output] = args else {
        return Err(invalid("usage: --analyze-bot-replay INPUT NEW_EVENTS_FILE"));
    };
    let input = io::BufReader::new(std::fs::File::open(input)?);
    let mut output = io::BufWriter::new(std::fs::File::create_new(output)?);
    let summary = replay(input, &mut output)?;
    output.flush()?;
    println!("{summary}");
    Ok(())
}

fn replay(input: impl BufRead, out: &mut impl Write) -> io::Result<String> {
    let mut lines = input.lines();
    let header = lines
        .next()
        .transpose()?
        .ok_or_else(|| invalid("missing header"))?;
    let (seed, count) = header
        .strip_prefix("seed=")
        .and_then(|s| s.split_once(" players="))
        .ok_or_else(|| invalid("invalid trace header"))?;
    let seed = seed.parse().map_err(|_| invalid("invalid seed"))?;
    let count = count.parse().map_err(|_| invalid("invalid count"))?;
    if !(2..=4).contains(&count)
        || lines.next().transpose()?.as_deref() != Some("tick slot encoded_input_hex")
    {
        return Err(invalid("unsupported bot trace"));
    }
    let (mut world, mut meta) = initial_state(seed, count);
    writeln!(out, "tick,event,source,subject,value")?;
    for tick in 1..=10800 {
        let mut inputs = Vec::with_capacity(count as usize);
        for slot in 0..count {
            let row = lines
                .next()
                .transpose()?
                .ok_or_else(|| invalid("trace ended before settlement"))?;
            let mut fields = row.split_whitespace();
            if fields.next().and_then(|s| s.parse().ok()) != Some(tick)
                || fields.next().and_then(|s| s.parse().ok()) != Some(slot)
            {
                return Err(invalid("missing or out-of-order input"));
            }
            let hex = fields.next().ok_or_else(|| invalid("missing input"))?;
            if fields.next().is_some() || !hex.is_ascii() || hex.len() % 2 != 0 || hex.len() > 4096
            {
                return Err(invalid("invalid input hex"));
            }
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| invalid("invalid hex")))
                .collect::<io::Result<Vec<_>>>()?;
            let cmd = decode_player_input(&bytes).map_err(invalid)?;
            if encode_player_input(&cmd) != bytes {
                return Err(invalid("noncanonical input"));
            }
            if let Some((skill, _)) = cmd.cast {
                writeln!(out, "{tick},cast_request,{slot},,{}", skill.as_u32())?;
            }
            inputs.push(cmd);
        }
        let before: Vec<_> = world.players.iter().map(|p| (p.hp, p.alive)).collect();
        world.step(inputs, Fix64::from_num(TICK));
        for event in &world.combat_events {
            if let CombatEvent::Trace {
                kind,
                source,
                subject,
                hp_after,
            } = event
            {
                writeln!(
                    out,
                    "{tick},{kind},{},{subject},{}",
                    source.map(|x| x.to_string()).unwrap_or_default(),
                    hp_after.map(|x| x.to_string()).unwrap_or_default()
                )?;
            }
        }
        for (p, (hp, alive)) in world.players.iter().zip(before) {
            if hp != p.hp {
                writeln!(out, "{tick},hp_delta,,{},{}", p.id, p.hp - hp)?;
            }
            if alive && !p.alive {
                writeln!(
                    out,
                    "{tick},death,{},{},0",
                    p.last_hit_by.map(|x| x.to_string()).unwrap_or_default(),
                    p.id
                )?;
            }
        }
        if world.round_over() {
            if lines.next().transpose()?.is_some() {
                return Err(invalid("extra input after settlement"));
            }
            settle_round(&mut world, &mut meta);
            let hash = state_hash(&world);
            writeln!(out, "{tick},settlement_world_hash,,,{hash}")?;
            return Ok(format!(
                "seed={seed} ticks={tick} world_hash={hash} scores={:?}",
                meta.profiles.iter().map(|p| p.score).collect::<Vec<_>>()
            ));
        }
    }
    Err(invalid("no settlement within tick limit"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recorded_inputs_reproduce_the_original_world() {
        let mut input = Vec::new();
        let original = duel(42, 2, &mut input).unwrap();
        let mut events = Vec::new();
        let report = replay(input.as_slice(), &mut events).unwrap();
        assert!(report.contains(&format!("world_hash={}", original.world_hash)));
        assert_eq!(
            String::from_utf8(events)
                .unwrap()
                .matches(",death,")
                .count(),
            2
        );
        assert!(replay(&input[..input.len() / 2], &mut Vec::new()).is_err());
    }
}
