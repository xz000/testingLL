use super::*;
use crate::steam::test_wire::{Mailbox, MemoryTransport};
use net::{ClientLockstep, HostLockstep, Peer};

type Host = HostLockstep<MemoryTransport>;
type Client = ClientLockstep<MemoryTransport>;

fn peer(id: u64) -> Peer {
    Peer::Steam { id, conn: None }
}

pub(super) fn room() -> (Mailbox, Host, Client, Client) {
    let mail = Mailbox::default();
    let wire = |id| MemoryTransport {
        peer: peer(id),
        mail: mail.clone(),
    };
    let mut host = Host::new(wire(100), 3, true);
    host.set_client_identities(&[Some(200), Some(300)]);
    let b = Client::new(wire(200), 1, peer(100));
    let c = Client::new(wire(300), 2, peer(100));
    (mail, host, b, c)
}

const DT: f64 = 1.0 / 60.0;

pub(super) fn setup() -> Opening {
    Opening {
        lobby: 900,
        match_id: 1,
        seed: crate::STEAM_SEED,
        players: vec![100, 200, 300],
        rules: super::super::tests::config(),
    }
}

pub(super) fn ready(host: &mut Host, b: &mut Client, c: &mut Client) {
    let idle = game_core::netcode::encode_player_input(&crate::PlayerInput::default());
    b.send_room_state(true, false, &idle).unwrap();
    c.send_room_state(true, false, &idle).unwrap();
    host.poll(&mut [0; 4096]);
    assert!(host.ready_for_opening(&setup().players));
}

fn receive(client: &mut Client, me: u64) -> Option<Started> {
    Started::poll(client, 900, 100, me, &mut [0; 4096]).unwrap()
}

pub(super) fn commit(host: &mut Host, opening: &Opening) -> (u64, FrameData) {
    let mut clock = HostCountdown::default();
    for _ in 0..19 {
        assert!(clock.tick(host, opening, true, false, 0.25).is_none());
    }
    clock.tick(host, opening, true, false, 0.25).unwrap()
}

pub(in crate::steam::timeline) fn start_trio(
    host: &mut Host,
    b: &mut Client,
    c: &mut Client,
    rounds: u32,
) -> (Timeline, Timeline, Timeline, Vec<u8>) {
    ready(host, b, c);
    let mut record = setup();
    record.rules.total_rounds = rounds;
    let (seq, frame) = commit(host, &record);
    let a = Started::apply(900, 100, 100, seq, &frame).unwrap();
    let b = receive(b, 200).unwrap();
    let c = receive(c, 300).unwrap();
    assert_eq!([a.slot, b.slot, c.slot], [0, 1, 2]);
    assert!(a.timeline.save() == b.timeline.save() && a.timeline.save() == c.timeline.save());
    assert_eq!(a.committed, b.committed);
    assert_eq!(a.committed, c.committed);
    (a.timeline, b.timeline, c.timeline, a.committed)
}

