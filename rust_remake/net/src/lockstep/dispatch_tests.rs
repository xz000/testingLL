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
    Packet::PlayerCfgAll { entries: vec![(0, vec![value])], participants: vec![0, 1] }
}
fn client() -> (Wire, ClientLockstep<Wire>) {
    let wire = Wire::default();
    let cli = ClientLockstep::new(wire.clone(), 1, peer(100));
    (wire, cli)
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
    wire.put(peer(200), Packet::PlayerCfg { index: 0, bytes: vec![7] });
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
                _ => Packet::PlayerCfg { index, bytes: vec![7] },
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
            assert!(host.latest_input.iter().all(Option::is_none));
            assert!(host.cfgs.iter().all(Option::is_none));
            assert!(!host.clients_ready.iter().any(|ready| *ready));
            assert!(!host.clients_build_done.iter().any(|done| *done));
            assert_eq!(host.player_cfg_packets_seen(), 0);
            wire.put(peer(100), packet(1));
            host.poll(&mut buf);
            assert_eq!(host.client_peers[0], Some(peer(100)));
            assert!(host.client_peers[1].is_none());
            match kind {
                0 | 1 => assert_eq!(host.latest_input[0], Some(vec![7])),
                2 => assert!(host.clients_ready[0]),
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
    assert_eq!(host.dropped, vec![false, false]);
    // No prior Input is necessary: Steam source plus trusted slot suffices.
    wire.put(peer(100), Packet::Leave { identity: 100 });
    host.poll(&mut buf);
    assert_eq!(host.dropped, vec![true, false]);
    wire.put(peer(200), Packet::Leave { identity: 0 });
    host.poll(&mut buf);
    assert_eq!(host.dropped, vec![true, true], "zero claims identify only the authenticated sender");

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
    assert!(host.dropped[1]);
    assert!(!host.is_paused());
    assert!(wire.sent.borrow().is_empty());
    wire.put(peer(200), Packet::ReconnectReq { identity: 200, last_known_seq: 0 });
    host.poll(&mut buf);
    assert!(!host.dropped[1]);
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
    wire.put(peer(100), Packet::PlayerCfg { index: 1, bytes: vec![99] });
    host.poll(&mut buf);
    host.set_client_identities(&[Some(100), Some(200)]);
    assert_eq!(host.cfgs[0], Some(vec![99]), "an unchanged roster refresh preserves state");
    assert!(host.clients_ready[0]);
    host.set_client_identities(&[Some(200), Some(100)]);
    assert!(host.client_peers.iter().all(Option::is_none));
    assert!(host.client_addr.iter().all(Option::is_none));
    assert!(host.cfgs.iter().all(Option::is_none));
    assert!(!host.clients_ready.iter().any(|r| *r));
    wire.put(peer(100), Packet::Input { index: 1, bytes: vec![99] });
    host.poll(&mut buf);
    assert!(host.latest_input[0].is_none());
    host.set_snapshot(vec![8], 8);
    host.mark_dropped(2);
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    wire.put(peer(100), Packet::Input { index: 2, bytes: vec![7] });
    host.poll(&mut buf);
    assert_eq!(host.latest_input[1], Some(vec![7]));
    assert!(wire.sent.borrow().iter().any(|(to, p)| *to == peer(100)
        && matches!(p, Packet::Snapshot { your_index: 2, .. })));
    host.set_takeover_authority(Some(peer(100)));
    host.set_client_identities(&[Some(200)]); // Removed trailing slot must not linger.
    wire.put(peer(100), Packet::Input { index: 2, bytes: vec![99] });
    wire.put(peer(100), Packet::Takeover { seq: 8, participants: vec![100] });
    host.poll(&mut buf);
    assert!(host.latest_input[1].is_none());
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
    assert!(!host.dropped[1]);
    assert!(host.latest_input[1].is_none());
    assert!(!host.is_paused());
    assert!(!host.is_superseded());
    assert!(wire.sent.borrow().is_empty());
    wire.put(peer(200), Packet::Input { index: 1, bytes: vec![7] });
    host.poll(&mut buf);
    assert_eq!(host.latest_input[1], Some(vec![7]));
    wire.put(peer(100), Packet::ReconnectReq { identity: 100, last_known_seq: 0 });
    host.poll(&mut buf);
    assert!(!host.dropped[0], "the former host can still rejoin its own original world slot");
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
        wire.put(peer(200), Packet::PlayerCfg { index: 1, bytes: vec![3] });
        wire.put(peer(200), Packet::Leave { identity: 200 });
        let mut buf = [0; 4096];
        if drain { host.drain_cfg(); } else { host.poll_cfg(&mut buf); }
        assert!(host.dropped[0]);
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
