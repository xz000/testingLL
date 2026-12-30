//! Source-aware offline regression tests for every Lockstep receive facade.
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Default)]
struct Wire {
    incoming: Rc<RefCell<VecDeque<(Peer, Vec<u8>)>>>,
    sent: Rc<RefCell<Vec<(Peer, Packet)>>>,
}
impl Wire {
    fn put(&self, from: Peer, packet: Packet) {
        self.incoming.borrow_mut().push_back((from, packet.encode()));
    }
}
impl Transport for Wire {
    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
        Ok(self.incoming.borrow_mut().pop_front().map(|(from, data)| {
            assert!(data.len() <= buf.len());
            buf[..data.len()].copy_from_slice(&data);
            (data.len(), from)
        }))
    }
    fn send_to(&mut self, bytes: &[u8], to: &Peer) -> io::Result<usize> {
        self.sent.borrow_mut().push((*to, Packet::decode(bytes).unwrap()));
        Ok(bytes.len())
    }
    fn local(&self) -> Peer { peer(300) }
}
fn peer(id: u64) -> Peer { Peer::Steam { id, conn: None } }
fn frame(seq: u64, value: u8) -> Packet {
    Packet::Frame { seq, entries: vec![(0, vec![value])] }
}
fn snapshot(seq: u64, index: u8) -> Packet {
    Packet::Snapshot { seq, your_index: index, world_bytes: vec![seq as u8] }
}
fn cfg(value: u8) -> Packet {
    round_cfg(0, value)
}
fn round_cfg(round: u32, value: u8) -> Packet {
    Packet::PlayerCfgAll { round, entries: vec![(0, vec![value])], participants: vec![0, 1] }
}
fn client() -> (Wire, ClientLockstep<Wire>) {
    let wire = Wire::default();
    let cli = ClientLockstep::new(wire.clone(), 1, peer(100));
    (wire, cli)
}

#[test]
fn return_barrier_only_accepts_this_attempt_and_its_following_frames() {
    let (wire, mut c) = client();
    let mut buf = [0; 4096];
    let reply = |request_id, your_index| Packet::ReturnState {
        request_id, seq: 81, your_index, world_bytes: vec![42],
    };
    c.begin_return(1, 300, 78, 5).unwrap();
    c.begin_return(1, 300, 78, 6).unwrap();
    wire.put(peer(100), reply(5, 1));
    wire.put(peer(200), reply(6, 1));
    wire.put(peer(100), reply(6, 2));
    wire.put(peer(100), snapshot(81, 1));
    wire.put(peer(100), Packet::Resync { seq: 81 });
    for i in 0..500 { wire.put(peer(100), frame(i, 99)); }
    assert_eq!(c.recv_return_with(&mut buf, |_, _| Some(())).unwrap(), None);
    assert_eq!(c.expect_seq(), 0);
    wire.put(peer(100), reply(6, 1));
    wire.put(peer(100), frame(81, 12));
    let got = c.recv_return_with(&mut buf, |data, seq| (data == [42]).then_some(seq)).unwrap();
    assert_eq!(got, Some(81));
    wire.put(peer(100), reply(6, 1));
    assert_eq!(c.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![12])]));
    assert_eq!(c.expect_seq(), 82);
    assert!(c.repeat_return().is_err());
    assert_eq!(c.recv_return_with(&mut buf, |_, _| Some(())).unwrap(), None);
}

#[test]
fn return_request_checks_match_and_sender_before_reviving_slot() {
    let wire = Wire::default();
    let mut h = HostLockstep::new(wire.clone(), 2, true);
    h.set_client_identities(&[Some(100)]);
    h.next_seq = 20;
    h.mark_dropped(1);
    let mut buf = [0; 4096];
    let req = |match_id| Packet::ReturnRequest { identity: 100, match_id, request_id: 7 };
    wire.put(peer(100), req(1));
    wire.put(peer(200), req(2));
    h.poll_with_match_snapshot(&mut buf, 2, || panic!("unverified request"));
    assert_eq!(h.online_ids(300), [300]);
    assert!(wire.sent.borrow().is_empty());
    wire.put(peer(100), req(2));
    h.poll_with_match_snapshot(&mut buf, 2, || vec![43]);
    assert_eq!(h.online_ids(300), [300, 100]);
    assert_eq!(wire.sent.borrow()[0], (peer(100), Packet::ReturnState {
        request_id: 7, your_index: 1, seq: 20, world_bytes: vec![43],
    }));
}

#[test]
fn return_messages_reject_truncation_trailing_bytes_and_empty_tokens() {
    for pkt in [
        Packet::ReturnRequest { identity: 300, match_id: 90, request_id: 2 },
        Packet::ReturnState { request_id: 2, seq: 1, your_index: 0, world_bytes: vec![9, 8] },
    ] {
        let mut data = pkt.encode();
        for n in 0..data.len() { assert!(Packet::decode(&data[..n]).is_none()); }
        data.push(1);
        assert!(Packet::decode(&data).is_none());
        data.pop();
        data[1..9].fill(0);
        assert!(Packet::decode(&data).is_none());
    }
}

#[test]
fn waiting_room_only_resumes_for_host_and_preserves_opening() {
    let (wire, mut c) = client();
    let mut buf = [0; 4096];
    let roster = || Packet::RosterReady { entries: vec![(0, true)], manual_ms: 3 };
    for pkt in [roster(), Packet::StartConfig { seq: 0 }, frame(0, 7)] {
        wire.put(peer(200), pkt);
    }
    assert!(!c.poll_room_activity(&mut buf).unwrap());
    wire.put(peer(100), roster());
    assert!(c.poll_room_activity(&mut buf).unwrap());
    assert_eq!(c.recv_room_inbox(&mut buf).unwrap(), (false, Some((vec![(0, true)], 3))));
    assert!(!c.poll_room_activity(&mut buf).unwrap());
    wire.put(peer(100), Packet::StartConfig { seq: 0 });
    assert!(c.poll_room_activity(&mut buf).unwrap());
    assert_eq!(c.recv_room_inbox(&mut buf).unwrap(), (true, None));
    assert_eq!(c.recv_room_inbox(&mut buf).unwrap(), (false, None));
    c.retarget_host(peer(200));
    wire.put(peer(100), roster());
    assert!(!c.poll_room_activity(&mut buf).unwrap());
    wire.put(peer(200), frame(0, 9));
    assert!(c.poll_room_activity(&mut buf).unwrap());
    assert_eq!(c.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![9])]));
    assert!(!c.poll_room_activity(&mut buf).unwrap());
}

#[test]
fn rejoin_replaces_incomplete_prefix_and_preserves_post_barrier_frame() {
    let (wire, mut c) = client();
    let mut buf = [0; 4096];
    wire.put(peer(100), frame(0, 5));
    c.pump_frames(&mut buf).unwrap();
    c.retarget_host(peer(200));
    wire.put(peer(100), frame(0, 6));
    wire.put(peer(200), frame(2, 8));
    wire.put(peer(200), frame(0, 7));
    wire.put(peer(200), frame(0, 7));
    wire.put(peer(200), snapshot(3, 1));
    assert!(c.recv_rejoined_with::<()>(&mut buf, |_, _, _, _| panic!("early commit")).unwrap().is_none());
    assert_eq!(c.pending_len(), 2);
    assert_eq!(c.expect_seq(), 0);
    wire.put(peer(200), Packet::Resync { seq: 3 });
    wire.put(peer(200), frame(1, 9));
    wire.put(peer(200), frame(3, 10));
    let seen = c.recv_rejoined_with(&mut buf, |_, seq, index, uplink| Some((seq,index,uplink))).unwrap();
    assert_eq!(seen, Some((3,1,1)));
    assert_eq!(c.pending_len(), 1);
    assert_eq!(c.expect_seq(), 3);
    assert_eq!(c.step_frame(&mut buf).unwrap().unwrap()[0].1, [10]);
}

#[test]
fn round_config_rejects_previous_round_and_retains_future_broadcast() {
    let (wire, mut client) = client();
    let mut buf = [0; 4096];
    client.set_config_round(1);
    wire.put(peer(100), round_cfg(1, 11));
    assert_eq!(client.recv_cfg_all(&mut buf).unwrap().unwrap().0, [(0, vec![11])]);
    wire.put(peer(100), frame(0, 1));
    assert!(client.step_frame(&mut buf).unwrap().is_some());

    client.set_config_round(2);
    wire.put(peer(100), round_cfg(1, 11));
    wire.put(peer(100), cfg(99)); // Legacy unscoped config.
    wire.put(peer(100), round_cfg(3, 33));
    assert!(client.recv_cfg_all(&mut buf).unwrap().is_none());
    wire.put(peer(100), round_cfg(2, 22));
    wire.put(peer(200), round_cfg(2, 99));
    assert_eq!(client.recv_cfg_all(&mut buf).unwrap().unwrap().0, [(0, vec![22])]);
    client.set_config_round(3);
    assert_eq!(client.recv_cfg_all(&mut buf).unwrap().unwrap().0, [(0, vec![33])]);
}

