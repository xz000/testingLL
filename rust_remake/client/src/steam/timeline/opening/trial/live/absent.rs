//! C leaves the actual lobby during shopping. A leaves after its final order.
//! B takes over alone, so neither returning player can rely on a Takeover packet.
use super::*;
use crate::steam::timeline::opening::recovery::{
    loss::{promote, LobbyView},
    Rejoining,
};

#[derive(Clone, Copy)]
pub(super) struct Scenario {
    pub original: u64,
    pub successor: u64,
    pub away: u64,
}

impl Scenario {
    pub fn due(self, me: u64, phase: Phase) -> bool {
        if me == self.away {
            phase
                == (Phase::Shopping {
                    round: 2,
                    left: 120,
                })
        } else {
            phase == (Phase::Transition { left: 180 })
        }
    }

    pub fn observe_returns(
        self,
        host: &HostLockstep<Wire>,
        run: &mut Run,
        seq: u64,
        returned: &mut [bool; 2],
    ) {
        if *returned == [true; 2] {
            return;
        }
        let online = host.online_ids(self.successor);
        for (i, (id, event)) in [(self.original, "a_rejoined"), (self.away, "c_rejoined")]
            .into_iter()
            .enumerate()
        {
            if !returned[i] && online.contains(&id) {
                returned[i] = true;
                run.log(event, seq);
            }
        }
    }

    pub fn change(
        self,
        side: Side<Wire>,
        run: &mut Run,
        t: &mut Timeline,
        opening: &[u8],
        buf: &mut [u8],
    ) -> Side<Wire> {
        let me = side.transport().steam_id();
        let lobby = Opening::decode(opening).unwrap().lobby;
        let since = Instant::now();
        if me == self.successor {
            let Side::Client(c) = side else {
                unreachable!()
            };
            loop {
                run.pump(c.transport_ref());
                assert!(
                    since.elapsed() < Duration::from_secs(12),
                    "sole owner timeout"
                );
                let members = lobby_member_ids(c.transport_ref(), lobby);
                let owner = lobby_owner(c.transport_ref(), lobby);
                if members == [me] && owner == me {
                    let view = LobbyView {
                        lobby,
                        owner,
                        members: &members,
                    };
                    let h = promote(c, t, opening, view, buf).unwrap();
                    assert_eq!(h.online_ids(me), [me]);
                    run.log("sole_owner", owner);
                    run.log("promoted_seq", h.next_seq());
                    return Side::Host(h);
                }
            }
        }
        let wire = match side {
            Side::Client(mut c) => {
                assert_eq!(me, self.away);
                c.send_leave(me).unwrap();
                c.into_transport()
            }
            Side::Host(h) => {
                assert_eq!(me, self.original);
                assert!(roster(h.transport_ref(), lobby, me, &[me, self.successor]));
                assert!(!h.online_ids(me).contains(&self.away));
                run.log("absent_before_departure", self.away);
                h.into_transport()
            }
        };
        let lobby_id = LobbyId::from_raw(lobby);
        wire.matchmaking().leave_lobby(lobby_id);
        run.log("leave_seq", t.next_seq);
        let mut session = SteamSession::adopt(wire.into_inner());
        // Keep the client and the verified local opening. No use of the
        // old inbox or the new lobby table's potentially compacted slots.
        let away = if me == self.away { 6 } else { 5 };
        while since.elapsed() < Duration::from_secs(away) {
            run.pump(&session.transport);
        }
        session.start_join_by_id(lobby, 8000, 1).unwrap();
        loop {
            run.pump(&session.transport);
            if let LobbyProgress::Done(result) = session.tick_lobby() {
                assert_eq!(result.unwrap(), lobby_id);
                break;
            }
        }
        session.prepare_transport().unwrap();
        let wire = Wire::new(session.into_transport(), None);
        assert_eq!(wire.steam_id(), me);
        assert_eq!(
            wire.matchmaking()
                .lobby_data(lobby_id, net_steam::session::MATCH_KEY),
            Some(env::var("LL_UNIFIED_RUN").unwrap()),
            "lobby already started another match"
        );
        run.log("rejoined_lobby", lobby);
        let members = lobby_member_ids(&wire, lobby);
        let owner = lobby_owner(&wire, lobby);
        assert_eq!(owner, self.successor);
        run.log("rejoin_owner", owner);
        let seq = t.next_seq;
        let view = LobbyView {
            lobby,
            owner,
            members: &members,
        };
        let mut wait = Rejoining::begin(wire, t, opening, view).unwrap();
        run.log("reconnect_req", seq);
        let client = loop {
            let wire = wait.transport().unwrap();
            run.pump(wire);
            assert!(since.elapsed() < Duration::from_secs(25), "rejoin timeout");
            let members = lobby_member_ids(wire, lobby);
            let view = LobbyView {
                lobby,
                owner: lobby_owner(wire, lobby),
                members: &members,
            };
            if let Some(c) = wait.poll(view, buf).unwrap() {
                break c;
            }
        };
        drop(wait);
        assert_eq!(client.expect_seq(), t.next_seq);
        assert_eq!(t.phase(), Phase::Battle);
        assert!(t.next_seq > t.battle_seq && t.next_seq > seq + 60);
        assert_eq!(t.world.players[0].items, [Boots2]);
        assert_eq!(t.meta.profiles[0].gold, 31);
        run.log("resume_seq", t.next_seq);
        run.log("resume_battle_seq", t.battle_seq);
        fs::write("recovered.bin", t.recovery_bytes(opening)).unwrap();
        Side::Client(client)
    }
}
