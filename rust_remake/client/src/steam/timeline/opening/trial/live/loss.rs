//! Controlled asymmetric loss. The outgoing host stays alive to flush logs. It leaves
//! the Steam lobby without a game handoff or Leave packet. Only Final
//! also publishes an end-of-match snapshot and a redundant final input.
use super::*;
use crate::steam::timeline::opening::recovery::loss::{
    promote, promote_with_terminal, terminal, LobbyView, Waiting,
};
use net::Packet;
use std::io;
use std::ops::Deref;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Fault {
    Cutoff,
    AfterTransfer,
    Automatic,
    Settlement,
    Final,
}

impl Fault {
    pub(super) fn tick(self) -> u64 {
        if matches!(self, Self::Settlement | Self::Final) {
            SETTLEMENT_TICK
        } else {
            299
        }
    }
}

pub(super) struct Wire {
    inner: SteamTransport,
    withhold: Option<(u64, Fault)>,
    blocked: bool,
    blocked_snapshot: bool,
}

impl Wire {
    pub(super) fn into_inner(self) -> SteamTransport {
        assert!(self.withhold.is_none());
        self.inner
    }

    pub(super) fn new(inner: SteamTransport, withhold: Option<(u64, Fault)>) -> Self {
        Self {
            inner,
            withhold,
            blocked: false,
            blocked_snapshot: false,
        }
    }
}

impl Deref for Wire {
    type Target = SteamTransport;
    fn deref(&self) -> &SteamTransport {
        &self.inner
    }
}

impl Transport for Wire {
    fn local(&self) -> Peer {
        self.inner.local()
    }
    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
        self.inner.recv_from(buf)
    }
    fn send_to(&mut self, bytes: &[u8], to: &Peer) -> io::Result<usize> {
        if let Some((_, fault)) = self
            .withhold
            .filter(|(peer, _)| matches!(to, Peer::Steam{id,..} if *peer==*id))
        {
            let dropped = match Packet::decode(bytes) {
                Some(Packet::Frame { seq, .. }) if seq == fault.tick() => &mut self.blocked,
                Some(Packet::Snapshot { seq, .. })
                    if fault == Fault::Final && seq == fault.tick() + 1 =>
                {
                    &mut self.blocked_snapshot
                }
                _ => return self.inner.send_to(bytes, to),
            };
            assert!(!*dropped, "unexpected second send of withheld packet");
            *dropped = true;
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "test withheld before SDK",
            ));
        }
        self.inner.send_to(bytes, to)
    }
}