#[test]
fn host_ignores_previous_round_upload_in_same_slot() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    let mut buf = [0; 4096];
    for round in [1, 2] {
        host.set_config_round(round);
        host.set_local_cfg(vec![round as u8]);
        wire.put(peer(100), Packet::PlayerCfg { index: 1, round: round - 1, bytes: vec![9] });
        host.poll_cfg(&mut buf);
        assert!(!host.all_cfgs());
        assert!(host.drain_new_cfgs().is_empty());
        wire.put(peer(100), Packet::PlayerCfg { index: 1, round, bytes: vec![7] });
        host.poll_cfg(&mut buf);
        assert_eq!(host.collect_cfgs().unwrap(), [(0, vec![round as u8]), (1, vec![7])]);
    }
}

#[test]
fn retarget_retires_cached_config_from_previous_host() {
    let (wire, mut client) = client();
    let mut buf = [0; 4096];
    client.set_config_round(2);
    wire.put(peer(100), round_cfg(2, 99));
    client.pump_frames(&mut buf).unwrap();
    client.retarget_host(peer(200));
    wire.put(peer(100), round_cfg(2, 99));
    wire.put(peer(200), round_cfg(1, 11));
    assert!(client.recv_cfg_all(&mut buf).unwrap().is_none());
    wire.put(peer(200), round_cfg(2, 22));
    assert_eq!(client.recv_cfg_all(&mut buf).unwrap().unwrap().0, [(0, vec![22])]);
}

#[test]
fn offline_purchase_survives_cutoff_without_overwriting_next_round_gold() {
    use game_core::{item::ItemId, meta::{MatchConfig, MatchState}, progress::PlayerConfig};

    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    host.set_config_round(1);
    let mut meta = MatchState::new(MatchConfig::default(), &[0, 1], game_core::MAX_SKILL_SLOTS);
    meta.begin_first_round_config();
    let mut buyer = meta.profiles[1].clone();
    assert!(buyer.buy_item(ItemId::Boots1));
    wire.put(peer(100), Packet::PlayerCfg {
        index: 1, round: 1, bytes: PlayerConfig::from_profile(&buyer).encode(),
    });
    host.poll(&mut [0; 4096]);
    assert!(host.auto_drop_silent(0.0, 3.0).is_empty());
    assert_eq!(host.auto_drop_silent(3.0, 3.0), [1]);
    meta.finish_first_round_config();
    host.set_local_cfg(PlayerConfig::from_profile(&meta.profiles[0]).encode());
    let first = host.collect_cfgs().unwrap();
    PlayerConfig::decode(&first[1].1).unwrap().apply_to(&mut meta.profiles[1]);
    assert_eq!(meta.profiles[1].items, [ItemId::Boots1]);
    let paid = meta.profiles[1].gold;
    host.reset_cfgs();
    meta.finish_round(vec![0, 1]);
    let awarded = meta.profiles[1].gold;
    assert!(awarded > paid);

    // The GUI fills missing entries from the settled profile at the next cutoff.
    host.set_config_round(2);
    assert!(meta.tick_learning(meta.learn_remaining));
    host.set_local_cfg(PlayerConfig::from_profile(&meta.profiles[0]).encode());
    let second = host.collect_cfgs().unwrap();
    let config = second.iter().find(|(slot, _)| *slot == 1)
        .map(|(_, bytes)| PlayerConfig::decode(bytes).unwrap())
        .unwrap_or_else(|| PlayerConfig::from_profile(&meta.profiles[1]));
    config.apply_to(&mut meta.profiles[1]);
    assert_eq!(meta.profiles[1].gold, awarded);
    assert_eq!(meta.profiles[1].items, [ItemId::Boots1]);
}

#[test]
fn steam_silence_expires_even_with_a_buffered_shop_heartbeat() {
    for hz in [15, 30, 60, 120, 144, 165, 240, 360] {
        let wire = Wire::default();
        let mut host = HostLockstep::new(wire.clone(), 2, true);
        host.set_client_identities(&[Some(100)]);
        let mut buf = [0; 4096];
        wire.put(peer(100), Packet::RoomState {
            index: 1, ready: true, build_done: false, input_bytes: default_input_bytes(),
        });
        for update in 0..3 * hz {
            host.poll(&mut buf);
            assert!(host.auto_drop_silent(update as f64 / hz as f64, 3.0).is_empty());
        }
        assert_eq!(host.next_seq(), 0);
        assert_eq!(host.auto_drop_silent(3.0, 3.0), [1], "{hz} updates/s");
        assert!(host.auto_drop_silent(3.0, 3.0).is_empty());
        assert_eq!(host.online_ids(400), [400]);
        wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
        host.poll(&mut buf);
        assert!(host.auto_drop_silent(20.0, 3.0).is_empty());
        assert_eq!(host.online_ids(400), [400, 100]);
        assert_eq!(host.auto_drop_silent(23.0, 3.0), [1]);
    }
}

#[test]
fn steam_silence_uses_authenticated_activity_before_checking_the_deadline() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 3, true);
    host.set_client_identities(&[Some(100), Some(200)]);
    let mut buf = [0; 4096];
    assert!(host.request_pause(400));
    assert!(host.auto_drop_silent(10.0, 3.0).is_empty());
    for index in [1, 2] {
        wire.put(peer(100), Packet::RoomState {
            index, ready: true, build_done: false, input_bytes: default_input_bytes(),
        });
    }
    host.poll(&mut buf);
    assert_eq!(host.auto_drop_silent(13.0, 3.0), [2]);
    assert_eq!(host.online_ids(400), [400, 100]);
    host.set_client_identities(&[Some(300), Some(200)]);
    assert!(host.auto_drop_silent(17.0, 3.0).is_empty());
    wire.put(peer(100), Packet::Input { index: 1, bytes: default_input_bytes() });
    host.poll(&mut buf);
    assert_eq!(host.auto_drop_silent(20.0, 3.0), [1]);
}

#[test]
fn steam_silence_restarts_after_handover_and_shop_commit() {
    let mut host = HostLockstep::new(Wire::default(), 3, true);
    assert!(host.set_participants(&[false, true]));
    assert!(host.auto_drop_silent(1.0, 3.0).is_empty());
    host.request_handover_pause();
    assert!(host.auto_drop_silent(30.0, 3.0).is_empty());
    assert!(host.request_resume());
    for _ in 0..RESUME_COUNTDOWN_TICKS {
        host.tick_pause();
    }
    assert!(host.auto_drop_silent(33.0, 3.0).is_empty());
    host.begin_shop_transition();
    assert!(host.auto_drop_silent(60.0, 3.0).is_empty());
    host.commit_combat_snapshot(vec![1]);
    assert!(host.auto_drop_silent(61.0, 3.0).is_empty());
    assert_eq!(host.auto_drop_silent(64.0, 3.0), [2]);
}

#[test]
fn unified_shop_burst_is_bounded_and_retains_earliest_orders_in_sequence() {
    use game_core::{shop::ShopCommand, skill::SkillId};
    let mut input = InputBuffer::default();
    let phase = Some(InputPhase::Shop(2));
    let order = |index| Action::Shop {
        round: 2,
        command: ShopCommand::Upgrade { skill: SkillId::S008, from_level: index as u32 },
    }.encode();
    for i in 1..=InputBuffer::ACTION_LIMIT + 1 {
        input.submit(phase, order(i));
        input.submit(phase, default_input_bytes());
    }
    assert!(input.overflow_reported);
    for i in 1..=InputBuffer::ACTION_LIMIT {
        assert_eq!(input.take_slot(phase), order(i));
    }
    assert_eq!(input.take_slot(phase), default_input_bytes());
    input.submit(phase, order(1));
    assert_eq!(input.take_slot(phase), order(1));
    assert!(!input.overflow_reported);
}

#[test]
fn unified_rebind_removes_queued_purchase_and_rejects_old_endpoint() {
    use game_core::{item::ItemId, shop::ShopCommand};
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    host.set_unified_input_phase(InputPhase::Shop(2));
    let buy = |item| Packet::Input {
        index: 1,
        bytes: Action::Shop { round: 2, command: ShopCommand::BuyItem(item) }.encode(),
    };
    wire.put(peer(100), buy(ItemId::Boots1));
    host.poll(&mut [0; 4096]);
    assert!(host.client_inputs[0].has_pending());
    host.set_client_identities(&[Some(200)]);
    wire.put(peer(100), buy(ItemId::Boots1));
    wire.put(peer(200), buy(ItemId::FireMask));
    host.poll(&mut [0; 4096]);
    let Packet::Input { bytes, .. } = buy(ItemId::FireMask) else { unreachable!() };
    assert_eq!(host.try_emit().unwrap().1[1], (1, bytes));
    assert_eq!(host.try_emit().unwrap().1[1], (1, default_input_bytes()));
}

#[test]
fn ordered_rejoin_retries_preserve_the_first_new_stop_exactly_once() {
    use game_core::{netcode::encode_player_input, world::PlayerInput};

    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    let mut buf = [0; 4096];
    let stop = encode_player_input(&PlayerInput { stop_move: true, ..Default::default() });
    // The reliable outbox queues handshake retries ahead of resumed gameplay.
    for _ in 0..2 {
        wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    }
    wire.put(peer(100), Packet::RoomState {
        index: 1, ready: true, build_done: false, input_bytes: stop.clone(),
    });
    host.poll(&mut buf);
    assert_eq!(host.try_emit().unwrap().1[1], (1, stop));
    assert_eq!(host.try_emit().unwrap().1[1], (1, default_input_bytes()));
}

