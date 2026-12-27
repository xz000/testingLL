//! Opt in through tools/steam-phase1.ps1 -UnifiedShop. No window or user saves.
use super::super::handoff::{self, Handoff, Side};
use super::*;
use net_steam::{
    session::{lobby_member_ids, lobby_owner, LobbyProgress, SteamSession},
    steamworks::{sys, LobbyId},
    SteamTransport,
};
use std::{
    env,
    fs::{self, File},
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_nanos(1_000_000_000 / 60);
mod absent;
mod lobby_events;
mod loss;
use loss::Wire;

fn signal(name: &str, value: impl ToString) {
    let path = format!("{name}.tmp");
    fs::write(&path, value.to_string()).unwrap();
    fs::rename(path, name).unwrap();
}

struct Run {
    start: Instant,
    limit: Duration,
    events: File,
    trace: File,
    // Identify the returning machine by SteamID, including a former host.
    returning: Option<(u64, Phase)>,
    transfers: Vec<(u64, TransferAt)>,
    absent: Option<absent::Scenario>,
    applied: u64,
}

#[derive(Clone, Copy)]
enum TransferAt {
    Cutoff(usize),
    ThirdShop,
}

impl Run {
    fn log(&mut self, name: &str, value: impl std::fmt::Display) {
        writeln!(
            self.events,
            r#"{{"us":{},"event":"{}","value":"{}"}}"#,
            self.start.elapsed().as_micros(),
            name,
            value
        )
        .unwrap();
    }
    fn pump(&self, transport: &SteamTransport) {
        assert!(self.start.elapsed() < self.limit, "node timeout");
        assert!(!Path::new("stop").exists(), "controller stopped");
        transport.run_callbacks();
        for msg in transport.drain_session_events() {
            if !msg.starts_with("sdk_send") || !msg.contains("result=Ok") {
                eprintln!("{}us {msg}", self.start.elapsed().as_micros());
            }
        }
        thread::sleep(Duration::from_millis(2));
    }

    // Store actual input bytes plus exact World + Meta bytes after each application.
    // The independent reader compares all three streams without simulating anything.
    fn record(&mut self, t: &Timeline, entries: &FrameData) {
        self.applied += 1;
        let point = t.save();
        let seq = point.next_seq - 1;
        let f = &mut self.trace;
        f.write_all(&seq.to_le_bytes()).unwrap();
        f.write_all(&point.battle_seq.to_le_bytes()).unwrap();
        f.write_all(&[entries.len() as u8]).unwrap();
        for (slot, bytes) in entries {
            f.write_all(&[*slot]).unwrap();
            f.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
            f.write_all(bytes).unwrap();
        }
        f.write_all(&(point.packed.len() as u32).to_le_bytes())
            .unwrap();
        f.write_all(&point.packed).unwrap();
        if matches!(seq, 0 | 299 | 300 | 479 | 480 | 599) {
            self.log("applied", seq);
            let p = &t.meta.profiles;
            self.log("gold", format!("{},{},{}", p[0].gold, p[1].gold, p[2].gold));
        }
    }
}

// Same read-only gate as the previous auth-gate-only runs. No SDK init override.
fn auth(run: &mut Run, transport: &SteamTransport) {
    let start = Instant::now();
    let mut prev = None;
    loop {
        run.pump(transport);
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "authentication timeout"
        );
        // SAFETY: the test owns an initialized Steam client on this thread.
        let state = unsafe {
            let api = sys::SteamAPI_SteamNetworkingSockets_SteamAPI_v012();
            assert!(!api.is_null());
            let mut detail: sys::SteamNetAuthenticationStatus_t = std::mem::zeroed();
            sys::SteamAPI_ISteamNetworkingSockets_GetAuthenticationStatus(api, &mut detail)
        };
        if prev != Some(state as i32) {
            run.log("auth", state as i32);
            prev = Some(state as i32);
        }
        if state == sys::ESteamNetworkingAvailability::k_ESteamNetworkingAvailability_Current {
            return;
        }
        let pause = Instant::now();
        while pause.elapsed() < Duration::from_millis(250) {
            run.pump(transport);
        }
    }
}