#[test]
fn replacement_in_same_slot_needs_its_own_ready_and_a_full_countdown() {
    let (mail, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut opening = setup();
    let mut clock = HostCountdown::default();
    for _ in 0..19 {
        assert!(clock.tick(&mut host, &opening, true, false, 0.25).is_none());
    }
    opening.players[2] = 400;
    assert!(!host.ready_for_opening(&opening.players));
    host.set_client_identities(&[Some(200), Some(400)]);
    c.send_room_state(true, false, &[0]).unwrap();
    host.poll(&mut [0; 4096]);
    assert!(!host.ready_for_opening(&opening.players));
    let mut d = Client::new(
        MemoryTransport {
            peer: peer(400),
            mail,
        },
        2,
        peer(100),
    );
    d.send_room_state(true, false, &[0]).unwrap();
    host.poll(&mut [0; 4096]);
    assert!(host.ready_for_opening(&opening.players));
    // All slots are ready again on the very same update, but the IDs changed.
    for _ in 0..19 {
        assert!(clock.tick(&mut host, &opening, true, false, 0.25).is_none());
    }
    assert!(clock.tick(&mut host, &opening, true, false, 0.25).is_some());
    assert!(receive(&mut c, 300).is_none());
    assert_eq!(receive(&mut d, 400).unwrap().players, [100, 200, 400]);
}

#[test]
fn opening_rejects_pre_match_actions_and_does_not_bypass_a_pause() {
    let (_, mut host, mut b, mut c) = room();
    let order = game_core::netcode::encode_player_input(&crate::PlayerInput {
        stop_move: true,
        ..Default::default()
    });
    host.set_local_input(Some(order.clone()));
    b.send_room_state(true, false, &order).unwrap();
    c.send_room_state(true, false, &order).unwrap();
    host.poll(&mut [0; 4096]);
    let opening = setup();
    commit(&mut host, &opening);
    let idle = game_core::netcode::encode_player_input(&crate::PlayerInput::default());
    let (seq, frame) = host.try_emit().unwrap();
    assert_eq!(seq, 1);
    assert!(frame.iter().all(|(_, bytes)| *bytes == idle));

    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    host.request_handover_pause();
    assert!(host.is_paused());
    assert!(host
        .try_emit_opening(&opening.players, opening.encode())
        .is_none());
    assert_eq!(host.next_seq(), 0);
    assert!(receive(&mut c, 300).is_none());
}

#[test]
fn six_updates_of_delay_do_not_turn_a_cancellation_into_a_start() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let mut a = HostCountdown::default();
    let opening = setup();
    for tick in 0..330 {
        let host_ready = tick < 177;
        if tick == 177 {
            assert!((a.remaining - 2.05).abs() < 0.001);
        }
        host.broadcast_roster_ready(host_ready, 0);
        assert!(a.tick(&mut host, &opening, host_ready, false, DT).is_none());
        assert!(receive(&mut c, 300).is_none());
        if !(177..183).contains(&tick) {
            assert!(
                receive(&mut b, 200).is_none(),
                "B entered alone on tick {tick}"
            );
        }
        let latest = if tick == 183 {
            b.recv_roster_ready(&mut [0; 4096]).unwrap()
        } else {
            None
        };
        if tick == 183 {
            assert_eq!(latest.unwrap().0[0], (0, false));
        }
    }
    assert_eq!((host.next_seq(), b.expect_seq(), c.expect_seq()), (0, 0, 0));
    assert!(a.pending.is_none());
}

#[test]
fn silence_or_even_an_old_start_notice_cannot_grant_start() {
    for hz in [30, 60, 144, 240] {
        let (_, mut host, mut b, mut c) = room();
        ready(&mut host, &mut b, &mut c);
        host.broadcast_roster_ready(true, 0);
        host.broadcast_start_config();
        for _ in 0..(6 * hz) {
            assert!(receive(&mut b, 200).is_none());
        }
        assert_eq!(b.expect_seq(), 0);
    }
}

#[test]
fn a_late_arrival_or_cancellation_revokes_manual_and_full_countdowns() {
    for manual in [false, true] {
        let (_, mut host, mut b, mut c) = room();
        ready(&mut host, &mut b, &mut c);
        let mut opening = setup();
        if manual {
            host.set_client_identities(&[Some(200)]);
            opening.players.pop();
        }
        let mut clock = HostCountdown::default();
        for i in 0..210 {
            assert!(clock
                .tick(&mut host, &opening, true, manual && i == 0, DT)
                .is_none());
        }
        assert!((clock.remaining - 1.5).abs() < 0.001);
        if manual {
            host.set_client_identities(&[Some(200), Some(300)]);
            opening.players.push(300);
        }
        c.send_room_state(false, false, &[0]).unwrap();
        host.poll(&mut [0; 4096]);
        for _ in 0..120 {
            assert!(clock.tick(&mut host, &opening, true, false, DT).is_none());
        }
        assert!(clock.pending.is_none());
        assert_eq!(host.next_seq(), 0);
        assert!(receive(&mut b, 200).is_none());
    }
}

#[test]
fn leave_does_not_count_as_lobby_presence() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    c.send_leave(300).unwrap();
    host.poll(&mut [0; 4096]);
    assert_eq!(host.online_ids(100), [100, 200]);
    // The v116 input placeholder still exists. It cannot authorize a new match.
    assert_eq!(host.present_mask(), [true, true]);
    let record = setup();
    assert!(!host.ready_for_opening(&record.players));
    assert!(host
        .try_emit_opening(&record.players, record.encode())
        .is_none());
    assert_eq!(host.next_seq(), 0);
}