#[test]
fn unified_silent_peer_first_purchase_is_applied_once_without_rejoining() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 3, true);
    host.set_client_identities(&[Some(100), Some(200)]);
    host.set_unified_input_phase(InputPhase::Shop(1));
    let mut buf = [0; 4096];
    let idle = |index| Packet::Input { index, bytes: Action::Idle.encode() };
    wire.put(peer(100), idle(1));
    wire.put(peer(200), idle(2));
    host.poll(&mut buf);
    assert!(host.auto_drop_silent(0., 3.).is_empty());
    wire.put(peer(200), idle(2));
    host.poll(&mut buf);
    assert_eq!(host.auto_drop_silent(3., 3.), [1]);
    assert_eq!(host.online_ids(300), [300, 200]);
    host.take_online_dirty();
    let order = Action::Shop {
        round: 1,
        command: game_core::shop::ShopCommand::Learn(game_core::skill::SkillId::S008),
    };
    wire.put(peer(100), Packet::Input { index: 1, bytes: order.encode() });
    wire.put(peer(100), idle(1));
    host.poll(&mut buf);
    let (seq, first) = host.try_emit().unwrap();
    assert_eq!(first[1], (1, order.encode()), "first purchase after a short stall was replaced by idle");
    assert_eq!(host.online_ids(300), [300, 100, 200]);
    assert!(host.take_online_dirty());
    assert!(host.auto_drop_silent(3.1, 3.).is_empty());
    assert_eq!(host.try_emit().unwrap().1[1], (1, Action::Idle.encode()));
    assert_eq!(wire.sent.borrow().iter().filter(|(to, packet)| {
        *to == peer(100) && matches!(packet, Packet::Frame { seq: n, .. } if *n == seq)
    }).count(), 1);
}

#[test]
fn unified_silent_peer_rejoins_live_stream_at_cache_edge_and_can_stop_once() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    host.set_unified_input_phase(InputPhase::Battle(2));
    let mut buf = [0; 4096];
    let send = |from, action: Action| wire.put(peer(from), Packet::Input { index: 1, bytes: action.encode() });
    send(100, Action::Idle);
    host.poll(&mut buf);
    host.auto_drop_silent(0., 3.);
    host.try_emit().unwrap();
    wire.sent.borrow_mut().clear();
    assert_eq!(host.auto_drop_silent(3., 3.), [1]);
    let mut missed = Vec::new();
    for _ in 0..host.frame_buf_capacity {
        missed.push(host.try_emit().unwrap());
    }
    let stop = |round| Action::Battle {
        round, input: game_core::world::PlayerInput { stop_move: true, ..Default::default() }
    };
    send(200, stop(2));
    send(100, stop(1));
    wire.put(peer(100), Packet::Input { index: 1, bytes: vec![255] });
    host.poll(&mut buf);
    assert_eq!(host.online_ids(300), [300]);
    assert!(wire.sent.borrow().is_empty());
    send(100, stop(2));
    host.poll(&mut buf);
    let sent: Vec<_> = wire.sent.borrow().iter().filter_map(|(to, pkt)| match pkt {
        Packet::Frame { seq, entries } if *to == peer(100) => Some((*seq, entries.clone())),
        _ => None,
    }).collect();
    assert_eq!(sent, missed, "send the withheld suffix before the oldest frame is evicted");
    assert_eq!(host.online_ids(300), [300, 100]);
    assert_eq!(host.try_emit().unwrap().1[1], (1, stop(2).encode()));
    assert_ne!(host.try_emit().unwrap().1[1], (1, stop(2).encode()));
}

#[test]
fn unified_silent_peer_cannot_resume_after_leave_or_expired_history() {
    for leave in [false, true] {
        let wire = Wire::default();
        let mut host = HostLockstep::new(wire.clone(), 2, true);
        host.set_client_identities(&[Some(100)]);
        host.set_unified_input_phase(InputPhase::Shop(1));
        let mut buf = [0; 4096];
        let idle = Packet::Input { index: 1, bytes: Action::Idle.encode() };
        wire.put(peer(100), idle.clone());
        host.poll(&mut buf);
        host.auto_drop_silent(0., 3.);
        assert_eq!(host.auto_drop_silent(3., 3.), [1]);
        if leave {
            wire.put(peer(100), Packet::Leave { identity: 100 });
        } else {
            for _ in 0..=host.frame_buf_capacity { host.try_emit().unwrap(); }
        }
        wire.put(peer(100), Packet::RoomState {
            index: 1, ready: true, build_done: false, input_bytes: vec![],
        });
        wire.put(peer(100), idle);
        host.poll(&mut buf);
        assert_eq!(host.online_ids(300), [300]);
        assert!(host.client_peers[0].is_none());
        assert!(wire.sent.borrow().is_empty());
        wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
        host.poll_with_recovery_snapshot(&mut buf, || vec![7]);
        assert_eq!(host.online_ids(300), [300, 100]);
        assert!(wire.sent.borrow().iter().any(|(_, p)| matches!(p, Packet::Snapshot { .. })));
    }
}

#[test]
fn unified_silent_peer_receives_missed_unpause_even_when_no_frames_were_due() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    host.set_unified_input_phase(InputPhase::Shop(1));
    let mut buf = [0; 4096];
    let idle = Packet::Input { index: 1, bytes: Action::Idle.encode() };
    wire.put(peer(100), idle.clone());
    host.poll(&mut buf);
    assert!(host.request_pause(300));
    host.auto_drop_silent(0., 3.);
    assert_eq!(host.auto_drop_silent(3., 3.), [1]);
    assert!(host.request_resume());
    for _ in 0..RESUME_COUNTDOWN_TICKS { host.tick_pause(); }
    assert!(!host.is_paused());
    wire.sent.borrow_mut().clear();
    wire.put(peer(100), idle);
    host.poll(&mut buf);
    assert_eq!(host.online_ids(300), [300, 100]);
    assert!(matches!(wire.sent.borrow().as_slice(),
        [(to, Packet::PauseState { paused: false, .. })] if *to == peer(100)));
}

#[test]
fn unified_former_host_cannot_resume_by_sending_input_or_a_room_heartbeat() {
    let wire = Wire::default();
    let cli = ClientLockstep::new(wire.clone(), 2, peer(100));
    let mut host = HostLockstep::takeover(cli, 2, 3, vec![0, 1], vec![None, Some(peer(200))],
        vec![true, false], vec![Some(100), Some(200)], Some((vec![8], 8)));
    host.set_unified_input_phase(InputPhase::Battle(1));
    wire.put(peer(100), Packet::RoomState { index: 0, ready: true, build_done: false, input_bytes: vec![] });
    wire.put(peer(100), Packet::Input { index: 0, bytes: Action::Idle.encode() });
    host.poll(&mut [0; 4096]);
    assert_eq!(host.online_ids(300), [200, 300]);
    assert!(host.client_peers[0].is_none());
}

#[test]
fn player_pause_detects_silent_peer_even_with_buffered_input() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 3, true);
    host.set_local_identity(400);
    host.set_client_identities(&[Some(100), Some(200)]);
    let mut buf = [0; 4096];
    let input = |index| Packet::RoomState {
        index, ready: false, build_done: false, input_bytes: default_input_bytes(),
    };
    wire.put(peer(200), input(2));
    host.poll(&mut buf);
    assert!(host.request_pause(400));
    for _ in 0..4 {
        wire.put(peer(100), input(1));
        host.poll(&mut buf);
        assert!(host.try_emit().is_none());
    }
    assert_eq!(host.auto_drop_idle(4), [2]);
    assert_eq!(host.online_ids(400), [400, 100]);
    assert_eq!(host.next_seq(), 0);
    assert!(host.is_paused());

    wire.put(peer(200), Packet::ReconnectReq { identity: 200, last_known_seq: 0 });
    host.poll(&mut buf);
    assert_eq!(host.online_ids(400), [400, 100, 200]);
    assert_eq!(host.pause_view().by, 400);
}

#[test]
fn steam_same_host_rejoin_keeps_consumed_baseline_until_fresh_reply() {
    use game_core::{meta::{MatchConfig, MatchState}, world::World, world_ser::{pack_snapshot, world_to_bytes}};
    let world = World::new(3, 42);
    let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
    let bytes = pack_snapshot(&world_to_bytes(&world), &meta);
    let (wire, mut client) = client();
    let mut buf = vec![0; 256 * 1024];
    wire.put(peer(100), frame(0, 0));
    wire.put(peer(100), frame(1, 1));
    for value in 0..2 {
        assert_eq!(client.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![value])]));
    }
    wire.put(peer(100), Packet::Snapshot { seq: 1, your_index: 2, world_bytes: bytes.clone() });
    wire.put(peer(100), Packet::Resync { seq: 1 });
    assert!(client.rejoin_world_step(&mut buf, 300, 0, 15).unwrap().is_none());
    assert_eq!((client.expect_seq(), client.my_index), (2, 1));
    assert_eq!(client.frame_requests_sent(), 0);

    // An exact baseline is sufficient: neither peer needs to emit a new frame.
    wire.put(peer(100), Packet::Resync { seq: 2 });
    wire.put(peer(100), Packet::Snapshot { seq: 2, your_index: 1, world_bytes: bytes });
    wire.put(peer(100), frame(2, 2));
    let restored = client.rejoin_world_step(&mut buf, 300, 1, 15).unwrap().unwrap();
    assert_eq!((restored.seq, restored.index), (2, 1));
    assert_eq!(client.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![2])]));
    assert_eq!(client.expect_seq(), 3);
}

