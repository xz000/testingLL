//! 帧同步网络层（阶段 3）。
//!
//! 设计要点（已与 PLAN 对齐）：
//! - **运输无关**：`Transport` trait 抽象 send/recv 字节与端点；本地用 `StdUdpTransport`(std UDP)，
//!   将来接 Steamworks 可换 `SteamTransport` 而网络逻辑（帧同步/编解码/合帧）不动。
//! - **分层**：`proto`（包格式与编解码）+ `handshake`（建连/READY/GO）+ `lockstep`（帧同步状态机）。
//!   帧同步模型：host（同时当一个玩家）+ clients。每个玩家各持完整 `World`；
//!   host 每 tick 收齐各 client 输入（必须收齐，缺一不推帧），汇成带 `seq` 的帧广播；
//!   各端以收到 `seq` 帧为推进锚点喂本地 `World` 确定性回放 → 各端逐位一致。
//! - **统一起始**：`handshake` 建连；host 收齐输入即产首帧（首帧＝统一起始），丢帧由 lockstep 补发。
//!
//! 本模块只依赖 std UDP + `game_core`，不依赖 ggez，故可无头单测。
//! （注：旧的 `session.rs` 合并了建连与每帧收发、且无丢帧补偿，已由 handshake+lockstep 取代并移除。）

pub mod frame;
pub mod handshake;
pub mod lockstep;
pub mod proto;
pub mod transport;