fn roster(t: &SteamTransport, lobby: u64, owner: u64, players: &[u64]) -> bool {
    let members = lobby_member_ids(t, lobby);
    lobby_owner(t, lobby) == owner
        && members.len() == players.len()
        && players.iter().all(|id| members.contains(id))
}

fn room(run: &mut Run, players: &[u64], me: u64, id: &str) -> (SteamTransport, u64) {
    let mut s = SteamSession::init(908660, 0).unwrap();
    assert_eq!(s.transport.app_id(), 908660);
    assert_eq!(s.transport.steam_id(), me);
    run.log("steam_id", s.transport.steam_id());
    auth(run, &s.transport);
    let host = players[0] == me;
    if host {
        s.start_host_create(players.len() as u32, 8000).unwrap();
    } else {
        while !Path::new("join").exists() {
            run.pump(&s.transport);
        }
        let lobby = fs::read_to_string("join").unwrap().trim().parse().unwrap();
        s.start_join_by_id(lobby, 8000, 1).unwrap();
    }
    let lobby = loop {
        run.pump(&s.transport);
        if let LobbyProgress::Done(result) = s.tick_lobby() {
            break result.unwrap();
        }
    };
    if host {
        // Do not advertise the experimental protocol as a retail match.
        assert!(s
            .transport
            .matchmaking()
            .set_lobby_data(lobby, net_steam::session::MATCH_KEY, id));
        signal("lobby", lobby.raw());
    }
    run.log("lobby", lobby.raw());
    while !roster(&s.transport, lobby.raw(), players[0], players)
        || s.transport
            .matchmaking()
            .lobby_data(lobby, net_steam::session::MATCH_KEY)
            .as_deref()
            != Some(id)
    {
        run.pump(&s.transport);
    }
    s.prepare_transport().unwrap();
    let transport = s.into_transport();
    run.log("verified_owner", players[0]);
    signal("ready", "ok");
    while !Path::new("go").exists() {
        run.pump(&transport);
    }
    run.log("go", 1);
    (transport, lobby.raw())
}

impl Side<Wire> {
    fn transfer(
        self,
        run: &mut Run,
        t: &Timeline,
        opening: &[u8],
        slot: u8,
        successor: u64,
        buf: &mut [u8],
    ) -> Self {
        let started = Instant::now();
        let record = Opening::decode(opening).unwrap();
        let lobby = record.lobby;
        let outgoing = matches!(self, Self::Host(_));
        let mut pending = Handoff::begin(self, t, opening, slot).unwrap();
        run.log("handoff_next_seq", t.next_seq);
        if outgoing {
            let owner = record.players[usize::from(slot)];
            assert!(roster(pending.transport(), lobby, owner, &record.players));
            assert!(pending.transport().set_lobby_owner(lobby, successor));
            run.log("owner_requested", successor);
        }
        loop {
            run.pump(pending.transport());
            assert!(
                started.elapsed() < Duration::from_secs(12),
                "handoff timeout"
            );
            if pending.poll_boundary(buf).unwrap()
                && lobby_owner(pending.transport(), lobby) == successor
            {
                break;
            }
        }
        let owner = lobby_owner(pending.transport(), lobby);
        let members = lobby_member_ids(pending.transport(), lobby);
        assert_eq!(owner, successor);
        let mut side = pending.finish(lobby, owner, &members).unwrap();
        run.log("verified_successor", owner);
        if let Self::Client(c) = &mut side {
            while !handoff::announced(c, &record.players, buf).unwrap() {
                run.pump(c.transport_ref());
                assert!(
                    started.elapsed() < Duration::from_secs(12),
                    "missing takeover"
                );
            }
            run.log("takeover_received", c.expect_seq());
        } else {
            run.log("takeover_emitted", t.next_seq);
        }
        side
    }

    fn open(&mut self, run: &mut Run, record: &Opening, me: u64, buf: &mut [u8]) -> Started {
        let mut countdown = HostCountdown::default();
        let rules = record.rules.to_meta_string();
        let mut next = Instant::now();
        loop {
            run.pump(self.transport());
            if Instant::now() < next {
                continue;
            }
            next += TICK;
            assert!(
                roster(self.transport(), record.lobby, record.players[0], &record.players),
                "roster changed"
            );
            match self {
                Self::Host(h) => {
                    h.poll_ready_room(buf, &rules);
                    if let Some((seq, frame)) = countdown.tick(h, record, true, false, crate::TICK)
                    {
                        return Started::apply(record.lobby, record.players[0], me, seq, &frame)
                            .unwrap();
                    }
                }
                Self::Client(c) => {
                    if let Some(started) =
                        Started::poll(c, record.lobby, record.players[0], me, buf).unwrap()
                    {
                        return started;
                    }
                    c.send_room_ready(true, Some(&rules)).unwrap();
                }
            }
        }
    }