#[test]
fn paused_steam_rejoin_gets_frozen_baseline_even_with_no_last_known_frame() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_local_identity(400);
    host.set_client_identities(&[Some(100)]);
    let mut buf = [0; 4096];
    assert_eq!(host.try_emit().unwrap().0, 0);
    host.set_snapshot(vec![1], 1);
    assert_eq!(host.try_emit().unwrap().0, 1);
    assert!(host.request_pause(400));

    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll_with_recovery_snapshot(&mut buf, || vec![2]);
    assert_eq!(host.current_snapshot(), Some(&(vec![2], 2)));
    assert!(host.try_emit().is_none());
    let sent = wire.sent.borrow();
    assert!(sent.iter().any(|(to, packet)| *to == peer(100) && matches!(packet,
        Packet::Snapshot { seq: 2, your_index: 1, world_bytes } if world_bytes == &[2])));
    assert!(sent.iter().any(|(to, packet)| *to == peer(100) && matches!(packet, Packet::Resync { seq: 2 })));
    assert!(sent.iter().any(|(to, packet)| *to == peer(100) && matches!(packet,
        Packet::PauseState { paused: true, by: 400, .. })));
    drop(sent);
    for _ in 0..RECONNECT_RESP_INTERVAL {
        host.poll(&mut buf);
    }
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll_with_recovery_snapshot(&mut buf, || panic!("the frozen snapshot is already current"));
}

#[test]
fn steam_recovery_refreshes_periodic_snapshot_without_emitting_a_frame() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_client_identities(&[Some(100)]);
    let mut buf = [0; 4096];
    assert_eq!(host.try_emit().unwrap().0, 0);
    host.set_snapshot(vec![1], 1);
    assert_eq!(host.try_emit().unwrap().0, 1);
    wire.put(peer(200), Packet::ReconnectReq { identity: 100, last_known_seq: 2 });
    host.poll_with_recovery_snapshot(&mut buf, || panic!("unauthorized request"));
    assert!(wire.sent.borrow().is_empty());

    // Returning through the menu creates a fresh client with no frame cursor.
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll_with_recovery_snapshot(&mut buf, || vec![2]);
    assert_eq!(host.next_seq(), 2);
    assert_eq!(host.current_snapshot(), Some(&(vec![2], 2)));
    let sent = wire.sent.borrow();
    assert!(sent.iter().any(|(to, packet)| *to == peer(100) && matches!(packet,
        Packet::Snapshot { seq: 2, your_index: 1, world_bytes } if world_bytes == &[2])));
    assert!(sent.iter().any(|(to, packet)| *to == peer(100) && matches!(packet, Packet::Resync { seq: 2 })));
}

#[test]
fn steam_rejoin_waits_for_valid_targeted_world_and_matching_barrier() {
    use game_core::{meta::{MatchConfig, MatchState}, world::World, world_ser::{pack_snapshot, world_to_bytes}};
    let world = World::new(3, 42);
    let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
    let bytes = pack_snapshot(&world_to_bytes(&world), &meta);
    let (wire, mut client) = client();
    let mut buf = vec![0; 256 * 1024];
    let snap = |seq, index| Packet::Snapshot { seq, your_index: index, world_bytes: bytes.clone() };

    wire.put(peer(100), snap(7, 0xff));
    wire.put(peer(100), Packet::Resync { seq: 7 });
    assert!(client.recv_rejoined_world(&mut buf, true).unwrap().is_none());
    wire.put(peer(100), snapshot(8, 2)); // Undecodable World.
    wire.put(peer(100), Packet::Resync { seq: 8 });
    assert!(client.recv_rejoined_world(&mut buf, true).unwrap().is_none());
    wire.put(peer(100), snap(9, 3)); // Invalid slot for the decoded World.
    wire.put(peer(100), Packet::Resync { seq: 9 });
    assert!(client.recv_rejoined_world(&mut buf, true).unwrap().is_none());
    wire.put(peer(100), snap(10, 2));
    wire.put(peer(100), frame(10, 99));
    assert!(client.recv_rejoined_world(&mut buf, true).unwrap().is_none());
    assert_eq!(client.expect_seq(), 0);
    assert_eq!(client.my_index, 1);

    wire.put(peer(100), Packet::Resync { seq: 10 });
    assert!(client.recv_rejoined_world_if(&mut buf, |_, _, _| false).unwrap().is_none());
    assert_eq!(client.expect_seq(), 0);
    assert_eq!(client.my_index, 1);

    wire.put(peer(100), snap(10, 2));
    wire.put(peer(100), Packet::Resync { seq: 10 });
    wire.put(peer(100), frame(10, 10));
    let restored = client.recv_rejoined_world(&mut buf, true).unwrap().unwrap();
    assert_eq!((restored.seq, restored.index), (10, 2));
    assert_eq!(client.my_index, 2);
    assert_eq!(world_to_bytes(&restored.world), world_to_bytes(&world));
    assert_eq!(client.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![10])]));
    assert!(client.step_frame(&mut buf).unwrap().is_none());
}

#[test]
fn host_does_not_send_rejoin_barrier_to_unaffected_player() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 3, true);
    host.set_client_identities(&[Some(100), Some(200)]);
    let mut buf = [0; 4096];
    wire.put(peer(200), Packet::Input { index: 2, bytes: vec![1] });
    host.poll(&mut buf);
    host.set_snapshot(vec![1], 9);
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll(&mut buf);
    let sent = wire.sent.borrow();
    assert_eq!(
        sent.iter().filter_map(|(peer, packet)| matches!(packet, Packet::Resync { seq: 9 }).then_some(*peer))
            .collect::<Vec<_>>(),
        [peer(100)]
    );
}

#[test]
fn migrated_players_resume_only_after_new_hosts_validated_baseline() {
    use game_core::{
        fix::Fix64, meta::{MatchConfig, MatchState}, netcode::decode_player_input,
        world::World, world_ser::{pack_snapshot, state_hash, world_to_bytes},
    };
    let a = peer(100);
    let b = peer(200);
    let c = peer(300);
    let bwire = Wire::default();
    let cwire = Wire::default();
    let mut successor = ClientLockstep::new(bwire.clone(), 1, a);
    let mut follower = ClientLockstep::new(cwire.clone(), 2, a);
    let mut buf = vec![0; 256 * 1024];
    let world = World::new(3, 42);
    let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
    let snapshot_bytes = pack_snapshot(&world_to_bytes(&world), &meta);
    successor.set_start_seq(8);
    bwire.put(a, Packet::Snapshot { seq: 9, your_index: 0xff, world_bytes: snapshot_bytes.clone() });
    successor.pump_frames(&mut buf).unwrap();
    let selected = successor.take_takeover_world().unwrap();
    assert_eq!(selected.seq, 9);
    let mut host_world = selected.world;
    let mut promoted = HostLockstep::takeover(
        successor, 1, 3, vec![0, 2], vec![None, Some(c)], vec![true, false],
        vec![Some(100), Some(300)], Some((snapshot_bytes.clone(), selected.seq)),
    );
    assert_eq!(promoted.next_seq(), selected.seq);
    promoted.broadcast_takeover(9, vec![200, 300]);
    follower.set_start_seq(7);
    follower.retarget_host(b);
    for (_, packet) in bwire.sent.borrow_mut().drain(..) { cwire.put(b, packet); }
    cwire.put(b, Packet::Snapshot { seq: 9, your_index: 0xff, world_bytes: snapshot_bytes });
    cwire.put(a, frame(7, 99));
    assert!(follower.rejoin_world_step(&mut buf, 300, 0, 15).unwrap().is_none());
    assert_eq!(follower.expect_seq(), 7);

    for (_, packet) in cwire.sent.borrow_mut().drain(..) { bwire.put(c, packet); }
    promoted.poll(&mut buf);
    for (to, packet) in bwire.sent.borrow_mut().drain(..) {
        assert_eq!(to, c);
        cwire.put(b, packet);
    }
    let recovered = follower.rejoin_world_step(&mut buf, 300, 1, 15).unwrap().unwrap();
    assert_eq!((recovered.seq, recovered.index), (9, 2));
    let mut follower_world = recovered.world;
    for _ in 0..5 {
        let (seq, expected) = promoted.try_emit().unwrap();
        for (_, packet) in bwire.sent.borrow_mut().drain(..) { cwire.put(b, packet); }
        let actual = follower.step_frame(&mut buf).unwrap().unwrap();
        assert_eq!(follower.expect_seq(), seq + 1);
        assert_eq!(actual, expected);
        for (world, frame) in [(&mut host_world, expected), (&mut follower_world, actual)] {
            let inputs = frame.iter().map(|(_, bytes)| decode_player_input(bytes).unwrap()).collect();
            world.step(inputs, Fix64::from_num(1.0 / 60.0));
        }
        assert_eq!(state_hash(&host_world), state_hash(&follower_world));
    }
}

