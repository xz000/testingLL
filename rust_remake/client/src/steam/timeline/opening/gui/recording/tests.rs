use super::*;
use crate::replay::{verify_chat_file, RecordedMessage};
use game_core::{item::ItemId::Boots1, shop::ShopCommand::BuyItem};
use net::unified::Action;

fn start() -> (Running, World, MatchState) {
    let mut o = super::super::super::tests::setup();
    o.rules.shrink_delay_secs = 0.0;
    o.rules.shrink_total_secs = 9.0;
    let s = Started::apply(900, 100, 200, 0, &vec![(0, o.encode())]).unwrap();
    let (run, world, meta, _, slot) = Running::from_start(s);
    assert_eq!(slot, 1);
    (run, world, meta)
}

pub(in crate::steam::timeline::opening::gui) fn open(
    run: &mut Running,
    w: &World,
    m: &MatchState,
    returning: bool,
    chat: bool,
) -> PathBuf {
    let r = Recording::start(&std::env::temp_dir(), 42, run, w, m, returning, chat).unwrap();
    let path = r.path.clone();
    run.recording = Some(r);
    path
}

fn step(run: &mut Running, w: &mut World, m: &mut MatchState) {
    let seq = run.clock.next_seq;
    let before = run.clock.input_phase(m);
    let mut frame: FrameData = (0..3).map(|i| (i, Action::Idle.encode())).collect();
    match before {
        InputPhase::Shop(1) if seq == 1 => {
            frame[1].1 = Action::Shop {
                round: 1,
                command: BuyItem(Boots1),
            }
            .encode();
        }
        InputPhase::Battle(round) if seq == run.clock.battle_seq => {
            for (i, (slot, bytes)) in frame.iter_mut().enumerate() {
                let x = [0, 1500, -1500][i];
                *bytes = Action::Battle {
                    round,
                    input: crate::PlayerInput {
                        set_target: Some(crate::Vec2::new(
                            crate::Fix64::from_num(x),
                            crate::Fix64::ZERO,
                        )),
                        ..Default::default()
                    },
                }
                .encode();
                assert_eq!(*slot as usize, i);
            }
        }
        _ => {}
    }
    let feedback = run.apply(w, m, 1, seq, &frame).unwrap();
    if seq == 1 {
        assert_eq!(feedback, Some((BuyItem(Boots1), Ok(()))));
    }
    applied(&mut run.recording, &run.clock, w, m, seq, &frame);
}

fn finish(r: &mut Running, w: &mut World, m: &mut MatchState) {
    while r.clock.input_phase(m) != InputPhase::Finished {
        assert!(r.clock.next_seq < 15000);
        step(r, w, m);
    }
    assert!(r.recording.is_none());
    assert_eq!(m.round, 2);
}

#[test]
fn local_chat_choice_changes_only_the_sidecar() {
    let record = |enabled| {
        let (mut run, mut world, mut meta) = start();
        let path = open(&mut run, &world, &meta, false, enabled);
        while run.clock.input_phase(&meta) != InputPhase::Battle(1) {
            assert!(run.clock.next_seq < 1_000);
            step(&mut run, &mut world, &mut meta);
        }
        if let Some((frame, chat)) = run.recorded_chat() {
            chat.push(RecordedMessage {
                round: 1,
                phase: 2,
                slot: 2,
                frame,
                phase_ms: 234,
                text: "本机看到的消息".into(),
            });
        }
        finish(&mut run, &mut world, &mut meta);
        let sidecar = path.with_extension("cbchat");
        assert_eq!(sidecar.exists(), enabled);
        if enabled {
            assert!(verify_chat_file(&path).unwrap().contains("1 message"));
            fs::remove_file(sidecar).unwrap();
        }
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert!(verify(&mut bytes.as_slice(), 42).is_ok());
        bytes
    };
    assert_eq!(record(false), record(true));
}