    fn play(mut self, run: &mut Run, started: Started, buf: &mut [u8], limit: u64) -> Self {
        let mut t = started.timeline;
        let scheduled = t.meta.config.total_rounds;
        run.log("scheduled_rounds", scheduled);
        let mut checks = Checks::default();
        let opening = started.committed;
        let lobby = Opening::decode(&opening).unwrap().lobby;
        let me = started.players[usize::from(started.slot)];
        run.record(&t, &vec![(0, opening.clone())]);
        let mut next = Instant::now() + TICK;
        let mut last_sent = None;
        let mut online = true;
        let mut first_new = None;
        let mut transfers_done = 0;
        let mut steps = 0;
        let mut extra_frames = 0u64;
        let mut max_pending = 0;
        let mut resumed = false;
        let mut returned = [false; 2];
        while t.next_seq < limit && t.phase() != Phase::Finished {
            // The normal step consumes the clock tick. Only clients can use
            // the GUI's bounded extra steps, and only for queued real frames.
            let catch_up = self.catch_up_after_step(steps);
            if !catch_up {
                run.pump(self.transport());
                if Instant::now() < next {
                    continue;
                }
                next += TICK;
                steps = 0;
            }
            let seq = t.next_seq;
            if let Some(scenario) = run.absent {
                if !resumed && checks.settled == 1 && scenario.due(me, t.phase()) {
                    self = scenario.change(self, run, &mut t, &opening, buf);
                    checks.missed_cutoff = me == scenario.away;
                    resumed = true;
                    steps = 0;
                    next = Instant::now() + TICK;
                    continue;
                }
            }
            if let Self::Client(c) = &mut self {
                if checks.settled == 1 && run.returning == Some((me, t.phase())) {
                    // Real Leave/Resync traffic. Keep the process and Steam Lobby
                    // alive, and deliberately suspend only this player's inputs.
                    let after_cutoff = matches!(t.phase(), Phase::Transition { .. });
                    if after_cutoff {
                        assert_eq!(t.world.round_number, 2);
                        assert_eq!(t.meta.profiles[0].items, [Boots2]);
                        assert_eq!(t.meta.profiles[0].gold, 31);
                    } else {
                        assert_eq!(t.world.round_number, 1);
                        assert_eq!(t.meta.profiles[0].items, [Boots1]);
                    }
                    c.send_leave(me).unwrap();
                    run.log("leave_seq", seq);
                    let since = Instant::now();
                    while since.elapsed() < Duration::from_secs(2) {
                        run.pump(c.transport_ref());
                    }
                    assert_eq!(c.expect_seq(), seq);
                    let owner = lobby_owner(c.transport_ref(), lobby);
                    assert!(matches!(c.host_peer(), Peer::Steam { id, conn: None } if id == owner));
                    run.log("rejoin_owner", owner);
                    c.send_reconnect_req(me).unwrap();
                    run.log("reconnect_req", seq);
                    while !t.poll_rejoin(c, &opening, owner, buf).unwrap() {
                        assert!(
                            since.elapsed() < Duration::from_secs(12),
                            "missing valid recovery"
                        );
                        run.pump(c.transport_ref());
                        assert_eq!(lobby_owner(c.transport_ref(), lobby), owner);
                    }
                    run.log("resume_seq", t.next_seq);
                    run.log("resume_battle_seq", t.battle_seq);
                    // A separate restored state, never a fabricated input frame.
                    fs::write("recovered.bin", t.recovery_bytes(&opening)).unwrap();
                    assert!(t.next_seq - seq > 60);
                    assert_eq!(t.next_seq, c.expect_seq());
                    assert_eq!(t.world.round_number, 2);
                    assert_eq!(t.world.players[0].items, [Boots2]);
                    assert_eq!(t.meta.profiles[0].gold, 31);
                    if after_cutoff {
                        assert_eq!(t.phase(), Phase::Battle);
                        assert!(t.world.time() > crate::Fix64::ZERO);
                    } else {
                        assert!(matches!(t.phase(), Phase::Transition { .. }));
                        assert_eq!(t.world.time(), crate::Fix64::ZERO);
                        checks.missed_cutoff = true;
                    }
                    steps = 0;
                    next = Instant::now();
                    continue;
                }
            }
            // A slow receiver may poll the same seq many times. Never resubmit
            // the shopping burst or synthesize an authoritative tick.
            if last_sent != Some(seq) {
                last_sent = Some(seq);
                for action in samples(
                    started.slot,
                    &t,
                    run.returning.is_some() || !run.transfers.is_empty() || run.absent.is_some(),
                ) {
                    let bytes = action.encode();
                    if matches!(action, Action::Shop { .. }) {
                        run.log("submit_order", seq);
                    }
                    if matches!(&action, Action::Battle{round,..} if *round < t.meta.round) {
                        run.log("old_move", seq);
                    }
                    match &mut self {
                        Self::Host(h) => h.set_local_input(Some(bytes)),
                        Self::Client(c) => c.send_input(&bytes).unwrap(),
                    }
                }
            }
            let (entries, rejected) = match &mut self {
                Self::Host(h) => {
                    t.poll_host(h, &opening, buf).unwrap();
                    if let Some(scenario) = run.absent.filter(|_| resumed) {
                        scenario.observe_returns(h, run, seq, &mut returned);
                    }
                    if let Some((id, _)) = run.returning {
                        let present = h.online_ids(me).contains(&id);
                        if present != online {
                            run.log(
                                if present {
                                    "host_rejoined"
                                } else {
                                    "host_left"
                                },
                                seq,
                            );
                            online = present;
                        }
                    }
                    let (emitted, frame) = h.try_emit().unwrap();
                    assert_eq!(emitted, seq);
                    let rejected = t.apply_host_frame(h, seq, &frame).unwrap();
                    if t.phase() == Phase::Finished {
                        t.publish_result(h, &opening).unwrap();
                    }
                    (frame, rejected)
                }
                Self::Client(c) => {
                    assert_eq!(c.expect_seq(), seq);
                    let Some(frame) = c.step_frame(buf).unwrap() else {
                        steps = 0;
                        continue;
                    };
                    max_pending = max_pending.max(c.pending_len());
                    if first_new == Some(seq) {
                        run.log("pending_after_first_new", c.pending_len());
                    }
                    assert_eq!(c.expect_seq(), seq + 1);
                    let rejected = t.apply_frame(seq, &frame).unwrap();
                    (frame, rejected)
                }
            };
            steps += 1;
            extra_frames += u64::from(catch_up);
            run.record(&t, &entries);
            if !rejected.is_empty() {
                run.log("stale_offer", seq);
            }
            let settled_now = checks.settled != t.meta.round_placements.len();
            if settled_now {
                let p = &t.meta.profiles;
                run.log("terminal_seq", seq);
                run.log(
                    "scores",
                    format!("{},{},{}", p[0].score, p[1].score, p[2].score),
                );
                run.log(
                    "post_round_gold",
                    format!("{},{},{}", p[0].gold, p[1].gold, p[2].gold),
                );
            }
            if t.phase() == (Phase::Transition { left: 180 }) {
                run.log("shop_cutoff", seq);
                let p = &t.meta.profiles;
                run.log(
                    "after_shop_gold",
                    format!("{},{},{}", p[0].gold, p[1].gold, p[2].gold),
                );
            }
            checks.check(&t, seq, &entries, &rejected);
            if first_new == Some(seq) {
                run.log(
                    if matches!(self, Self::Host(_)) {
                        "new_host_frame"
                    } else {
                        "new_client_frame"
                    },
                    seq,
                );
                first_new = None;
            }
            if let Some(&(successor, at)) = run.transfers.get(transfers_done) {
                let transfer_now = match at {
                    TransferAt::Cutoff(round) => {
                        checks.settled + 1 == round && t.phase() == (Phase::Transition { left: 180 })
                    }
                    TransferAt::ThirdShop => settled_now && checks.settled == 2,
                };
                if transfer_now {
                    assert!(first_new.is_none());
                    first_new = Some(t.next_seq);
                    self = self.transfer(run, &t, &opening, started.slot, successor, buf);
                    transfers_done += 1;
                    steps = 0;
                    next = Instant::now() + TICK;
                }
            }
        }
        if limit == MATCH_LIMIT {
            checks.verify_result(&t, scheduled);
            run.log("draw", t.meta.top_score_tied());
            run.log("finished", t.next_seq);
        }
        run.trace.sync_all().unwrap();
        assert_eq!(transfers_done, run.transfers.len());
        if let Some(scenario) = run.absent {
            assert!(resumed);
            if me == scenario.successor {
                assert_eq!(returned, [true; 2]);
            }
        }
        assert!(first_new.is_none());
        run.log("catchup_frames", extra_frames);
        run.log("max_pending", max_pending);
        if let Self::Client(c) = &self {
            run.log("reqframe", c.frame_requests_sent());
        }
        run.log("complete", t.next_seq);
        run.log("applied_count", run.applied);
        signal("complete", "ok");
        // Observe delivery during the existing release window. Neither the
        // simulation nor the controller waits for a peer to acknowledge it.
        let mut observed = false;
        while !Path::new("release").exists() {
            run.pump(self.transport());
            if let Self::Host(h) = &mut self {
                h.poll(buf);
            }
            if t.phase() == Phase::Finished && !observed {
                let (event, snapshot) = match &mut self {
                    Self::Host(h) => ("terminal_published", h.current_snapshot().cloned()),
                    Self::Client(c) => {
                        assert!(!c.pump_frames(buf).unwrap(), "extra frame after finish");
                        ("terminal_received", c.cached_snapshot())
                    }
                };
                if let Some((bytes, seq)) = snapshot.filter(|(_, seq)| *seq == t.next_seq) {
                    run.log(event, seq);
                    fs::write("terminal.bin", bytes).unwrap();
                    observed = true;
                }
            }
        }
        run.log("release", 1);
        self
    }
}