#[test]
fn three_worlds_rejoin_from_older_snapshot_and_repair_missing_frames() {
    use game_core::{
        fix::{Fix64, Vec2},
        meta::{MatchConfig, MatchState},
        netcode::{decode_player_input, encode_player_input},
        world::{PlayerInput, World},
        world_ser::{pack_snapshot, state_hash, world_to_bytes},
    };

    let host_wire = Wire::default();
    let b_wire = Wire::default();
    let c_wire = Wire::default();
    let mut host = HostLockstep::new(host_wire.clone(), 3, true);
    host.set_client_identities(&[Some(200), Some(300)]);
    let mut b = ClientLockstep::new(b_wire.clone(), 1, peer(100));
    let mut c = ClientLockstep::new(c_wire.clone(), 2, peer(100));
    let mut worlds = [World::new(3, 42), World::new(3, 42), World::new(3, 42)];
    let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
    let mut buf = vec![0; 256 * 1024];
    let input = |slot: i32, seq: u64| encode_player_input(&PlayerInput {
        set_target: Some(Vec2::new(Fix64::from_num(slot * 80 + seq as i32), Fix64::ZERO)),
        ..Default::default()
    });
    let step = |world: &mut World, frame: FrameData| {
        let inputs = frame.iter().map(|(_, bytes)| decode_player_input(bytes).unwrap()).collect();
        world.step(inputs, Fix64::from_num(1.0 / 60.0));
    };
    let deliver = || {
        for (to, packet) in host_wire.sent.borrow_mut().drain(..) {
            if to == peer(200) { b_wire.put(peer(100), packet); }
            else if to == peer(300) { c_wire.put(peer(100), packet); }
        }
    };
    let inputs_to_host = || {
        for (id, wire) in [(200, &b_wire), (300, &c_wire)] {
            for (_, packet) in wire.sent.borrow_mut().drain(..) {
                host_wire.put(peer(id), packet);
            }
        }
    };
    let mut hashes = Vec::new();
    for seq in 0..40 {
        b.send_room_state(true, false, &input(1, seq)).unwrap();
        if seq < 8 || seq > 25 {
            c.send_room_state(true, false, &input(2, seq)).unwrap();
        }
        inputs_to_host();
        host.poll(&mut buf);
        if seq == 12 { assert_eq!(host.auto_drop_idle(4), [2]); }
        if seq == 20 {
            host.set_snapshot(pack_snapshot(&world_to_bytes(&worlds[0]), &meta), seq);
        }
        if seq == 25 {
            // The original slot has been lost locally, and the old frames
            // buffered while C stopped pumping are still in its transport.
            c = ClientLockstep::new(c.into_transport(), 0, peer(100));
            assert!(c.rejoin_world_step(&mut buf, 300, 0, 15).unwrap().is_none());
            inputs_to_host();
            host.poll(&mut buf);
            assert!(host.auto_drop_idle(4).is_empty(), "the authorized rejoin must refresh the slot's idle timer");
            deliver();
            let recovered = c.rejoin_world_step(&mut buf, 300, 1, 15).unwrap().unwrap();
            assert_eq!((recovered.seq, recovered.index), (20, 2));
            assert_eq!(state_hash(&recovered.world), hashes[19]);
            worlds[2] = recovered.world;
            assert_eq!(host.online_ids(100), [100, 200, 300]);
        }
        host.set_local_input(Some(input(0, seq)));
        let (actual, frame) = host.try_emit().unwrap();
        assert_eq!(actual, seq);
        if seq > 25 {
            assert_eq!(frame[2], (2, input(2, seq)));
        }
        step(&mut worlds[0], frame);
        hashes.push(state_hash(&worlds[0]));
        deliver();
        step(&mut worlds[1], b.step_frame(&mut buf).unwrap().unwrap());
        assert_eq!(state_hash(&worlds[1]), hashes[seq as usize]);
        if seq < 8 || seq >= 25 {
            for _ in 0..100 {
                if let Some(frame) = c.step_frame(&mut buf).unwrap() {
                    step(&mut worlds[2], frame);
                    assert_eq!(state_hash(&worlds[2]), hashes[(c.expect_seq() - 1) as usize]);
                }
                if c.expect_seq() == seq + 1 { break; }
                inputs_to_host();
                host.poll(&mut buf);
                deliver();
            }
            assert_eq!(c.expect_seq(), seq + 1);
        }
    }
    assert!(c.frame_requests_sent() > 0, "snapshot was older than the current Host frame");
    assert_eq!(b.expect_seq(), 40);
    assert_eq!(c.expect_seq(), 40);
}

#[test]
fn dispatch_every_waiter_preserves_unrelated_control_and_frame_data() {
    // Each iteration starts with all messages interleaved. Exercise every public
    // receive path, then take its unrelated results without retransmission.
    for entry in 0..12 {
        let (wire, mut cli) = client();
        for packet in [
            Packet::Leave { identity: 100 }, cfg(7), snapshot(0, 1),
            Packet::StateHash { seq: 0, hash: 17 }, frame(0, 9),
            Packet::Participants { ids: vec![100, 300] },
            Packet::ParticipantsAll { ids: vec![100, 200, 300] },
            Packet::PauseState { paused: true, by: 100, resume_in: 0, present: 0, total: 0, remaining: vec![] },
            Packet::RosterReady { entries: vec![(0, true)], manual_ms: 3 },
            Packet::StartConfig { seq: 0 },
            Packet::Takeover { seq: 0, participants: vec![300] },
        ] { wire.put(peer(100), packet); }
        let mut buf = [0; 4096];
        match entry {
            0 => { cli.recv_cfg_all(&mut buf).unwrap(); }
            1 => { cli.recv_snapshot(&mut buf).unwrap(); }
            2 => { cli.recv_takeover(&mut buf).unwrap(); }
            3 => { cli.recv_participants(&mut buf).unwrap(); }
            4 => { cli.recv_start_config(&mut buf).unwrap(); }
            5 => { cli.recv_roster_ready(&mut buf).unwrap(); }
            6 => { cli.recv_room_inbox(&mut buf).unwrap(); }
            7 => { cli.pump_frames(&mut buf).unwrap(); }
            8 => { cli.pump_learning(&mut buf).unwrap(); }
            9 => { cli.step_frame(&mut buf).unwrap(); }
            10 => { assert!(!cli.apply_resync(&mut buf).unwrap()); }
            _ => { while cli.recv_packet(&mut buf).unwrap().is_some() {} }
        }
        assert_eq!(cli.take_host_left(), Some(100), "entry {entry}");
        if entry != 0 { assert_eq!(cli.recv_cfg_all(&mut buf).unwrap().unwrap().0, vec![(0, vec![7])]); }
        if entry != 1 { assert_eq!(cli.recv_snapshot(&mut buf).unwrap().unwrap().1, 0); }
        if entry != 2 { assert_eq!(cli.take_latest_takeover().unwrap().0, peer(100)); }
        if entry != 3 { assert_eq!(cli.take_online_participants(), Some(vec![100, 300])); }
        assert_eq!(cli.take_all_participants(), Some(vec![100, 200, 300]));
        assert_eq!(cli.take_state_hash_for(0), Some(17));
        assert!(cli.pause_view().paused);
        if entry != 4 && entry != 6 { assert!(cli.recv_start_config(&mut buf).unwrap()); }
        if entry != 5 && entry != 6 { assert_eq!(cli.recv_roster_ready(&mut buf).unwrap().unwrap().1, 3); }
        assert_eq!(cli.pending_len(), usize::from(entry != 9));
    }
}

#[test]
fn dispatch_snapshot_before_takeover_is_preserved_without_authorizing_proposal() {
    let (wire, mut cli) = client();
    wire.put(peer(100), snapshot(10, 1));
    wire.put(peer(200), Packet::Takeover { seq: 10, participants: vec![200, 300] });
    let mut buf = [0; 4096];
    assert_eq!(cli.recv_takeover(&mut buf).unwrap(), Some((peer(200), 10, vec![200, 300])));
    assert_eq!(cli.host_peer(), peer(100));
    assert_eq!(cli.recv_snapshot(&mut buf).unwrap().unwrap(), (vec![10], 10, 1));
}

#[test]
fn dispatch_elected_host_snapshot_and_takeover_work_in_either_order() {
    for reverse in [false, true] {
        let (wire, mut cli) = client();
        // Only the caller's election can authorize this new source.
        cli.retarget_host(peer(200));
        let mut packets = [snapshot(8, 1), Packet::Takeover { seq: 8, participants: vec![200, 300] }];
        if reverse { packets.reverse(); }
        for p in packets { wire.put(peer(200), p); }
        let mut buf = [0; 4096];
        assert_eq!(cli.recv_takeover(&mut buf).unwrap().unwrap().0, peer(200));
        assert_eq!(cli.recv_snapshot(&mut buf).unwrap().unwrap().1, 8);
    }
}