#[test]
fn old_ready_cannot_start_a_full_room_after_host_edits_rules() {
    let (_, mut host, mut b, mut c) = room();
    let mut record = setup();
    let old = record.rules.to_meta_string();
    let mut clock = HostCountdown::default();
    let mut buf = [0; 4096];
    for cli in [&mut b, &mut c] {
        cli.send_room_ready(true, Some(&old)).unwrap();
    }
    host.poll_ready_room(&mut buf, &old);
    assert!(host.ready_for_opening(&record.players));
    assert!(clock.tick(&mut host, &record, true, false, 0.25).is_none());

    record.rules.starting_gold = 77;
    let new = record.rules.to_meta_string();
    // Revoke old results even before the first updated P2P heartbeat arrives.
    host.poll_ready_room(&mut buf, &new);
    assert_eq!(host.ready_clients_count(), 0);
    assert!(clock.tick(&mut host, &record, false, false, 0.25).is_none());
    // B knows the new rules, C is still seeing the old lobby for six seconds.
    for _ in 0..24 {
        b.send_room_ready(true, Some(&new)).unwrap();
        c.send_room_ready(true, Some(&old)).unwrap();
        host.poll_ready_room(&mut buf, &new);
        assert_eq!(host.present_clients_count(), 2);
        assert_eq!(host.ready_clients_count(), 1);
        assert!(clock.tick(&mut host, &record, true, false, 0.25).is_none());
        assert!(clock.pending.is_none());
    }
    assert_eq!(host.next_seq(), 0);
    assert!(receive(&mut b, 200).is_none() && receive(&mut c, 300).is_none());

    // Wait a full new countdown, then consume the actual opening on both peers.
    c.send_room_ready(true, Some(&new)).unwrap();
    host.poll_ready_room(&mut buf, &new);
    for _ in 0..19 {
        assert!(clock.tick(&mut host, &record, true, false, 0.25).is_none());
    }
    let (seq, frame) = clock.tick(&mut host, &record, true, false, 0.25).unwrap();
    let a = Started::apply(900, 100, 100, seq, &frame).unwrap();
    let b = receive(&mut b, 200).unwrap();
    let c = receive(&mut c, 300).unwrap();
    assert!(a.timeline.meta.profiles.iter().all(|p| p.gold == 77));
    assert!(a.timeline.save() == b.timeline.save() && a.timeline.save() == c.timeline.save());
}

#[test]
fn rules_bound_room_cannot_accept_a_preview_or_a_standalone_ready() {
    let (_, mut host, mut b, mut c) = room();
    let record = setup();
    let rules = record.rules.to_meta_string();
    let mut buf = [0; 4096];
    b.send_room_ready(true, None).unwrap();
    c.send_room_ready(true, Some("")).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    assert!(host.saw_all_clients());
    assert_eq!(host.ready_clients_count(), 0);
    b.send_ready_state(true).unwrap();
    c.send_room_state(true, false, &[0]).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    assert_eq!(host.ready_clients_count(), 0);
    for cli in [&mut b, &mut c] {
        cli.send_room_ready(true, Some(&rules)).unwrap();
    }
    host.poll_ready_room(&mut buf, &rules);
    assert!(host.ready_for_opening(&record.players));
    b.send_ready_state(false).unwrap();
    c.send_room_ready(false, Some(&rules)).unwrap();
    host.poll_ready_room(&mut buf, &rules);
    assert!(host.saw_all_clients());
    assert_eq!(host.ready_clients_count(), 0);
}