impl Side<Wire> {
    pub(super) fn owner_loss(
        mut self,
        run: &mut Run,
        started: Started,
        buf: &mut [u8],
        [departing, behind, buyer]: [u64; 3],
        fault: Fault,
    ) -> Self {
        let automatic = fault == Fault::Automatic;
        let final_loss = fault == Fault::Final;
        let settlement = fault == Fault::Settlement || final_loss;
        let cut = fault.tick();
        let battle = if settlement { cut + 1 + 600 + 180 } else { 480 };
        let end = battle + 120;
        assert!(end <= MATCH_LIMIT);
        let opening = started.committed;
        let lobby = Opening::decode(&opening).unwrap().lobby;
        let me = self.transport().steam_id();
        let is_buyer = me == buyer;
        let slot = started.players.iter().position(|&p| p == buyer).unwrap();
        let host_slot = started.players.iter().position(|&p| p == behind).unwrap();
        let mut t = started.timeline;
        let mut moved = [false; 3];
        run.record(&t, &vec![(0, opening.clone())]);
        let mut next = Instant::now();
        let mut sent = false;
        let mut migrated = false;
        let mut retained = false;
        let mut moving_slot = slot;
        let mut saw_movement = false;
        while t.next_seq < end {
            run.pump(self.transport());
            let seq = t.next_seq;
            if !migrated && ((me == behind && seq == cut) || (is_buyer && seq == cut + 1)) {
                let owner = lobby_owner(self.transport(), lobby);
                let members = lobby_member_ids(self.transport(), lobby);
                if ![behind, buyer].contains(&owner)
                    || members.len() != 2
                    || ![behind, buyer].iter().all(|id| members.contains(id))
                {
                    continue;
                }
                run.log("verified_successor", owner);
                run.log("pre_migration", seq);
                retained = owner == buyer;
                assert!(automatic || !retained);
                let fork = cut + u64::from(retained);
                if retained {
                    moving_slot = started.players.iter().position(|&p| p == behind).unwrap();
                }
                let view = LobbyView {
                    lobby,
                    owner,
                    members: &members,
                };
                let Self::Client(c) = self else {
                    unreachable!()
                };
                if final_loss {
                    assert_eq!(me, behind);
                    assert!(c.cached_snapshot().is_none());
                    let notice = c
                        .transport_ref()
                        .take_lobby_packet()
                        .expect("no original host notice at election");
                    fs::write("terminal-notice.bin", &notice).unwrap();
                    run.log("notice_received", notice.len());
                    let (mut h, recovered) =
                        promote_with_terminal(c, &mut t, &opening, view, buf, Some(&notice))
                            .unwrap();
                    run.record(&t, &recovered.expect("expected one recovered input"));
                    assert_eq!(h.next_seq(), cut + 1);
                    assert!(h.try_emit().is_none());
                    run.log("takeover_emitted", h.next_seq());
                    record_result(run, &t, cut);
                    self = Self::Host(h);
                    break;
                }
                self = if me != owner {
                    let mut wait = Waiting::begin(c, &mut t, &opening, view).unwrap();
                    let (c, change) = loop {
                        let wire = wait.transport().unwrap();
                        run.pump(wire);
                        let owners = lobby_member_ids(wire, lobby);
                        let fresh = LobbyView {
                            lobby,
                            owner: lobby_owner(wire, lobby),
                            members: &owners,
                        };
                        if let Some(result) = wait.poll(fresh, buf).unwrap() {
                            break result;
                        }
                    };
                    drop(wait);
                    let rollback = !retained;
                    assert_eq!(
                        (change.fork, change.discarded, change.shop_changed),
                        (fork, u64::from(rollback), rollback && !settlement)
                    );
                    if settlement {
                        assert!(change.replaced_settlement);
                        run.log("replaced_settlement", change.replaced_settlement);
                    }
                    run.log("discarded", change.discarded);
                    run.log("shop_changed", change.shop_changed);
                    run.log("resume_seq", t.next_seq);
                    assert_eq!(t.next_seq, c.expect_seq());
                    Self::Client(c)
                } else {
                    let h = promote(c, &mut t, &opening, view, buf).unwrap();
                    assert_eq!(h.next_seq(), fork);
                    run.log("takeover_emitted", h.next_seq());
                    Self::Host(h)
                };
                if automatic || me != owner {
                    fs::write("recovered.bin", t.recovery_bytes(&opening)).unwrap();
                }
                if !settlement {
                    assert_eq!(t.meta.profiles[slot].gold, if retained { 55 } else { 60 });
                    assert_eq!(t.world.players[slot].items.contains(&Boots1), retained);
                    run.log("restored_gold", t.meta.profiles[slot].gold);
                }
                migrated = true;
                next = Instant::now();
                continue;
            }
            if Instant::now() < next {
                continue;
            }
            // Schedule exactly one real movement order per client. No
            // synthetic state, death or score is injected into the World.
            let mover = if t.world.players[2].alive { 2 } else { 1 };
            let needs_move = settlement && !migrated && t.phase() == Phase::Battle && !moved[mover];
            let entries = match &mut self {
                Self::Host(h) => {
                    t.poll_host(h, &opening, buf).unwrap();
                    // Only for fault placement. The old host must actually
                    // receive C's order before emitting the final shop tick.
                    if (needs_move || (!settlement && !migrated && seq == 299))
                        && h.present_clients_count() == 0
                    {
                        continue;
                    }
                    if settlement && !migrated && seq == cut {
                        // The lost frame must change the World, even though
                        // the winner and all three balances remain the same.
                        h.set_local_input(Some(run_out(1, 0)));
                    }
                    if settlement && migrated && seq == cut + 1 {
                        h.set_local_input(Some(
                            Action::Shop {
                                round: 2,
                                command: BuyItem(Boots1),
                            }
                            .encode(),
                        ));
                        run.log("submit_order", seq);
                    }
                    let (n, frame) = h.try_emit().unwrap();
                    assert_eq!(n, seq);
                    assert!(t.apply_host_frame(h, seq, &frame).unwrap().is_empty());
                    frame
                }
                Self::Client(c) => {
                    if needs_move && usize::from(started.slot) == mover && !sent {
                        c.send_input(&run_out(1, mover)).unwrap();
                        run.log("move_out", seq);
                        sent = true;
                    }
                    if !settlement && !sent && is_buyer && seq == 299 && !migrated {
                        c.send_input(
                            &Action::Shop {
                                round: 1,
                                command: BuyItem(Boots1),
                            }
                            .encode(),
                        )
                        .unwrap();
                        sent = true;
                        run.log("submit_order", seq);
                    }
                    if (battle + 20..battle + 60).contains(&seq) && migrated && !sent {
                        c.send_input(
                            &Action::Battle {
                                round: if settlement { 2 } else { 1 },
                                input: crate::PlayerInput {
                                    set_target: Some(crate::Vec2::ZERO),
                                    ..Default::default()
                                },
                            }
                            .encode(),
                        )
                        .unwrap();
                        sent = true;
                    }
                    let Some(frame) = c.step_frame(buf).unwrap() else {
                        continue;
                    };
                    assert!(t.apply_frame(seq, &frame).unwrap().is_empty());
                    sent = false;
                    frame
                }
            };
            next += TICK;
            run.record(&t, &entries);
            if fault == Fault::AfterTransfer {
                if seq == 119 {
                    self = self.transfer(run, &t, &opening, started.slot, departing, buf);
                    next = Instant::now() + TICK;
                } else if seq == 120 {
                    let hosting = matches!(self, Self::Host(_));
                    assert_eq!(hosting, me == departing);
                    run.log(if hosting { "new_host_frame" } else { "new_client_frame" }, seq);
                }
            }
            if needs_move {
                assert_eq!(entries[mover].1, run_out(1, mover));
                moved[mover] = true;
            }
            if settlement && seq == cut {
                if final_loss {
                    record_result(run, &t, seq);
                    match &mut self {
                        Self::Host(h) => {
                            t.publish_result(h, &opening).unwrap();
                            assert!(h.transport_ref().blocked_snapshot);
                            run.log("withheld_snapshot_before_sdk", t.next_seq);
                            let notice = terminal::encode(&t, &opening, &entries).unwrap();
                            fs::write("terminal-notice.bin", &notice).unwrap();
                            assert!(net_steam::session::send_lobby_chat(
                                h.transport_ref(),
                                lobby,
                                &notice
                            ));
                            run.log("notice_sent", notice.len());
                        }
                        Self::Client(_) => {
                            assert!(is_buyer);
                            break;
                        }
                    }
                } else {
                    assert_eq!(
                        t.phase(),
                        Phase::Shopping {
                            round: 2,
                            left: 600
                        }
                    );
                    assert_eq!(t.meta.round_placements.len(), 1);
                    assert_eq!(t.meta.round_placements[0][0], 0);
                    assert_eq!(t.meta.profiles[0].score, 1);
                    assert!(t.meta.profiles.iter().all(|p| p.gold == 70));
                    if migrated && is_buyer {
                        run.log("resettled", seq);
                    } else {
                        run.log("terminal_seq", seq);
                        run.log("winner", 0);
                        run.log("post_round_gold", "70,70,70");
                    }
                }
            }
            if seq == cut && !migrated {
                if !settlement {
                    assert_eq!(t.world.players[slot].items, [Boots1]);
                    assert_eq!(t.meta.profiles[slot].gold, 60 - Boots1.def().cost);
                    run.log("purchase_gold", t.meta.profiles[slot].gold);
                }
                if let Self::Host(h) = &self {
                    let w = h.transport_ref();
                    assert!(w.blocked);
                    run.log("withheld_before_sdk", cut);
                    // Pin the peer missing the last frame as the next owner.
                    // No gameplay state or transfer boundary is shared here.
                    if !automatic {
                        assert!(w.set_lobby_owner(lobby, behind));
                        run.log("owner_requested", behind);
                        while lobby_owner(w, lobby) != behind {
                            run.pump(w);
                        }
                    }
                    w.matchmaking().leave_lobby(LobbyId::from_raw(lobby));
                    run.log("left_without_handoff", t.next_seq);
                    break;
                }
            }
            if migrated && seq >= battle {
                saw_movement |= matches!(Action::decode(&entries[moving_slot].1),
                    Some(Action::Battle{input,..}) if input.set_target==Some(crate::Vec2::ZERO));
            }
        }
        if migrated {
            assert_eq!(t.next_seq, end);
            assert!(saw_movement);
            if settlement {
                assert_eq!(t.meta.round, 2);
                assert_eq!(t.meta.round_placements.len(), 1);
                assert_eq!(t.meta.profiles[0].score, 1);
                assert_eq!(t.meta.profiles[host_slot].gold, 65);
                assert_eq!(t.world.players[host_slot].items, [Boots1]);
                run.log("final_gold", t.meta.profiles[host_slot].gold);
            } else {
                assert_eq!(t.meta.profiles[slot].gold, if retained { 55 } else { 60 });
                assert_eq!(t.world.players[slot].items.contains(&Boots1), retained);
                run.log("final_gold", t.meta.profiles[slot].gold);
            }
        }
        run.trace.sync_all().unwrap();
        run.log("complete", t.next_seq);
        run.log("applied_count", run.applied);
        signal("complete", "ok");
        let mut captured = false;
        while !Path::new("release").exists() {
            run.pump(self.transport());
            if final_loss && !captured {
                let snapshot = match &mut self {
                    Self::Host(h) => h.current_snapshot().cloned(),
                    Self::Client(c) => {
                        assert!(!c.pump_frames(buf).unwrap());
                        c.cached_snapshot()
                    }
                };
                if let Some((data, n)) = snapshot {
                    assert_eq!(n, t.next_seq);
                    assert_eq!(data, t.recovery_bytes(&opening));
                    fs::write("terminal.bin", data).unwrap();
                    run.log("terminal_verified", n);
                    captured = true;
                }
            }
            if migrated {
                if let Self::Host(h) = &mut self {
                    h.poll(buf);
                }
            }
        }
        run.log("release", 1);
        self
    }
}

fn record_result(run: &mut Run, t: &Timeline, seq: u64) {
    assert_eq!(t.phase(), Phase::Finished);
    assert_eq!(t.meta.round_placements.len(), 1);
    assert_eq!(t.meta.round_placements[0][0], 0);
    assert_eq!(t.meta.profiles[0].score, 1);
    assert!(t.meta.profiles.iter().all(|p| p.gold == 70));
    run.log("terminal_seq", seq);
    run.log("winner", 0);
    run.log("post_round_gold", "70,70,70");
}