#[test]
fn dispatch_leave_and_configuration_work_in_either_order() {
    for reverse in [false, true] {
        let (wire, mut cli) = client();
        let mut packets = [cfg(7), Packet::Leave { identity: 100 }];
        if reverse { packets.reverse(); }
        for p in packets { wire.put(peer(100), p); }
        assert_eq!(cli.recv_cfg_all(&mut [0; 4096]).unwrap().unwrap().0, vec![(0, vec![7])]);
        assert_eq!(cli.take_host_left(), Some(100));
    }
}

#[test]
fn dispatch_frames_and_hashes_are_sorted_deduplicated_and_consumed_once() {
    let (wire, mut cli) = client();
    for packet in [frame(2, 2), Packet::StateHash { seq: 1, hash: 5 }, frame(0, 0),
        frame(2, 2), frame(1, 1), Packet::StateHash { seq: 1, hash: 5 }] {
        wire.put(peer(100), packet);
    }
    let mut buf = [0; 4096];
    cli.recv_cfg_all(&mut buf).unwrap();
    assert_eq!(cli.pending_len(), 3);
    assert_eq!(cli.state_hashes.len(), 1);
    for n in 0..3 { assert_eq!(cli.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![n])])); }
    assert!(cli.step_frame(&mut buf).unwrap().is_none());
    assert_eq!(cli.expect_seq(), 3);
    assert_eq!(cli.take_state_hash_for(1), Some(5));
}

#[test]
fn match_hashes_are_observations_only_and_require_the_current_host() {
    let (wire, mut cli) = client();
    let sample = |match_id, hash| Packet::MatchStateHash { match_id, seq: 29, hash };
    let mut buf = [0; 4096];
    wire.put(peer(100), sample(9, 1));
    wire.put(peer(100), sample(9, 1));
    wire.put(peer(100), sample(10, 2));
    wire.put(peer(200), sample(9, 3));
    assert!(!cli.pump_learning(&mut buf).unwrap());
    assert_eq!(cli.take_match_hash(9, 29), Some(1));
    assert_eq!(cli.take_match_hash(9, 29), None);
    assert_eq!(cli.take_state_hash_for(29), None);
    assert_eq!(cli.expect_seq(), 0);
    cli.retarget_host(peer(200));
    wire.put(peer(100), sample(10, 4));
    assert!(!cli.pump_learning(&mut buf).unwrap());
    assert_eq!(cli.take_match_hash(10, 29), None);
    for seq in 0..100 {
        wire.put(peer(200), Packet::MatchStateHash { match_id: 10, seq, hash: 3 });
    }
    cli.pump_learning(&mut buf).unwrap();
    assert_eq!(cli.inbox.match_hashes.len(), STATE_HASH_BUF);
    assert_eq!(cli.take_match_hash(10, 0), None);
    assert_eq!(cli.take_match_hash(10, 99), Some(3));
    cli.set_start_seq(55);
    assert!(cli.inbox.match_hashes.is_empty());
}

#[test]
fn match_hashes_keep_only_post_resync_samples_on_the_new_chain() {
    let (wire, mut cli) = client();
    let sample = |seq| Packet::MatchStateHash { match_id: 9, seq, hash: seq };
    for packet in [sample(8), snapshot(8, 1), Packet::Resync { seq: 8 }, sample(7), sample(9), frame(8, 8)] {
        wire.put(peer(100), packet);
    }
    let mut buf = [0; 4096];
    cli.recv_snapshot(&mut buf).unwrap().unwrap();
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.take_match_hash(9, 7), None);
    assert_eq!(cli.take_match_hash(9, 8), None);
    assert_eq!(cli.take_match_hash(9, 9), Some(9));
}

#[test]
fn dispatch_resync_discards_old_chain_but_preserves_post_barrier_frame() {
    let (wire, mut cli) = client();
    for packet in [frame(8, 99), snapshot(8, 1), Packet::Resync { seq: 8 }, frame(8, 8), frame(9, 9)] {
        wire.put(peer(100), packet);
    }
    let mut buf = [0; 4096];
    assert_eq!(cli.recv_snapshot(&mut buf).unwrap().unwrap().1, 8);
    assert!(cli.step_frame(&mut buf).unwrap().is_none(), "no advance before recovery commit");
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![8])]));
    assert_eq!(cli.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![9])]));
    assert!(!cli.apply_resync(&mut buf).unwrap());
}

#[test]
fn dispatch_resync_requests_missing_baseline_even_without_a_successor() {
    let (wire, mut cli) = client();
    for packet in [frame(8, 99), snapshot(8, 1), Packet::Resync { seq: 8 }] { wire.put(peer(100), packet); }
    let mut buf = [0; 4096];
    cli.recv_snapshot(&mut buf).unwrap();
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.pending_len(), 0);
    assert_eq!(wire.sent.borrow().as_slice(), &[(peer(100), Packet::ReqFrame { seq: 8 })]);
    // Host retransmits the final frame; no future frame is needed to expose it.
    wire.put(peer(100), frame(8, 8));
    assert_eq!(cli.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![8])]));
}

#[test]
fn dispatch_resync_must_match_delivered_snapshot_and_not_move_without_one() {
    let (wire, mut cli) = client();
    let mut buf = [0; 4096];
    wire.put(peer(100), Packet::Resync { seq: 7 });
    assert!(!cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.expect_seq(), 0);
    wire.put(peer(100), snapshot(8, 1));
    cli.recv_snapshot(&mut buf).unwrap();
    assert_eq!(cli.apply_resync(&mut buf).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(cli.expect_seq(), 0);
    wire.put(peer(100), Packet::Resync { seq: 8 });
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.expect_seq(), 8);
}

#[test]
fn dispatch_delayed_resync_and_duplicate_marker_do_not_lose_new_frames() {
    let (wire, mut cli) = client();
    let mut buf = [0; 4096];
    wire.put(peer(100), snapshot(8, 1));
    cli.recv_snapshot(&mut buf).unwrap();
    assert!(!cli.apply_resync(&mut buf).unwrap());
    for packet in [Packet::Resync { seq: 8 }, frame(8, 8), Packet::Resync { seq: 8 }] { wire.put(peer(100), packet); }
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![8])]));
}

#[test]
fn dispatch_resync_before_snapshot_and_unrelated_baseline_are_retained() {
    let (wire, mut cli) = client();
    let mut buf = [0; 4096];
    for packet in [Packet::Resync { seq: 8 }, Packet::Resync { seq: 9 }, snapshot(8, 1)] {
        wire.put(peer(100), packet);
    }
    cli.recv_snapshot(&mut buf).unwrap();
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.expect_seq(), 8);
    assert_eq!(cli.inbox.resync.len(), 1, "unrelated later control is not consumed by waiting for seq 8");
    wire.put(peer(100), snapshot(9, 1));
    cli.recv_snapshot(&mut buf).unwrap();
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.expect_seq(), 9);
}

#[test]
fn dispatch_missing_recovery_frame_retries_use_existing_reqframe_throttle() {
    let (wire, mut cli) = client();
    wire.put(peer(100), snapshot(8, 1));
    wire.put(peer(100), Packet::Resync { seq: 8 });
    let mut buf = [0; 4096];
    cli.recv_snapshot(&mut buf).unwrap();
    cli.apply_resync(&mut buf).unwrap();
    assert_eq!(cli.frame_requests_sent(), 1);
    for _ in 0..REQ_FRAME_EVERY - 1 { assert!(cli.step_frame(&mut buf).unwrap().is_none()); }
    assert_eq!(cli.frame_requests_sent(), 1);
    cli.step_frame(&mut buf).unwrap();
    assert_eq!(cli.frame_requests_sent(), 2);
    wire.put(peer(100), frame(8, 8));
    cli.step_frame(&mut buf).unwrap();
    for _ in 0..REQ_FRAME_EVERY * 2 { cli.step_frame(&mut buf).unwrap(); }
    assert_eq!(cli.frame_requests_sent(), 2, "no requests after the gap was filled");
}

#[test]
fn dispatch_targeted_snapshot_survives_newer_broadcast() {
    let (wire, mut cli) = client();
    for packet in [snapshot(8, 1), snapshot(9, 0xff), Packet::Resync { seq: 8 }] { wire.put(peer(100), packet); }
    let mut buf = [0; 4096];
    cli.pump_learning(&mut buf).unwrap();
    assert_eq!(cli.cached_snapshot().unwrap().1, 9);
    assert_eq!(cli.recv_snapshot(&mut buf).unwrap().unwrap().1, 8);
    assert!(cli.apply_resync(&mut buf).unwrap());
    assert_eq!(cli.expect_seq(), 8);
}