#[test]
fn whole_match_chat_follows_the_visible_shop_and_stops_recording_at_results() {
    use crate::lobby_chat_ui::{match_round, ChatStage};
    let (mut run, mut world, mut meta) = start();
    let path = open(&mut run, &world, &meta, false, true);
    let mut seen = Vec::new();
    let mut last = None;
    loop {
        let input = run.clock.input_phase(&meta);
        let stage = ChatStage::in_match(meta.phase, run.transition_seconds(&meta).is_some());
        if input == InputPhase::Finished {
            assert_eq!(stage, ChatStage::Results);
            assert!(stage.recording_phase(false).is_none());
            assert!(run.recorded_chat().is_none());
            break;
        }
        if last != Some(input) {
            let round = match_round(&meta);
            let phase = stage.recording_phase(false).unwrap();
            let (frame, chat) = run.recorded_chat().unwrap();
            seen.push((round, phase, frame));
            chat.push(RecordedMessage {
                round, phase, slot: 1, frame, phase_ms: 0, text: "x".into(),
            });
            last = Some(input);
        }
        assert!(run.clock.next_seq < 15_000);
        step(&mut run, &mut world, &mut meta);
    }
    assert_eq!(seen.iter().map(|&(r, p, _)| (r, p)).collect::<Vec<_>>(),
               [(1, 0), (1, 0), (1, 1), (2, 0), (2, 0), (2, 1)]);
    assert!(seen.windows(2).all(|w| w[0].2 < w[1].2));
    assert!(verify_chat_file(&path).unwrap().contains("6 message"));
    let sidecar = path.with_extension("cbchat");
    let bytes = fs::read(&sidecar).unwrap();
    assert_eq!(&bytes[..8], b"CBCHAT02");
    // The test body is one byte. Decode each record independently of the writer.
    for (i, (round, phase, frame)) in seen.into_iter().enumerate() {
        let record = &bytes[16 + i * 26..];
        assert_eq!(&record[1..5], &round.to_be_bytes());
        assert_eq!(&record[5..7], &[phase, 1]);
        assert_eq!(&record[7..15], &frame.to_be_bytes());
    }
    assert!(verify(&mut fs::read(&path).unwrap().as_slice(), 42).is_ok());
    fs::remove_file(sidecar).unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn client_replay_recomputes_purchases_two_battles_and_rejects_corruption() {
    let (mut r, mut w, mut m) = start();
    let path = open(&mut r, &w, &m, false, false);
    assert!(r.recorded_chat().is_none());
    finish(&mut r, &mut w, &mut m);
    assert!(!path.with_extension("cbchat").exists());
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    let summary = verify(&mut bytes.as_slice(), 42).unwrap();
    assert!(verify_segment(&mut bytes.as_slice(), 42).is_err());
    assert!(summary.contains(&format!(
        "start=opening first_seq=0 frames={} handoffs=0",
        r.clock.next_seq
    )));
    assert!(verify(&mut bytes.as_slice(), 43).is_err());
    let mut input = &bytes[16..];
    let o = Opening::decode(&read_blob(&mut input).unwrap()).unwrap();
    assert_eq!(o.players, [1, 2, 3]);
    let start = bytes.len() - input.len();
    let mut bad = bytes.clone();
    bad[start + 1] ^= 1;
    assert!(verify(&mut bad.as_slice(), 42)
        .unwrap_err()
        .to_string()
        .contains("after seq 0"));
    let first = start + 9;
    assert_eq!(bytes[first], STEP);
    let mut after = &bytes[first + 1..];
    let _ = read_blob(&mut after).unwrap();
    let duplicate = [&bytes[..bytes.len() - after.len()], &bytes[first..]].concat();
    assert!(verify(&mut duplicate.as_slice(), 42)
        .unwrap_err()
        .to_string()
        .contains("OutOfOrder"));
    let mut bad = bytes.clone();
    bad[bytes.len() - 10] ^= 1;
    assert!(verify(&mut bad.as_slice(), 42)
        .unwrap_err()
        .to_string()
        .contains("state mismatch"));
    assert!(verify(&mut &bytes[..bytes.len() - 1], 42).is_err());
    let mut trailing = bytes;
    trailing.push(0);
    assert!(verify(&mut trailing.as_slice(), 42).is_err());
}

#[test]
fn replay_handoff_keeps_playback_order_even_when_round_and_seq_go_back() {
    let (mut r, mut w, mut m) = start();
    let path = open(&mut r, &w, &m, false, true);
    let mut battle = None;
    let tell = |r: &mut Running, round| {
        let (frame, chat) = r.recorded_chat().unwrap();
        chat.push(RecordedMessage {
            round,
            phase: 1,
            slot: 1,
            frame,
            phase_ms: 10,
            text: "private-test-text".into(),
        });
        frame
    };
    while r.clock.input_phase(&m) != InputPhase::Battle(2) {
        assert!(r.clock.next_seq < 10000);
        if r.clock.input_phase(&m) == InputPhase::Battle(1) && battle.is_none() {
            battle = Some(r.clock.capture(&w, &m));
        }
        step(&mut r, &mut w, &mut m);
    }
    let prior = tell(&mut r, 2);
    let restored = Timeline::restore(&battle.unwrap()).unwrap();
    r.record_handoff(&restored);
    r.clock = restored.clock();
    w = restored.world;
    m = restored.meta;
    assert!(r.clock.next_seq < prior);
    assert_eq!(tell(&mut r, 1), prior + 1);
    finish(&mut r, &mut w, &mut m);
    let bytes = fs::read(&path).unwrap();
    assert!(!bytes.windows(17).any(|b| b == b"private-test-text"));
    assert!(verify(&mut bytes.as_slice(), 42)
        .unwrap()
        .contains("handoffs=1"));
    assert!(verify_chat_file(&path).unwrap().contains("2 message"));
    fs::remove_file(path.with_extension("cbchat")).unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn missing_footer_reports_the_last_complete_frame_and_checked_state() {
    let (mut r, mut w, mut m) = start();
    let path = open(&mut r, &w, &m, false, false);
    for _ in 0..61 {
        step(&mut r, &mut w, &mut m);
    }
    drop(r); // No explicit leave. Even an exact record boundary is not a valid end.
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    for (len, last) in [(bytes.len(), 61), (bytes.len() - 1, 60)] {
        let err = verify(&mut &bytes[..len], 42).unwrap_err().to_string();
        assert!(err.contains(&format!("last_record_seq={last} checked_seq=60")), "{err}");
        assert!(verify_segment(&mut &bytes[..len], 42).is_err());
    }
}

#[test]
fn menu_segment_checks_last_state_does_not_publish_chat_or_claim_settlement() {
    let (mut run, mut world, mut meta) = start();
    let path = open(&mut run, &world, &meta, false, true);
    for _ in 0..13 {
        step(&mut run, &mut world, &mut meta);
    }
    let (frame, chat) = run.recorded_chat().unwrap();
    chat.push(RecordedMessage {
        round: 1, phase: 0, slot: 1, frame, phase_ms: 199, text: "not published".into(),
    });
    run.end_segment(SegmentEnd::Menu, &world, &meta);
    let bytes = fs::read(&path).unwrap();
    run.end_segment(SegmentEnd::Quit, &world, &meta);
    assert!(run.recording.is_none());
    assert!(!path.with_extension("cbchat").exists());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(path).unwrap();
    assert!(verify(&mut bytes.as_slice(), 42).unwrap_err().to_string().contains("incomplete match"));
    assert!(verify_segment(&mut bytes.as_slice(), 42).unwrap()
        .contains("frames=14 handoffs=0 last_seq=13 end=menu settled=false"));
    assert!(verify_segment(&mut bytes.as_slice(), 43).is_err());
    for n in 0..bytes.len() {
        assert!(verify_segment(&mut &bytes[..n], 42).is_err(), "accepted prefix of {n} bytes");
    }
    for offset in [17, 9, 1] {
        let mut corrupt = bytes.clone();
        corrupt[bytes.len() - offset] ^= if offset == 17 { LEFT ^ QUIT } else { 1 };
        assert!(verify_segment(&mut corrupt.as_slice(), 42).is_err());
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(verify_segment(&mut trailing.as_slice(), 42).is_err());
}

#[test]
fn window_close_checks_actual_post_handoff_state_and_playback_position() {
    let (mut run, mut world, mut meta) = start();
    let path = open(&mut run, &world, &meta, false, false);
    step(&mut run, &mut world, &mut meta);
    let earlier = Timeline::restore(&run.clock.capture(&world, &meta)).unwrap();
    for _ in 0..64 {
        step(&mut run, &mut world, &mut meta);
    }
    run.record_handoff(&earlier);
    run.clock = earlier.clock();
    run.end_segment(SegmentEnd::Quit, &earlier.world, &earlier.meta);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    assert!(verify(&mut bytes.as_slice(), 42).is_err());
    assert!(verify_segment(&mut bytes.as_slice(), 42).unwrap()
        .contains("frames=66 handoffs=1 last_seq=1 end=quit settled=false"));
}

#[test]
fn segment_at_opening_or_rejoin_needs_no_extra_local_step() {
    let (mut run, mut world, mut meta) = start();
    for returning in [false, true] {
        let path = open(&mut run, &world, &meta, returning, false);
        run.end_segment(SegmentEnd::Quit, &world, &meta);
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(path).unwrap();
        let summary = verify_segment(&mut bytes.as_slice(), 42).unwrap();
        assert!(summary.contains(if returning {
            "start=rejoin first_seq=1 frames=0"
        } else {
            "start=opening first_seq=0 frames=1"
        }));
        assert!(verify(&mut bytes.as_slice(), 42).is_err());
        step(&mut run, &mut world, &mut meta);
    }
}

#[test]
fn rejoin_starts_a_separate_segment_without_inventing_missing_frames() {
    let (mut r, mut w, mut m) = start();
    let prefix = open(&mut r, &w, &m, false, false);
    for _ in 0..60 {
        step(&mut r, &mut w, &mut m);
    }
    r.recording = None;
    for _ in 0..490 {
        step(&mut r, &mut w, &mut m);
    }
    let resumed = open(&mut r, &w, &m, true, true);
    assert_eq!(r.recorded_chat().unwrap().0, 0);
    finish(&mut r, &mut w, &mut m);
    assert_ne!(resumed, prefix);
    assert!(verify(&mut fs::read(&prefix).unwrap().as_slice(), 42).is_err());
    let mut bytes = fs::read(&resumed).unwrap();
    assert!(verify(&mut bytes.as_slice(), 42)
        .unwrap()
        .contains("start=rejoin first_seq=550"));
    assert!(!resumed.with_extension("cbchat").exists());
    let mut input = &bytes[16..];
    let _ = read_blob(&mut input).unwrap();
    let index = bytes.len() - input.len() + 1 + 4;
    bytes[index] ^= 1;
    assert!(verify(&mut bytes.as_slice(), 42).is_err());
    fs::remove_file(prefix).unwrap();
    fs::remove_file(resumed).unwrap();
}