#[test]
fn underfull_room_needs_fresh_confirmation_after_settings_change() {
    let (_, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    host.set_client_identities(&[Some(200)]);
    let mut opening = setup();
    opening.players.pop();
    let mut clock = HostCountdown::default();
    for i in 0..19 {
        assert!(clock
            .tick(&mut host, &opening, true, i == 0, 0.25)
            .is_none());
    }
    opening.rules.starting_gold = 77;
    for _ in 0..24 {
        assert!(clock.tick(&mut host, &opening, true, false, 0.25).is_none());
    }
    assert!(clock.pending.is_none());
    for i in 0..19 {
        assert!(clock
            .tick(&mut host, &opening, true, i == 0, 0.25)
            .is_none());
    }
    let (seq, frame) = clock.tick(&mut host, &opening, true, false, 0.25).unwrap();
    let a = Started::apply(900, 100, 100, seq, &frame).unwrap();
    let b = receive(&mut b, 200).unwrap();
    assert_eq!(b.players, [100, 200]);
    assert_eq!(host.participant_ids(100), b.players);
    assert_eq!(b.timeline.meta.profiles.len(), 2);
    assert!(b.timeline.meta.profiles.iter().all(|p| p.gold == 77));
    assert!(a.timeline.save() == b.timeline.save());
    assert!(receive(&mut c, 300).is_none());
}

#[test]
fn missing_opening_recovers_with_real_reqframe_and_no_second_opening_gold() {
    let (mail, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let record = setup();
    let (seq, frame) = commit(&mut host, &record);
    let mut a = Started::apply(900, 100, 100, seq, &frame).unwrap();
    assert_eq!(a.slot, 0);
    assert_eq!(a.timeline.next_seq, 1);
    assert_eq!(a.timeline.battle_seq, 480);
    assert!(host
        .try_emit_opening(&record.players, record.encode())
        .is_none());
    let lost = mail
        .borrow_mut()
        .get_mut(&peer(300))
        .unwrap()
        .pop_front()
        .unwrap();
    assert!(matches!(
        net::Packet::decode(&lost.1),
        Some(net::Packet::Frame { seq: 0, .. })
    ));
    let mut b_live = receive(&mut b, 200).unwrap();
    assert_eq!(b_live.slot, 1);
    assert!(a.timeline.save() == b_live.timeline.save());
    let (one, entries) = host.try_emit().unwrap();
    assert_eq!(one, 1);
    let idle = game_core::netcode::encode_player_input(&crate::PlayerInput::default());
    assert!(entries.iter().all(|(_, input)| input == &idle));
    a.timeline.apply(1, &[]).unwrap();
    assert_eq!(b.step_frame(&mut [0; 4096]).unwrap().unwrap(), entries);
    b_live.timeline.apply(1, &[]).unwrap();
    assert!(receive(&mut c, 300).is_none());
    assert_eq!(c.expect_seq(), 0);
    assert_eq!(c.frame_requests_sent(), 1);
    assert!(matches!(
        net::Packet::decode(&mail.borrow()[&peer(100)].front().unwrap().1),
        Some(net::Packet::ReqFrame { seq: 0 })
    ));
    host.poll(&mut [0; 4096]);
    let mut c_live = receive(&mut c, 300).unwrap();
    assert_eq!(c_live.slot, 2);
    assert_eq!(c_live.players, record.players);
    mail.borrow_mut()
        .get_mut(&peer(300))
        .unwrap()
        .push_back(lost);
    assert!(receive(&mut c, 300).is_none());
    assert_eq!(c.step_frame(&mut [0; 4096]).unwrap().unwrap(), entries);
    c_live.timeline.apply(1, &[]).unwrap();
    assert!(c.step_frame(&mut [0; 4096]).unwrap().is_none());
    assert_eq!(c.expect_seq(), 2);
    assert!(a.timeline.save() == b_live.timeline.save());
    assert!(a.timeline.save() == c_live.timeline.save());
}

#[test]
fn stale_room_wrong_owner_unknown_player_or_bad_data_cannot_start() {
    let opening = setup();
    let bytes = opening.encode();
    let frame = vec![(0, bytes.clone())];
    for (lid, owner, me, seq) in [
        (901, 100, 200, 0),
        (900, 300, 200, 0),
        (900, 100, 400, 0),
        (900, 100, 200, 1),
    ] {
        assert!(Started::apply(lid, owner, me, seq, &frame).is_err());
    }
    for len in 0..bytes.len() {
        assert!(
            Opening::decode(&bytes[..len]).is_none(),
            "accepted prefix {len}"
        );
    }
    assert!(Started::apply(900, 100, 200, 0, &vec![(1, bytes.clone())]).is_err());
    assert!(Started::apply(900, 100, 200, 0, &vec![(0, bytes.clone()), (1, bytes)]).is_err());
    for players in [
        vec![100],
        vec![100, 200, 200],
        vec![100, 0],
        vec![100, 300, 200],
    ] {
        let invalid = Opening { players, ..setup() };
        assert!(!invalid.valid());
        assert!(Opening::decode(&invalid.encode()).is_none());
    }
}

#[test]
fn non_host_frame_zero_and_stale_owner_are_rejected_before_consumption() {
    let (mail, mut host, mut b, mut c) = room();
    ready(&mut host, &mut b, &mut c);
    let packet = net::Packet::Frame {
        seq: 0,
        entries: vec![(0, setup().encode())],
    }
    .encode();
    mail.borrow_mut()
        .entry(peer(200))
        .or_default()
        .push_back((peer(300), packet));
    assert!(receive(&mut b, 200).is_none());
    assert_eq!(b.expect_seq(), 0);
    commit(&mut host, &setup());
    assert!(Started::poll(&mut b, 900, 300, 200, &mut [0; 4096]).is_err());
    assert_eq!(b.expect_seq(), 0);
    b.retarget_host(peer(300));
    assert!(Started::poll(&mut b, 900, 300, 200, &mut [0; 4096])
        .unwrap()
        .is_none());
    assert_eq!(b.expect_seq(), 0);
}