#[test]
fn dispatch_all_authority_types_reject_non_host_in_every_phase() {
    for entry in 0..4 {
        let (wire, mut cli) = client();
        for packet in [frame(0, 1), snapshot(8, 1), cfg(9), Packet::Resync { seq: 8 },
            Packet::Leave { identity: 100 }, Packet::StateHash { seq: 0, hash: 99 },
            Packet::Participants { ids: vec![200] }, Packet::ParticipantsAll { ids: vec![200] },
            Packet::StartConfig { seq: 0 }, Packet::RosterReady { entries: vec![], manual_ms: 5 },
            Packet::PauseState { paused: true, by: 200, resume_in: 0, present: 0, total: 0, remaining: vec![] }] {
            wire.put(peer(200), packet);
        }
        let mut buf = [0; 4096];
        match entry {
            0 => { cli.pump_learning(&mut buf).unwrap(); }
            1 => { cli.step_frame(&mut buf).unwrap(); }
            2 => { cli.recv_room_inbox(&mut buf).unwrap(); }
            _ => { cli.recv_cfg_all(&mut buf).unwrap(); }
        }
        assert_eq!(cli.expect_seq(), 0);
        assert!(cli.cached_snapshot().is_none());
        assert!(cli.take_state_hash_for(0).is_none());
        assert!(cli.take_host_left().is_none());
        assert!(cli.take_online_participants().is_none());
        assert!(cli.take_all_participants().is_none());
        assert!(cli.recv_cfg_all(&mut buf).unwrap().is_none());
        assert!(!cli.recv_start_config(&mut buf).unwrap());
        assert!(cli.recv_roster_ready(&mut buf).unwrap().is_none());
        assert!(!cli.apply_resync(&mut buf).unwrap());
        assert_eq!(cli.pause_view(), &PauseView::default());
    }
}

#[test]
fn dispatch_retarget_invalidates_cached_and_in_flight_old_host_data() {
    let (wire, mut cli) = client();
    let old_packets = [frame(0, 99), snapshot(8, 1), cfg(9), Packet::Resync { seq: 8 },
        Packet::Leave { identity: 100 }, Packet::StateHash { seq: 0, hash: 99 },
        Packet::Participants { ids: vec![100] }, Packet::ParticipantsAll { ids: vec![100] },
        Packet::StartConfig { seq: 0 }];
    for p in old_packets.clone() { wire.put(peer(100), p); }
    let mut buf = [0; 4096];
    cli.pump_learning(&mut buf).unwrap();
    cli.retarget_host(peer(200));
    assert_eq!(cli.pending_len(), 0);
    assert!(cli.cached_snapshot().is_none());
    for p in old_packets { wire.put(peer(100), p); }
    wire.put(peer(200), frame(0, 2));
    assert_eq!(cli.step_frame(&mut buf).unwrap(), Some(vec![(0, vec![2])]));
    assert!(cli.recv_cfg_all(&mut buf).unwrap().is_none());
    assert!(cli.recv_snapshot(&mut buf).unwrap().is_none());
    assert!(cli.take_host_left().is_none());
    assert!(cli.take_online_participants().is_none());
    assert!(cli.take_all_participants().is_none());
    assert!(cli.take_state_hash_for(0).is_none());
    assert!(!cli.recv_start_config(&mut buf).unwrap());
}

#[test]
fn dispatch_latest_states_are_bounded_and_frame_overflow_is_explicit() {
    let (wire, mut cli) = client();
    for n in 0..1000 { wire.put(peer(100), cfg(n as u8)); }
    let mut buf = [0; 4096];
    assert_eq!(cli.recv_cfg_all(&mut buf).unwrap().unwrap().0, vec![(0, vec![999u16 as u8])]);
    assert!(cli.recv_cfg_all(&mut buf).unwrap().is_none());
    for n in 0..=PENDING_MAX { wire.put(peer(100), frame(n as u64, 0)); }
    assert_eq!(cli.pump_frames(&mut buf).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(cli.pending_len(), PENDING_MAX);
}

#[test]
fn dispatch_resync_queue_overflow_and_conflicting_frames_are_explicit_errors() {
    let (wire, mut cli) = client();
    for seq in 0..17 { wire.put(peer(100), Packet::Resync { seq }); }
    let mut buf = [0; 4096];
    assert_eq!(cli.pump_learning(&mut buf).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(cli.inbox.resync.len(), 16);
    let (wire, mut cli) = client();
    wire.put(peer(100), frame(0, 1));
    wire.put(peer(100), frame(0, 2));
    assert_eq!(cli.pump_frames(&mut buf).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(cli.pending_len(), 1);
}

#[test]
fn dispatch_role_transfer_keeps_unread_transport_but_not_old_authority_cache() {
    let (wire, mut cli) = client();
    let mut buf = [0; 4096];
    wire.put(peer(100), frame(0, 99));
    cli.pump_frames(&mut buf).unwrap();
    // A new-role message still in the transport follows exclusive ownership.
    wire.put(peer(200), Packet::PlayerCfg { index: 0, round: 0, bytes: vec![7] });
    let mut host = HostLockstep::takeover(cli, 1, 2, vec![0], vec![Some(peer(200))],
        vec![false], vec![Some(200)], Some((vec![8], 8)));
    assert_eq!(host.next_seq(), 8);
    assert!(host.frame_buf.is_empty(), "old-host frames never enter the new host's retransmit chain");
    host.poll_cfg(&mut buf);
    assert_eq!(host.cfgs[0], Some(vec![7]));
}

#[test]
fn audit_host_rejects_untrusted_takeover_proposal() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 2, true);
    host.set_local_identity(100);
    wire.put(peer(999), Packet::Takeover { seq: 8, participants: vec![999] });
    host.poll(&mut [0; 4096]);
    assert!(!host.is_superseded(), "an unregistered peer must not supersede the host");
}

fn auth_host() -> (Wire, HostLockstep<Wire>) {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 3, true);
    host.set_local_identity(300);
    host.set_client_identities(&[Some(100), Some(200)]);
    (wire, host)
}

#[test]
fn auth_indexed_requests_are_bound_to_transport_sender_in_all_host_receivers() {
    for receiver in 0..3 {
        for kind in 0..4 {
            let (wire, mut host) = auth_host();
            let packet = |index| match kind {
                0 => Packet::Input { index, bytes: vec![7] },
                1 => Packet::RoomState { index, ready: true, build_done: true, input_bytes: vec![7] },
                2 => Packet::PlayerReady { index, ready: true },
                _ => Packet::PlayerCfg { index, round: 0, bytes: vec![7] },
            };
            // Registered but wrong player, unknown member, local-host index,
            // and out-of-range index all fail without acquiring a slot.
            for (from, index) in [(peer(100), 2), (peer(999), 1), (peer(100), 0), (peer(100), 255)] {
                wire.put(from, packet(index));
            }
            let mut buf = [0; 4096];
            match receiver {
                0 => host.poll(&mut buf), 1 => host.poll_cfg(&mut buf), _ => host.drain_cfg(),
            }
            assert!(host.client_peers.iter().all(Option::is_none));
            assert!(host.client_inputs.iter().all(|input| !input.has_pending()));
            assert!(host.cfgs.iter().all(Option::is_none));
            assert!(!host.clients_ready.iter().any(|ready| ready.active()));
            assert!(!host.clients_build_done.iter().any(|done| *done));
            assert_eq!(host.player_cfg_packets_seen(), 0);
            wire.put(peer(100), packet(1));
            host.poll(&mut buf);
            assert_eq!(host.client_peers[0], Some(peer(100)));
            assert!(host.client_peers[1].is_none());
            match kind {
                0 | 1 => assert_eq!(host.client_inputs[0].latest, Some(vec![7])),
                2 => assert!(host.clients_ready[0].active()),
                _ => assert_eq!(host.cfgs[0], Some(vec![7])),
            }
        }
    }
}

#[test]
fn auth_steam_without_a_trusted_slot_or_with_duplicate_ids_fails_closed() {
    let wire = Wire::default();
    let mut host = HostLockstep::new(wire.clone(), 3, true);
    let mut buf = [0; 4096];
    wire.put(peer(100), Packet::Input { index: 1, bytes: vec![7] });
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll(&mut buf);
    assert!(host.client_peers.iter().all(Option::is_none));
    assert!(wire.sent.borrow().is_empty());
    host.set_client_identities(&[Some(100), Some(100)]);
    wire.put(peer(100), Packet::RoomState { index: 1, ready: true, build_done: true, input_bytes: vec![7] });
    host.poll(&mut buf);
    assert!(host.client_peers.iter().all(Option::is_none));
}

#[test]
fn auth_leave_is_self_only_and_host_leave_remains_separate() {
    let (wire, mut host) = auth_host();
    let mut buf = [0; 4096];
    for (from, identity) in [(peer(100), 200), (peer(100), 300), (peer(999), 200)] {
        wire.put(from, Packet::Leave { identity });
    }
    host.poll(&mut buf);
    assert_eq!(host.presence, vec![Presence::Online, Presence::Online]);
    // No prior Input is necessary: Steam source plus trusted slot suffices.
    wire.put(peer(100), Packet::Leave { identity: 100 });
    host.poll(&mut buf);
    assert_eq!(host.presence, vec![Presence::Away, Presence::Online]);
    wire.put(peer(200), Packet::Leave { identity: 0 });
    host.poll(&mut buf);
    assert_eq!(host.presence, vec![Presence::Away, Presence::Away], "zero claims identify only the authenticated sender");

    let (wire, mut cli) = client();
    wire.put(peer(200), Packet::Leave { identity: 100 });
    wire.put(peer(100), Packet::Leave { identity: 200 }); // not an authorized proxy-departure tag
    cli.recv_cfg_all(&mut buf).unwrap();
    assert!(cli.take_host_left().is_none());
    wire.put(peer(100), Packet::Leave { identity: 100 });
    cli.recv_cfg_all(&mut buf).unwrap();
    assert_eq!(cli.take_host_left(), Some(100));
}