pub use frame::{frame_packet, parse_frame, parse_up, up_packet};
pub use handshake::{ClientHandshake, HostHandshake};
pub use lockstep::{ClientLockstep, HostLockstep};
pub use proto::{FrameData, Packet, TAG_ACK, TAG_FRAME, TAG_GO, TAG_INPUT, TAG_JOIN, TAG_READY, TAG_REQ_FRAME};
pub use transport::{Peer, StdUdpTransport, Transport};

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io;
    use std::rc::Rc;
    use game_core::fix::{Fix64, Vec2};
    use game_core::netcode::{decode_player_input, encode_player_input};
    use game_core::player::Cmd;
    use game_core::skill::SkillId;
    use game_core::world::{PlayerInput, World};

    fn sample_input(pid: u8) -> PlayerInput {
        let f = |x: f64| Fix64::from_num(x);
        let mut p = PlayerInput {
            set_target: Some(Vec2::new(f(pid as f64), f(2.0))),
            cast: Some((SkillId::Rock, Some(Vec2::new(f(6.0), f(0.0))))),
            queued: vec![Cmd::Move(Vec2::new(f(4.0), f(0.0))), Cmd::Stop],
            clear_queue: false,
            stop_move: false,
            phoenix_order: false,
        };
        if pid % 2 == 0 {
            p.set_target = None;
            p.queued = vec![];
        }
        p
    }

    /// 端到端帧同步（底层 frame_packet/parse_frame 路径）：host + 2 client 用 raw 帧跑若干 tick，
    /// 验证封帧/解析本身能驱动两端 World 一致（不涉及 handshake/lockstep 层）。
    #[test]
    fn lockstep_over_udp_reaches_identical_worlds() {
        let (mut host, host_addr) = StdUdpTransport::bind_loopback().unwrap();
        let (mut c0, c0_addr) = StdUdpTransport::bind_loopback().unwrap();
        let (mut c1, c1_addr) = StdUdpTransport::bind_loopback().unwrap();

        let mut w0 = World::new(2, 7);
        let mut w1 = World::new(2, 7);
        let dt = Fix64::from_num(1.0 / 60.0);

        let mut port_to_player: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
        port_to_player.insert(c0_addr.port(), 0);
        port_to_player.insert(c1_addr.port(), 1);

        let mut rcv = [0u8; 4096];
        let mut seq = 0u64;
        for _tick in 0..30 {
            // (A) 各 client 上行
            for (t, paddr) in [(&mut c0, c0_addr), (&mut c1, c1_addr)] {
                let pi = sample_input(if paddr == c0_addr { 0 } else { 1 });
                let bytes = encode_player_input(&pi);
                let up = up_packet(if paddr == c0_addr { 0 } else { 1 }, &bytes);
                t.send_to(&up, &Peer::Udp(host_addr)).unwrap();
            }
            // (B) host 收齐并合帧
            let mut collected: Vec<(u8, Vec<u8>)> = Vec::new();
            while let Some((n, from)) = host.recv_from(&mut rcv).unwrap() {
                let a = match from {
                    Peer::Udp(a) => a,
                    Peer::Steam { .. } => continue, // 本测试只用 UDP，Steam 端点不出现。
                };
                let player = *port_to_player.get(&a.port()).unwrap();
                if let Some((pid, body)) = parse_up(&rcv[..n]) {
                    if pid == player {
                        collected.push((pid, body.to_vec()));
                    }
                }
            }
            if collected.len() < 2 {
                continue;
            }
            collected.sort_by_key(|(pid, _)| *pid);
            let refs: Vec<(u8, &[u8])> = collected.iter().map(|(p, b)| (*p, b.as_slice())).collect();
            let frame = frame_packet(seq, &refs);
            host.send_to(&frame, &Peer::Udp(c0_addr)).unwrap();
            host.send_to(&frame, &Peer::Udp(c1_addr)).unwrap();
            // (C) 各 client 收帧
            let mut w0_in = None;
            let mut w1_in = None;
            for (t, is_w0) in [((&mut c0), true), ((&mut c1), false)] {
                if let Some((n, _)) = t.recv_from(&mut rcv).unwrap() {
                    let (_, entries) = parse_frame(&rcv[..n]).unwrap();
                    let mut ins = vec![PlayerInput::default(); 2];
                    for (pid, body) in entries {
                        ins[pid as usize] = decode_player_input(body).unwrap();
                    }
                    if is_w0 {
                        w0_in = Some(ins);
                    } else {
                        w1_in = Some(ins);
                    }
                }
            }
            if let (Some(a), Some(b)) = (w0_in, w1_in) {
                w0.step(a, dt);
                w1.step(b, dt);
                seq += 1;
            }
        }
        assert_eq!(w0.players, w1.players, "两端 World 必须一致");
        assert_eq!(w0.arena_radius, w1.arena_radius);
    }

    #[test]
    fn frame_roundtrip() {
        let pi = sample_input(3);
        let enc = encode_player_input(&pi);
        let up = up_packet(3, &enc);
        let (idx, body) = parse_up(&up).unwrap();
        assert_eq!(idx, 3);
        let dec = decode_player_input(body).unwrap();
        assert_eq!(dec, pi);
    }

    #[test]
    fn frame_packet_roundtrip() {
        let e0 = encode_player_input(&sample_input(0));
        let e1 = encode_player_input(&sample_input(1));
        let entries: Vec<(u8, &[u8])> = vec![(0, &e0), (1, &e1)];
        let p = frame_packet(42, &entries);
        let (seq, parsed) = parse_frame(&p).unwrap();
        assert_eq!(seq, 42);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, 0);
        assert_eq!(parsed[1].0, 1);
        let d0 = decode_player_input(parsed[0].1).unwrap();
        let d1 = decode_player_input(parsed[1].1).unwrap();
        assert_eq!(d0, sample_input(0));
        assert_eq!(d1, sample_input(1));
    }

    /// 假想 Steam 传输：以 `Peer::Steam{ id, .. }` 为端点的内存邮箱。投递时记录来源 id。
    /// 目的：证明 lockstep/握手逻辑只按 `Peer` 判等/转发，换 `SteamTransport` 时上层零改动。
    struct FakeSteamTransport {
        myself: u64,
        mail: Rc<RefCell<std::collections::HashMap<u64, std::collections::VecDeque<(u64, Vec<u8>)>>>>,
    }

    impl Transport for FakeSteamTransport {
        fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> {
            // 只投递到 Steam 端点（本测试不用 UDP）。来源为本端自身。
            if let Peer::Steam { id, .. } = peer {
                self.mail.borrow_mut().entry(*id).or_default().push_back((self.myself, buf.to_vec()));
                Ok(buf.len())
            } else {
                Err(io::Error::other("unexpected Peer for fake steam transport"))
            }
        }
        fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
            let popped = self.mail.borrow_mut().get_mut(&self.myself).and_then(|q| q.pop_front());
            if let Some((src_id, bytes)) = popped {
                if bytes.len() <= buf.len() {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(Some((bytes.len(), Peer::Steam { id: src_id, conn: None })))
                } else {
                    Ok(None)
                }
            } else {
                Ok(None)
            }
        }
        fn local(&self) -> Peer {
            Peer::Steam { id: self.myself, conn: None }
        }
    }

    #[test]
    #[ignore = "audit: resync can consume the final frame without a later frame to expose the gap"]
    fn audit_resync_preserves_last_buffered_frame_without_successor() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world_ser::{pack_snapshot, world_to_bytes};
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let mut host = FakeSteamTransport { myself: 200, mail: mail.clone() };
        let mut cli = ClientLockstep::new(
            FakeSteamTransport { myself: 300, mail }, 2, Peer::Steam { id: 200, conn: None });
        let destination = Peer::Steam { id: 300, conn: None };
        let world = World::new(3, 21);
        let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        let snapshot = pack_snapshot(&world_to_bytes(&world), &meta);
        let input = encode_player_input(&PlayerInput::default());
        for packet in [
            Packet::Snapshot { world_bytes: snapshot, seq: 80, your_index: 2 },
            Packet::Frame { seq: 80, entries: vec![(0, input.clone()), (1, input.clone()), (2, input)] },
            Packet::Resync { seq: 80 },
        ] {
            host.send_to(&packet.encode(), &destination).unwrap();
        }
        let mut rcv = vec![0u8; 65536];
        assert_eq!(cli.recv_snapshot(&mut rcv).unwrap().unwrap().1, 80);
        assert!(cli.apply_resync(&mut rcv).unwrap());
        assert_eq!(cli.expect_seq(), 80);
        let requests = cli.frame_requests_sent();
        for _ in 0..30 { let _ = cli.step_frame(&mut rcv).unwrap(); }
        assert_eq!(cli.frame_requests_sent(), requests, "an empty pending queue does not request the expected frame");
        assert_eq!(cli.expect_seq(), 81,
            "AUDIT_FINAL_FRAME_RESYNC: frame 80 was consumed while scanning for Resync and no successor exposed the gap");
    }

    #[test]
    #[ignore = "audit: another peer's reconnect broadcasts resync after a frame"]
    fn audit_other_peer_reconnect_discards_final_frame() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world_ser::{pack_snapshot, world_to_bytes};
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let peer = |id| Peer::Steam { id, conn: None };
        let source = ClientLockstep::new(
            FakeSteamTransport { myself: 200, mail: mail.clone() }, 1, peer(900));
        let mut slow = ClientLockstep::new(
            FakeSteamTransport { myself: 300, mail: mail.clone() }, 2, peer(200));
        let mut other = FakeSteamTransport { myself: 100, mail };
        let mut world = World::new(3, 21);
        world.obstacles.clear();
        world.ice.clear();
        world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
        world.players[2].pos = Vec2::new(Fix64::from_num(-1800), Fix64::ZERO);
        world.players[1].hp = Fix64::from_num(0.05);
        world.players[2].hp = Fix64::from_num(0.05);
        assert!(!world.round_over());
        let snapshot = pack_snapshot(&world_to_bytes(&world),
            &MatchState::new(MatchConfig::default(), &[0, 1, 2], 8));
        let mut host = HostLockstep::takeover(source, 1, 3,
            vec![0, 2], vec![Some(peer(100)), Some(peer(300))], vec![false, false],
            vec![Some(100), Some(300)], Some((snapshot.clone(), 80)));
        host.broadcast_snapshot(snapshot, 80, 0xff);
        slow.send_input(&encode_player_input(&PlayerInput::default())).unwrap();
        let mut rcv = vec![0u8; 65536];
        host.poll(&mut rcv);
        host.set_local_input(Some(encode_player_input(&PlayerInput::default())));
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, 80);
        let mut sim_inputs = vec![PlayerInput::default(); 3];
        for (id, bytes) in frame { sim_inputs[id as usize] = decode_player_input(&bytes).unwrap(); }
        world.step(sim_inputs, Fix64::from_num(1.0 / 60.0));
        assert!(world.round_over(), "frame 80 ends the controlled round");
        other.send_to(&Packet::ReconnectReq { identity: 100, last_known_seq: 80 }.encode(), &peer(200)).unwrap();
        host.poll(&mut rcv);
        let (_, seq, index) = slow.rejoin_step(&mut rcv, 300, 0, 15).unwrap().expect("broadcast snapshot");
        assert_eq!((seq, index), (80, 0xff));
        assert!(slow.apply_resync(&mut rcv).unwrap());
        // The slow player's own request arrives after it has already left
        // the handshake. Normal frame polling handles the later reply.
        host.poll(&mut rcv);
        let requests = slow.frame_requests_sent();
        for _ in 0..30 { let _ = slow.step_frame(&mut rcv).unwrap(); }
        assert_eq!(slow.frame_requests_sent(), requests);
        assert_eq!(slow.expect_seq(), 81,
            "AUDIT_OTHER_RECONNECT_FINAL_FRAME: another peer caused resync to discard the final frame");
    }

    #[test]
    fn takeover_slow_peer_can_resume_from_snapshot_baseline() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let peer = |id| Peer::Steam { id, conn: None };
        let new_host_client = ClientLockstep::new(
            FakeSteamTransport { myself: 200, mail: mail.clone() }, 1, peer(100));
        let mut slow = ClientLockstep::new(
            FakeSteamTransport { myself: 300, mail: mail.clone() }, 2, peer(200));
        let mut world = World::new(3, 21);
        world.obstacles.clear();
        let dt = Fix64::from_num(1.0 / 60.0);
        for _ in 0..80 { world.step(vec![PlayerInput::default(); 3], dt); }
        let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        let snapshot = pack_snapshot(&world_to_bytes(&world), &meta);
        let mut host = HostLockstep::takeover(new_host_client, 1, 3,
            vec![0, 2], vec![None, Some(peer(300))], vec![true, false],
            vec![Some(100), Some(300)], Some((snapshot.clone(), 80)));
        assert_eq!(host.next_seq(), 80);
        slow.set_start_seq(79);
        let mut rcv = vec![0u8; 65536];
        let input = encode_player_input(&PlayerInput::default());
        slow.send_input(&input).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(input));
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, 80);
        assert!(slow.step_frame(&mut rcv).unwrap().is_none());
        assert_eq!(slow.expect_seq(), 79);
        host.poll(&mut rcv);
        assert!(slow.step_frame(&mut rcv).unwrap().is_none(),
            "new host has no pre-takeover frame 79 to retransmit");
        // Controlled recovery: deliver the selected valid snapshot and matching
        // Resync as two packets, as the reconnect path expects.
        slow.send_reconnect_req(300).unwrap();
        host.poll(&mut rcv);
        let (bytes, baseline, _) = slow.recv_snapshot(&mut rcv).unwrap().expect("reconnect snapshot");
        assert_eq!(baseline, 80);
        let (mut recovered, _) = snapshot_from_bytes(&bytes).unwrap();
        assert!(slow.apply_resync(&mut rcv).unwrap());
        assert_eq!(slow.expect_seq(), baseline);
        // Frame 80 was cleared by resync, so a later frame exposes the gap
        // and the new host must retransmit frame 80 from its own buffer.
        host.set_local_input(Some(encode_player_input(&PlayerInput::default())));
        let (_, next) = host.try_emit().unwrap();
        assert!(slow.step_frame(&mut rcv).unwrap().is_none());
        host.poll(&mut rcv);
        let replay = slow.step_frame(&mut rcv).unwrap().expect("retransmitted frame 80");
        let decode = |entries: FrameData| {
            let mut inputs = vec![PlayerInput::default(); 3];
            for (id, bytes) in entries { inputs[id as usize] = decode_player_input(&bytes).unwrap(); }
            inputs
        };
        world.step(decode(frame), dt);
        recovered.step(decode(replay), dt);
        assert_eq!(world_to_bytes(&world), world_to_bytes(&recovered));
        world.step(decode(next), dt);
        recovered.step(decode(slow.step_frame(&mut rcv).unwrap().unwrap()), dt);
        assert_eq!(world_to_bytes(&world), world_to_bytes(&recovered));
    }

    #[test]
    fn three_steam_peers_match_worlds_with_missing_input() {
        use game_core::world_ser::state_hash;
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let peer = |id| Peer::Steam { id, conn: None };
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 3, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut a = ClientLockstep::new(FakeSteamTransport { myself: 200, mail: mail.clone() }, 1, peer(100));
        let mut b = ClientLockstep::new(FakeSteamTransport { myself: 300, mail }, 2, peer(100));
        let mut worlds = [World::new(3, 55), World::new(3, 55), World::new(3, 55)];
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rcv = [0u8; 8192];
        for tick in 0..300u32 {
            let input = |player: u32| PlayerInput {
                set_target: Some(Vec2::new(Fix64::from_num(((tick / 30 + player) % 7) as i32 * 50), Fix64::from_num((player as i32 - 1) * 75))),
                ..Default::default()
            };
            a.send_input(&encode_player_input(&input(1))).unwrap();
            if !(100..130).contains(&tick) { b.send_input(&encode_player_input(&input(2))).unwrap(); }
            host.poll(&mut rcv);
            host.set_local_input(Some(encode_player_input(&input(0))));
            let (seq, frame) = host.try_emit().expect("host emits even when a client is silent");
            let frames = [frame, a.step_frame(&mut rcv).unwrap().expect("client A frame"), b.step_frame(&mut rcv).unwrap().expect("client B frame")];
            for (world, entries) in worlds.iter_mut().zip(frames) {
                let mut inputs = vec![PlayerInput::default(); 3];
                for (idx, bytes) in entries { inputs[idx as usize] = decode_player_input(&bytes).unwrap(); }
                world.step(inputs, dt);
            }
            assert_eq!(a.expect_seq(), seq + 1);
            assert_eq!(b.expect_seq(), seq + 1);
            if tick % 30 == 29 {
                assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "client A diverged at tick {tick}");
                assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[2]), "client B diverged at tick {tick}");
            }
        }
    }

    /// Steam-向前证明：host + client 用 `Peer::Steam` 端点跑 HostLockstep/ClientLockstep，
    /// 两端按序推进、逐位一致 —— 说明“换 Transport 底层（UDP→Steam）不动 lockstep 逻辑”。
    #[test]
    fn lockstep_over_steam_peers_preserves_determinism() {
        let mail: Rc<RefCell<std::collections::HashMap<u64, std::collections::VecDeque<(u64, Vec<u8>)>>>> =
            Rc::new(RefCell::new(std::collections::HashMap::new()));

        let host_id = 100u64; // 假想 host 的 SteamID
        let cli_id = 200u64; // 假想 client 的 SteamID
        let h_local = Peer::Steam { id: host_id, conn: None };

        let mut host = HostLockstep::new(FakeSteamTransport { myself: host_id, mail: mail.clone() }, 2, true); // host=0+client1
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut cli = ClientLockstep::new(FakeSteamTransport { myself: cli_id, mail: mail.clone() }, 1, h_local);
        let mut whost = World::new(2, 55);
        let mut wcli = World::new(2, 55);
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rcv = [0u8; 8192];

        for i in 0..20u8 {
            let inp = encode_player_input(&sample_input(i));
            cli.send_input(&inp).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(encode_player_input(&sample_input(i))));
            if let Some((_, frame)) = host.try_emit() {
                let mut ins = vec![PlayerInput::default(); 2];
                for (idx, b) in &frame {
                    ins[*idx as usize] = decode_player_input(b).unwrap();
                }
                whost.step(ins, dt);
            }
            if let Some(ents) = cli.step_frame(&mut rcv).unwrap() {
                let mut ins = vec![PlayerInput::default(); 2];
                for (idx, b) in &ents {
                    ins[*idx as usize] = decode_player_input(b).unwrap();
                }
                wcli.step(ins, dt);
            }
        }
        // 让 client 追平 host 已产帧（收尾一次性 drain 到同一 seq），再比世界——证明同套帧输入下逐位一致。
        while cli.expect_seq() < host.next_seq() {
            if let Some(ents) = cli.step_frame(&mut rcv).unwrap() {
                let mut ins = vec![PlayerInput::default(); 2];
                for (idx, b) in &ents {
                    ins[*idx as usize] = decode_player_input(b).unwrap();
                }
                wcli.step(ins, dt);
            } else {
                break;
            }
        }
        // Steam 端点下 host 与 client 帧数对齐后世界应逐位一致。
        assert_eq!(host.next_seq(), cli.expect_seq(), "双方序列号应对齐");
        assert_eq!(whost.players, wcli.players, "Steam 端点下双方世界逐位一致");
        // 至少推进过多帧（防假绿）。
        assert!(host.next_seq() > 0, "应有产帧");
    }
}