#[test]
#[ignore = "explicit Steam run only, tools/steam-phase1.ps1 -UnifiedShop"]
fn steam_trio() {
    let id = env::var("LL_UNIFIED_RUN").expect("missing controller");
    assert!(
        id.starts_with("lockstep-") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    );
    let node = env::var("LL_NODE").unwrap();
    let index = ["A", "B", "C"].iter().position(|n| *n == node).unwrap();
    let mut players: Vec<u64> = env::var("LL_IDS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let scenario = env::var("LL_FAULT").unwrap();
    if scenario == "lobby-events" {
        return lobby_events::start(&id, &node, &players);
    }
    assert_eq!(players.len(), 3);
    let me = players[index];
    let absent = (scenario == "rejoin-after-loss").then(|| absent::Scenario {
        original: players[0],
        successor: players[1],
        away: players[2],
    });
    let loss = match scenario.as_str() {
        "loss-cutoff" => Some(loss::Fault::Cutoff),
        "loss-successor" => Some(loss::Fault::AfterTransfer),
        "loss-auto" => Some(loss::Fault::Automatic),
        "loss-settlement" => Some(loss::Fault::Settlement),
        "loss-final" => Some(loss::Fault::Final),
        _ => None,
    };
    // The cutoff can be lost by the original host or its successor.
    // The buyer is always physical C. Never rearrange the actual roster.
    let (departing, behind) = if loss == Some(loss::Fault::AfterTransfer) {
        (players[1], players[0])
    } else {
        (players[0], players[1])
    };
    let loss_roles = [departing, behind, players[2]];
    // Pick physical machines before sorting by SteamID. Slots stay fixed for the match.
    let (returning, transfers) = match scenario.as_str() {
        "none" | "rejoin-after-loss" | "loss-cutoff" | "loss-successor" | "loss-auto"
        | "loss-settlement" | "loss-final" => (None, vec![]),
        "leave-c-shop2" => (
            Some((players[2], Phase::Shopping { round: 2, left: 45 })),
            vec![],
        ),
        "leave-c-kickoff2" => (Some((players[2], Phase::Transition { left: 90 })), vec![]),
        "handoff-rejoin" => (
            Some((players[0], Phase::Transition { left: 90 })),
            vec![(players[1], TransferAt::Cutoff(2))],
        ),
        "handoff-shop2" => (None, vec![(players[1], TransferAt::Cutoff(2))]),
        "handoff-shop3" => (None, vec![(players[1], TransferAt::ThirdShop)]),
        "handoff-chain" => (None, vec![
            (players[1], TransferAt::Cutoff(2)),
            (players[2], TransferAt::ThirdShop),
            (players[0], TransferAt::Cutoff(3)),
        ]),
        _ => panic!("unexpected scenario"),
    };
    players[1..].sort_unstable();
    let limit = Duration::from_secs(env::var("LL_SECONDS").unwrap().parse().unwrap());
    let frames: u64 = env::var("LL_FRAME_LIMIT").unwrap().parse().unwrap();
    assert!(matches!(frames, BASELINE | MATCH_LIMIT));
    if let Some(change) = absent {
        assert_eq!(frames, MATCH_LIMIT);
        assert_eq!(players[1], change.away, "C must sell and return in slot 1");
        assert_eq!(env::var("LL_SCHEDULED_ROUNDS").as_deref(), Ok("2"));
    }
    assert!(frames == MATCH_LIMIT || (returning.is_none() && transfers.is_empty()));
    let mut run = Run {
        start: Instant::now(),
        limit,
        events: File::create_new("events.jsonl").unwrap(),
        trace: File::create_new("frames.bin").unwrap(),
        returning,
        transfers,
        absent,
        applied: 0,
    };
    run.log("run", &id);
    run.log("node", &node);
    run.log("pid", std::process::id());
    let (transport, lobby) = room(&mut run, &players, me, &id);
    let transport = Wire::new(
        transport,
        loss.filter(|_| me == departing).map(|fault| (behind, fault)),
    );
    let mut record = Opening {
        lobby,
        // The controller generates a fresh random suffix for every run.
        match_id: u64::from_str_radix(id.rsplit('-').next().unwrap(), 16).unwrap(),
        seed: crate::STEAM_SEED,
        players: players.clone(),
        rules: super::super::super::tests::config(),
    };
    if loss.is_none() && frames == MATCH_LIMIT {
        record.rules.total_rounds = env::var("LL_SCHEDULED_ROUNDS").unwrap().parse().unwrap();
        assert!(matches!(record.rules.total_rounds, 2 | 3));
    }
    if loss == Some(loss::Fault::Final) {
        record.rules.total_rounds = 1;
        if me == behind {
            let prefix = super::super::recovery::loss::terminal::prefix(record.match_id);
            assert!(transport.arm_lobby_packet(lobby, players[0], &prefix));
        }
    }
    assert!(record.valid());
    let slot = players.iter().position(|&p| p == me).unwrap() as u8;
    let mut side = if slot == 0 {
        let mut h = HostLockstep::new(transport, 3, true);
        h.set_local_identity(me);
        h.set_client_identities(&[Some(players[1]), Some(players[2])]);
        Side::Host(h)
    } else {
        Side::Client(ClientLockstep::new(
            transport,
            slot,
            Peer::Steam {
                id: players[0],
                conn: None,
            },
        ))
    };
    let mut buf = vec![0; 256 * 1024];
    let started = side.open(&mut run, &record, me, &mut buf);
    assert_eq!(started.players, players);
    assert_eq!(started.slot, slot);
    run.log("slot", slot);
    let side = if let Some(fault) = loss {
        assert_eq!(
            frames,
            if matches!(fault, loss::Fault::Settlement | loss::Fault::Final) {
                MATCH_LIMIT
            } else {
                BASELINE
            }
        );
        side.owner_loss(&mut run, started, &mut buf, loss_roles, fault)
    } else {
        side.play(&mut run, started, &mut buf, frames)
    };
    let count = match &side {
        Side::Host(h) => h.next_seq(),
        Side::Client(c) => c.expect_seq(),
    };
    if loss.is_none() || me != departing {
        side.transport()
            .matchmaking()
            .leave_lobby(LobbyId::from_raw(lobby));
    }
    drop(side);
    run.log("exit_ready", 1);
    let applied = run.applied;
    signal(
        "result.json",
        format!(
            r#"{{"run_id":"{id}","node":"{node}","slot":{slot},"frames":{applied},"next_seq":{count}}}"#
        ),
    );
}