#[test]
fn auth_reconnect_and_pause_cannot_impersonate_another_player() {
    let (wire, mut host) = auth_host();
    host.set_snapshot(vec![8], 8);
    host.mark_dropped(2);
    let mut buf = [0; 4096];
    for packet in [Packet::ReconnectReq { identity: 200, last_known_seq: 0 },
        Packet::PauseReq { identity: 200, resume: false }] { wire.put(peer(100), packet); }
    host.poll(&mut buf);
    assert_eq!(host.presence[1], Presence::Away);
    assert!(!host.is_paused());
    assert!(wire.sent.borrow().is_empty());
    wire.put(peer(200), Packet::ReconnectReq { identity: 200, last_known_seq: 0 });
    host.poll(&mut buf);
    assert_eq!(host.presence[1], Presence::Online);
    assert!(wire.sent.borrow().iter().any(|(to, p)| *to == peer(200)
        && matches!(p, Packet::Snapshot { seq: 8, your_index: 2, .. })));
    // Connection handles are not player identities.
    wire.put(Peer::Steam { id: 100, conn: Some(45) }, Packet::PauseReq { identity: 100, resume: false });
    host.poll(&mut buf);
    assert_eq!(host.pause_view().by, 100);
    wire.put(peer(200), Packet::PauseReq { identity: 100, resume: true });
    host.poll(&mut buf);
    assert_eq!(host.pause_view().resume_in, 0);
    wire.put(peer(200), Packet::PauseReq { identity: 200, resume: true });
    host.poll(&mut buf);
    assert_eq!(host.pause_view().resume_in, RESUME_COUNTDOWN_TICKS);
}

#[test]
fn auth_slot_reassignment_clears_old_state_and_rebinds_reconnect() {
    let (wire, mut host) = auth_host();
    let mut buf = [0; 4096];
    wire.put(peer(100), Packet::RoomState { index: 1, ready: true, build_done: true, input_bytes: vec![99] });
    wire.put(peer(100), Packet::PlayerCfg { index: 1, round: 0, bytes: vec![99] });
    host.poll(&mut buf);
    host.set_client_identities(&[Some(100), Some(200)]);
    assert_eq!(host.cfgs[0], Some(vec![99]), "an unchanged roster refresh preserves state");
    assert!(host.clients_ready[0].active());
    host.set_client_identities(&[Some(200), Some(100)]);
    assert!(host.client_peers.iter().all(Option::is_none));
    assert!(host.client_addr.iter().all(Option::is_none));
    assert!(host.cfgs.iter().all(Option::is_none));
    assert!(!host.clients_ready.iter().any(|r| r.active()));
    wire.put(peer(100), Packet::Input { index: 1, bytes: vec![99] });
    host.poll(&mut buf);
    assert!(!host.client_inputs[0].has_pending());
    host.set_snapshot(vec![8], 8);
    host.mark_dropped(2);
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    wire.put(peer(100), Packet::Input { index: 2, bytes: vec![7] });
    host.poll(&mut buf);
    assert_eq!(host.client_inputs[1].latest, Some(vec![7]));
    assert!(wire.sent.borrow().iter().any(|(to, p)| *to == peer(100)
        && matches!(p, Packet::Snapshot { your_index: 2, .. })));
    host.set_takeover_authority(Some(peer(100)));
    host.set_client_identities(&[Some(200)]); // Removed trailing slot must not linger.
    wire.put(peer(100), Packet::Input { index: 2, bytes: vec![99] });
    wire.put(peer(100), Packet::Takeover { seq: 8, participants: vec![100] });
    host.poll(&mut buf);
    assert!(!host.client_inputs[1].has_pending());
    assert!(!host.is_superseded(), "slot changes revoke stale successor authorization");
}

#[test]
fn auth_takeover_requires_trusted_successor_and_valid_payload() {
    let (wire, mut host) = auth_host();
    let mut buf = [0; 4096];
    let proposal = Packet::Takeover { seq: 8, participants: vec![100, 200] };
    wire.put(peer(100), proposal.clone()); // being an assigned member is insufficient
    host.poll(&mut buf);
    assert!(!host.is_superseded());
    host.set_takeover_authority(Some(peer(200)));
    wire.put(peer(100), proposal.clone());
    for (seq, participants) in [(u64::MAX, vec![200]), (8, vec![]), (8, vec![100]),
        (8, vec![200, 200]), (8, vec![200, 0])] {
        wire.put(peer(200), Packet::Takeover { seq, participants });
    }
    host.poll(&mut buf);
    assert!(!host.is_superseded());
    wire.put(Peer::Steam { id: 200, conn: Some(9) }, proposal);
    host.poll(&mut buf);
    assert!(host.is_superseded());
    assert!(host.try_emit().is_none());
    let first = host.superseded_by();
    host.set_takeover_authority(Some(peer(100)));
    wire.put(peer(100), Packet::Takeover { seq: 9, participants: vec![100] });
    wire.put(peer(200), Packet::Takeover { seq: 8, participants: vec![200] });
    host.poll(&mut buf);
    assert_eq!(host.superseded_by(), first, "duplicates/other candidates cannot replace the accepted successor");
}

#[test]
fn auth_takeover_revocation_and_owner_change_reject_delayed_proposals() {
    let (wire, mut host) = auth_host();
    host.next_seq = 20;
    let mut buf = [0; 4096];
    host.set_takeover_authority(Some(peer(100)));
    host.set_takeover_authority(None);
    wire.put(peer(100), Packet::Takeover { seq: 8, participants: vec![100] });
    host.poll(&mut buf);
    assert!(!host.is_superseded());
    host.set_takeover_authority(Some(peer(200)));
    wire.put(peer(100), Packet::Takeover { seq: 8, participants: vec![100] });
    host.poll(&mut buf);
    assert!(!host.is_superseded());
    wire.put(peer(200), Packet::Takeover { seq: 0, participants: vec![200] });
    host.poll(&mut buf);
    assert!(host.is_superseded(), "a valid rollback baseline is allowed; the old host never applies its seq");
    assert_eq!(host.next_seq(), 20);
}

#[test]
fn auth_migrated_host_uses_world_indices_and_rejects_old_host_proxy_controls() {
    let wire = Wire::default();
    let cli = ClientLockstep::new(wire.clone(), 2, peer(100));
    let mut host = HostLockstep::takeover(cli, 2, 3, vec![0, 1], vec![None, Some(peer(200))],
        vec![true, false], vec![Some(100), Some(200)], Some((vec![8], 8)));
    host.set_local_identity(300);
    for packet in [Packet::Input { index: 1, bytes: vec![99] }, Packet::Leave { identity: 200 },
        Packet::ReconnectReq { identity: 200, last_known_seq: 0 },
        Packet::PauseReq { identity: 200, resume: false },
        Packet::Takeover { seq: 8, participants: vec![100, 200] }] { wire.put(peer(100), packet); }
    let mut buf = [0; 4096];
    host.poll_cfg(&mut buf);
    assert_eq!(host.presence[1], Presence::Online);
    assert!(!host.client_inputs[1].has_pending());
    assert!(!host.is_paused());
    assert!(!host.is_superseded());
    assert!(wire.sent.borrow().is_empty());
    wire.put(peer(200), Packet::Input { index: 1, bytes: vec![7] });
    host.poll(&mut buf);
    assert_eq!(host.client_inputs[1].latest, Some(vec![7]));
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll(&mut buf);
    assert_eq!(host.presence[0], Presence::Online, "the former host can still rejoin its own original world slot");
    assert!(wire.sent.borrow().iter().any(|(to, p)| *to == peer(100)
        && matches!(p, Packet::Snapshot { your_index: 0, .. })));
}

#[test]
fn dispatch_host_config_poll_and_drain_preserve_other_messages_without_ticks() {
    for drain in [false, true] {
        let wire = Wire::default();
        let mut host = HostLockstep::new(wire.clone(), 2, true);
        host.set_client_identities(&[Some(200)]);
        wire.put(peer(200), Packet::RoomState { index: 1, ready: true, build_done: true, input_bytes: vec![2] });
        wire.put(peer(200), Packet::PlayerCfg { index: 1, round: 0, bytes: vec![3] });
        wire.put(peer(200), Packet::Leave { identity: 200 });
        let mut buf = [0; 4096];
        if drain { host.drain_cfg(); } else { host.poll_cfg(&mut buf); }
        assert_eq!(host.presence[0], Presence::Away);
        assert_eq!(host.client_cfg_ready(1), !drain);
        assert_eq!(host.idle_ticks[0], 0);
        assert_eq!(host.reconnect_cooldown[0], 0);
    }
}

#[test]
fn dispatch_malformed_and_wrong_direction_packets_do_not_block_legal_messages() {
    let (wire, mut cli) = client();
    wire.incoming.borrow_mut().push_back((peer(100), vec![255, 2]));
    wire.incoming.borrow_mut().push_back((peer(100), vec![crate::proto::TAG_SNAPSHOT]));
    wire.put(peer(100), Packet::Input { index: 0, bytes: vec![99] });
    wire.put(peer(100), cfg(1));
    assert_eq!(cli.recv_cfg_all(&mut [0; 4096]).unwrap().unwrap().0, vec![(0, vec![1])]);
}
