//! Zero-frame experiment. Second machine defers membership reads or stalls
//! once and samples on every pump. Optional third machine polls continuously.
use super::*;

const PROBE: &str = "cb_probe_stage";

pub(super) fn start(id: &str, node: &str, ids: &[u64]) {
    assert_eq!(env::var("LL_FRAME_LIMIT").unwrap(), "0");
    let nodes = match ids.len() {
        2 => "BC",
        3 => "ABC",
        _ => panic!("expected a pair or trio"),
    };
    let me = ids[nodes.find(node).unwrap()];
    let run = &mut Run {
        start: Instant::now(),
        limit: Duration::from_secs(env::var("LL_SECONDS").unwrap().parse().unwrap()),
        events: File::create_new("events.jsonl").unwrap(),
        trace: File::create_new("frames.bin").unwrap(),
        returning: None,
        transfers: vec![],
        absent: None,
        applied: 0,
    };
    run.log("run", id);
    run.log("node", node);
    run.log("pid", std::process::id());
    let (mut t, lobby) = room(run, ids, me, id);
    let (a, b) = (ids[0], ids[1]);
    let stall = me == b && env::var("LL_LOBBY_STALL").as_deref() == Ok("1");
    let lid = LobbyId::from_raw(lobby);
    let fixed = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    let mm = t.matchmaking();
    run.log("owner_source", "steam");
    t.clear_member_history();
    let read = |key: &str| mm.lobby_data(lid, key).unwrap_or_default();
    let observers_ready = |step: &str| {
        ids[1..]
            .iter()
            .all(|&p| t.lobby_member_data(lobby, p, PROBE).as_deref() == Some(step))
    };
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut dispatch = 0u64;
    let mut seen = 0;
    let mut pump = |run: &mut Run, t: &SteamTransport| {
        assert!(Instant::now() < deadline, "lobby observation timed out");
        dispatch += 1;
        run.pump(t);
        // Inspect the production callback history without draining the pair.
        let events = t.lobby_member_events();
        for e in events.iter().skip(seen) {
            let us = e.at.saturating_duration_since(run.start).as_micros();
            run.log("member_callback", format!("{}:{:?}:{us}", e.peer, e.change));
            run.log("callback_dispatch", dispatch);
        }
        seen = events.len();
    };
    // The member keys only coordinate the trial. No participating node has to
    // infer a departure from a callback to advance to the next observation.
    if me == a {
        assert!(mm.set_lobby_data(lid, "room_state", "waiting"));
        while !observers_ready("watching") {
            pump(run, &t);
        }
        for (key, value) in [
            ("match_id", id),
            ("cb_match_roster", fixed.as_str()),
            ("room_state", "playing"),
        ] {
            assert!(mm.set_lobby_data(lid, key, value));
        }
        run.log("published", "playing");
        while !observers_ready("armed") {
            pump(run, &t);
        }
    } else {
        while read("room_state") != "waiting" {
            pump(run, &t);
        }
        run.log("saw_waiting", 1);
        mm.set_lobby_member_data(lid, PROBE, "watching");
        while read("room_state") != "playing"
            || read("match_id") != id
            || read("cb_match_roster") != fixed
        {
            pump(run, &t);
        }
        run.log("saw_playing", 1);
    }
    assert!(roster(&t, lobby, a, ids));
    run.log("initial_owner", a);
    run.log("initial_members", &fixed);
    if me == a {
        run.log("leave_call", lobby);
        mm.leave_lobby(lid);
        let mut session = SteamSession::adopt(t);
        let away = Instant::now();
        while away.elapsed() < Duration::from_millis(120) {
            pump(run, &session.transport);
        }
        run.log("join_call", lobby);
        session.start_join_by_id(lobby, 8000, 1).unwrap();
        loop {
            pump(run, &session.transport);
            if let LobbyProgress::Done(res) = session.tick_lobby() {
                assert_eq!(res.unwrap(), lid);
                break;
            }
        }
        session.prepare_transport().unwrap();
        t = session.into_transport();
        run.log("joined_again", lobby);
        mm.set_lobby_member_data(lid, PROBE, "returned");
    } else {
        run.log(
            "observer",
            if stall {
                "stall"
            } else if me == b {
                "deferred"
            } else {
                "continuous"
            },
        );
        mm.set_lobby_member_data(lid, PROBE, "armed");
        if stall {
            // Deliberately suspend only this test loop. No OS or Steam settings change.
            run.log("stall_begin", 1800);
            thread::sleep(Duration::from_millis(1800));
            run.log("stall_end", 1);
        }
    }
    let mut last = a;
    let mut present = true;
    let mut reads = 0;
    let mut pumps = 0;
    let mut returned = false;
    let mut null_seen = false;
    let mut stable = None;
    let mut first_after_stall = stall;
    loop {
        pump(run, &t);
        let owner = lobby_owner(&t, lobby);
        if last != owner {
            run.log("steam_owner", owner);
            last = owner;
        }
        if !returned {
            match t.lobby_member_data(lobby, a, PROBE).as_deref() {
                None if !null_seen => {
                    run.log("member_data_null", a);
                    null_seen = true;
                }
                Some("returned") => {
                    run.log("return_marker", a);
                    run.log("reads_before_marker", reads);
                    run.log("pumps_before_marker", pumps);
                    returned = true;
                }
                _ => {}
            }
        }
        if !returned {
            pumps += 1;
            if me == b && !stall {
                continue;
            }
            reads += 1;
        }
        let members = lobby_member_ids(&t, lobby);
        if first_after_stall {
            run.log("first_after_stall_present", members.contains(&a));
            first_after_stall = false;
        }
        if members.contains(&a) != present {
            present = !present;
            run.log("creator_present", present);
        }
        if returned
            && ids[1..].contains(&owner)
            && members.len() == ids.len()
            && ids.iter().all(|p| members.contains(p))
            && read("room_state") == "playing"
            && read("cb_match_roster") == fixed
            && read("match_id") == id
            && read(net_steam::session::MATCH_KEY) == id
        {
            if stable.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(1) {
                if me != a {
                    run.log("recent_return", t.recent_lobby_return(lobby, a, Duration::from_secs(25)));
                }
                run.log("final_owner", owner);
                run.log("final_members", &fixed);
                run.log("verified_match", id);
                break;
            }
        } else {
            stable = None;
        }
    }
    signal("complete", "ok");
    while !Path::new("release").exists() {
        run.pump(&t);
    }
    run.log("release", 1);
    mm.leave_lobby(lid);
    drop(mm);
    drop(t);
    run.log("exit_ready", 1);
    signal(
        "result.json",
        format!(r#"{{"run_id":"{id}","node":"{node}","lobby":"{lobby}","frames":0}}"#),
    );
}
