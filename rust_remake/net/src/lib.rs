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
    fn rejoin_repairs_terminal_frame_without_successor() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world_ser::{pack_snapshot, state_hash, world_to_bytes};

        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let transport = |myself| FakeSteamTransport { myself, mail: mail.clone() };
        let mut host = HostLockstep::new(transport(200), 2, true);
        let mut client = ClientLockstep::new(transport(300), 1, host.transport_ref().local());
        host.set_client_identities(&[Some(300)]);
        let mut authoritative = World::new(2, 21);
        authoritative.obstacles.clear();
        authoritative.players[1].pos.x = Fix64::from_num(1800);
        authoritative.players[1].hp = Fix64::from_num(0.05);
        let meta = MatchState::new(MatchConfig::default(), &[0, 1], 8);
        host.set_snapshot(pack_snapshot(&world_to_bytes(&authoritative), &meta), 0);

        let mut rcv = vec![0; 65536];
        let dt = Fix64::from_num(1.0 / 60.0);
        let input = encode_player_input(&PlayerInput::default());
        client.send_input(&input).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(input));
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, 0);
        authoritative.step(vec![PlayerInput::default(); 2], dt);
        assert!(authoritative.round_over(), "fixture must end the round in frame 0");
        assert!(client.pump_frames(&mut rcv).unwrap());
        assert_eq!(client.pending_len(), 1);

        assert!(client.rejoin_world_step(&mut rcv, 300, 0, 15).unwrap().is_none());
        host.poll(&mut rcv);
        let recovered = client.recv_rejoined_world(&mut rcv, true).unwrap().unwrap();
        assert_eq!((recovered.seq, recovered.index), (seq, 1));
        assert!(!recovered.world.round_over(), "snapshot predates the final frame");
        assert_eq!(client.pending_len(), 0, "pre-Resync frames cannot supply the new baseline");
        assert_eq!(client.frame_requests_sent(), 1);
        assert!(client.step_frame(&mut rcv).unwrap().is_none());
        assert_eq!(client.expect_seq(), seq);

        // Only the host's cache can supply the frame. The test never emits seq 1.
        host.poll(&mut rcv);
        let replay = client.step_frame(&mut rcv).unwrap().expect("cached terminal frame");
        assert_eq!(replay, frame);
        let mut inputs = vec![PlayerInput::default(); 2];
        for (slot, bytes) in replay {
            inputs[usize::from(slot)] = decode_player_input(&bytes).unwrap();
        }
        let mut restored = recovered.world;
        restored.step(inputs, dt);
        assert!(restored.round_over());
        assert_eq!(state_hash(&restored), state_hash(&authoritative));
        assert_eq!(client.expect_seq(), 1);
        assert_eq!(host.next_seq(), 1);
        assert!(client.step_frame(&mut rcv).unwrap().is_none());
        assert_eq!(client.frame_requests_sent(), 1);
    }

    #[test]
    fn another_peers_rejoin_keeps_online_clients_terminal_frame() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world_ser::{pack_snapshot, state_hash, world_to_bytes};

        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let peer = |id| Peer::Steam { id, conn: None };
        let transport = |myself| FakeSteamTransport { myself, mail: mail.clone() };
        let mut host = HostLockstep::new(transport(200), 3, true);
        let mut rejoining = ClientLockstep::new(transport(100), 1, peer(200));
        let mut online = ClientLockstep::new(transport(300), 2, peer(200));
        host.set_client_identities(&[Some(100), Some(300)]);

        let mut authoritative = World::new(3, 21);
        authoritative.obstacles.clear();
        authoritative.players[1].pos.x = Fix64::from_num(1800);
        authoritative.players[2].pos.x = Fix64::from_num(-1800);
        authoritative.players[1].hp = Fix64::from_num(0.05);
        authoritative.players[2].hp = Fix64::from_num(0.05);
        let mut client_world = authoritative.clone();
        let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        let snapshot = pack_snapshot(&world_to_bytes(&authoritative), &meta);
        let mut rcv = vec![0; 65536];
        let input = encode_player_input(&PlayerInput::default());
        rejoining.send_input(&input).unwrap();
        online.send_input(&input).unwrap();
        host.poll(&mut rcv);
        host.broadcast_snapshot(snapshot, 0, 0xff);
        host.set_local_input(Some(input));
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, 0);
        let dt = Fix64::from_num(1.0 / 60.0);
        authoritative.step(vec![PlayerInput::default(); 3], dt);
        assert!(authoritative.round_over(), "fixture must end the round in frame 0");

        host.mark_dropped(1);
        assert!(rejoining.rejoin_world_step(&mut rcv, 100, 0, 15).unwrap().is_none());
        host.poll(&mut rcv);
        let recovered = rejoining.recv_rejoined_world(&mut rcv, true).unwrap().unwrap();
        assert_eq!((recovered.seq, recovered.index), (seq, 1));

        // This client's mailbox already holds the periodic snapshot and final
        // frame. A peer's recovery reply must neither replace its World nor
        // discard the frame. Do not service any ReqFrame from the host cache.
        assert!(online.recv_rejoined_world(&mut rcv, true).unwrap().is_none());
        assert!(!online.apply_resync(&mut rcv).unwrap());
        let replay = online.step_frame(&mut rcv).unwrap().expect("original terminal frame");
        assert_eq!(replay, frame);
        let mut inputs = vec![PlayerInput::default(); 3];
        for (slot, bytes) in replay {
            inputs[usize::from(slot)] = decode_player_input(&bytes).unwrap();
        }
        client_world.step(inputs, dt);
        assert!(client_world.round_over());
        assert_eq!(state_hash(&client_world), state_hash(&authoritative));
        assert_eq!(online.expect_seq(), 1);
        assert_eq!(host.next_seq(), 1);
        assert!(online.step_frame(&mut rcv).unwrap().is_none());
        assert_eq!(online.frame_requests_sent(), 0);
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
    #[ignore = "audit: sparse lobby slots can apply one player's purchase to another world profile"]
    fn audit_sparse_three_player_learning_purchase_owner() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 4, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut buyer = ClientLockstep::new(
            FakeSteamTransport { myself: 300, mail: mail.clone() }, 2, Peer::Steam { id: 100, conn: None });
        let mut third = ClientLockstep::new(
            FakeSteamTransport { myself: 400, mail }, 3, Peer::Steam { id: 100, conn: None });
        assert!(host.set_participants(&[false, true, true]));
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        meta.begin_first_round_config();
        let clean = meta.clone();
        let mut local = meta.profiles[1].clone();
        assert!(local.buy_item(ItemId::Boots1));
        assert_eq!(local.gold, 15);
        buyer.send_cfg(&PlayerConfig::from_profile(&local).encode()).unwrap();
        let mut rcv = [0u8; 8192];
        host.poll(&mut rcv);
        let updates = host.drain_new_cfgs();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, 2, "learning update currently uses original lobby slot");
        // Mirrors Game::apply_player_cfgs, which finds profiles by player_id.
        for (id, bytes) in updates {
            let profile = meta.profiles.iter_mut().find(|p| p.player_id == id as u32).unwrap();
            PlayerConfig::decode(&bytes).unwrap().apply_to(profile);
        }
        // Learning broadcasts a World+Meta snapshot after applying an update.
        let bytes = pack_snapshot(&world_to_bytes(&World::new(3, 21)), &meta);
        host.broadcast_snapshot(bytes, 42, 0xff);
        assert!(buyer.pump_learning(&mut rcv).unwrap());
        let (cached, cached_seq) = buyer.cached_snapshot().unwrap();
        assert_eq!(cached_seq, 42);
        let (_, snapshot_meta) = snapshot_from_bytes(&cached).unwrap();
        assert_eq!((snapshot_meta.profiles[1].gold, snapshot_meta.profiles[2].gold), (20, 15));
        // If both clients later send their own correct final profiles, the
        // normal collection remaps original slots 2 and 3 to world 1 and 2.
        host.set_local_cfg(PlayerConfig::from_profile(&clean.profiles[0]).encode());
        third.send_cfg(&PlayerConfig::from_profile(&clean.profiles[2]).encode()).unwrap();
        host.poll(&mut rcv);
        let all = host.collect_cfgs().expect("all active players have supplied a config");
        let mapped = |id| PlayerConfig::decode(&all.iter().find(|(slot, _)| *slot == id).unwrap().1).unwrap();
        assert_eq!(mapped(1), PlayerConfig::from_profile(&local));
        assert_eq!(mapped(2), PlayerConfig::from_profile(&clean.profiles[2]));
        let mut takeover = HostLockstep::takeover(buyer, 1, 3, vec![0, 2],
            vec![None, Some(Peer::Steam { id: 400, conn: None })],
            vec![true, false], vec![Some(100), Some(400)], None);
        let (selected, selected_seq) = takeover.current_snapshot().unwrap();
        assert_eq!(*selected_seq, 42);
        let (_, takeover_meta) = snapshot_from_bytes(selected).unwrap();
        assert_eq!((takeover_meta.profiles[1].gold, takeover_meta.profiles[2].gold), (20, 15));
        // The new host starts with the selected snapshot. The remaining
        // client requests and receives that snapshot through the normal
        // network reconnect exchange.
        takeover.set_local_cfg(PlayerConfig::from_profile(&takeover_meta.profiles[1]).encode());
        third.retarget_host(Peer::Steam { id: 300, conn: None });
        third.set_my_index(2);
        third.send_reconnect_req(400).unwrap();
        takeover.poll(&mut rcv);
        let (received, seq, index) = third.recv_snapshot(&mut rcv).unwrap().expect("targeted snapshot");
        assert_eq!((seq, index), (42, 2));
        assert!(third.apply_resync(&mut rcv).unwrap());
        let (_, third_meta) = snapshot_from_bytes(&received).unwrap();
        assert_eq!((third_meta.profiles[1].gold, third_meta.profiles[2].gold), (20, 15));
        third.send_cfg(&PlayerConfig::from_profile(&third_meta.profiles[2]).encode()).unwrap();
        takeover.poll(&mut rcv);
        let after_restore = takeover.collect_cfgs().expect("remaining players supplied restored configs");
        let restored_cfg = |id| PlayerConfig::decode(&after_restore.iter().find(|(slot, _)| *slot == id).unwrap().1).unwrap();
        assert!(!restored_cfg(1).items.contains(&ItemId::Boots1));
        assert!(restored_cfg(2).items.contains(&ItemId::Boots1));
        assert_eq!((restored_cfg(1).gold, restored_cfg(2).gold), (20, 15));
        eprintln!("world player 1: gold={}, items={:?}; world player 2: gold={}, items={:?}",
            meta.profiles[1].gold, meta.profiles[1].items, meta.profiles[2].gold, meta.profiles[2].items);
        assert_eq!((meta.profiles[1].gold, meta.profiles[2].gold), (15, 20),
            "AUDIT_SPARSE_PURCHASE_OWNER: original slot 2 belongs to world player 1");
    }

    #[test]
    #[ignore = "audit: a buffered frame after round end may be applied to the next round"]
    fn audit_extra_old_round_frame_not_applied_after_config_sync() {
        use game_core::meta::PlayerProfile;
        use game_core::progress::PlayerConfig;
        use game_core::world_ser::state_hash;
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 2, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut cli = ClientLockstep::new(FakeSteamTransport { myself: 200, mail }, 1, Peer::Steam { id: 100, conn: None });
        let mut worlds = [World::new(2, 21), World::new(2, 21)];
        for w in &mut worlds {
            w.obstacles.clear();
            w.players[0].pos = Vec2::ZERO;
            w.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            w.players[1].hp = Fix64::from_num(1);
        }
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rcv = [0u8; 8192];
        let decode = |entries: FrameData| {
            let mut out = vec![PlayerInput::default(); 2];
            for (idx, bytes) in entries { out[idx as usize] = decode_player_input(&bytes).unwrap(); }
            out
        };
        let mut ended = false;
        for _ in 0..600 {
            cli.send_input(&encode_player_input(&PlayerInput::default())).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(encode_player_input(&PlayerInput::default())));
            let (_, frame) = host.try_emit().unwrap();
            worlds[0].step(decode(frame), dt);
            if worlds[0].round_over() {
                // The host has another funded tick in this update and checks round_over only afterwards.
                let old = PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(1000), Fix64::ZERO)), ..Default::default() };
                host.set_local_input(Some(encode_player_input(&old)));
                let (_, extra) = host.try_emit().unwrap();
                worlds[0].step(decode(extra), dt);
                let first = cli.step_frame(&mut rcv).unwrap().expect("round-ending frame");
                worlds[1].step(decode(first), dt);
                assert!(worlds[1].round_over());
                assert_eq!(cli.expect_seq() + 1, host.next_seq());
                ended = true;
                break;
            }
            let frame = cli.step_frame(&mut rcv).unwrap().expect("client frame");
            worlds[1].step(decode(frame), dt);
        }
        assert!(ended);
        // Both peers complete config sync; the client's already-buffered frame is not cleared.
        host.set_local_cfg(PlayerConfig::from_profile(&PlayerProfile::new(0, 8)).encode());
        cli.send_cfg(&PlayerConfig::from_profile(&PlayerProfile::new(1, 8)).encode()).unwrap();
        host.poll(&mut rcv);
        let all = host.collect_cfgs().expect("config collected");
        host.broadcast_cfgs(&all);
        assert!(cli.recv_cfg_all(&mut rcv).unwrap().is_some());
        for world in &mut worlds { world.round_number = 2; world.reset_round(); }
        assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "reset should establish same baseline");
        let next = PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(-1000), Fix64::ZERO)), ..Default::default() };
        host.set_local_input(Some(encode_player_input(&next)));
        let (new_seq, frame) = host.try_emit().unwrap();
        worlds[0].step(decode(frame), dt);
        let stale = cli.step_frame(&mut rcv).unwrap().expect("client takes pending frame");
        let consumed_seq = cli.expect_seq() - 1;
        worlds[1].step(decode(stale), dt);
        assert_eq!(consumed_seq + 1, new_seq, "client consumed the earlier round's frame");
        assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "AUDIT_OLD_FRAME_NEXT_ROUND: buffered old-round input affected the new round");
    }

    #[test]
    #[ignore = "audit: a frame discarded during learning may be retransmitted into the next round"]
    fn audit_learning_dropped_old_frame_retransmitted_after_config_sync() {
        use game_core::meta::PlayerProfile;
        use game_core::progress::PlayerConfig;
        use game_core::world_ser::state_hash;
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 2, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut cli = ClientLockstep::new(FakeSteamTransport { myself: 200, mail }, 1, Peer::Steam { id: 100, conn: None });
        let mut worlds = [World::new(2, 21), World::new(2, 21)];
        for w in &mut worlds {
            w.obstacles.clear();
            w.players[0].pos = Vec2::ZERO;
            w.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            w.players[1].hp = Fix64::from_num(1);
        }
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rcv = [0u8; 8192];
        let decode = |entries: FrameData| {
            let mut out = vec![PlayerInput::default(); 2];
            for (idx, bytes) in entries { out[idx as usize] = decode_player_input(&bytes).unwrap(); }
            out
        };
        let mut missing_seq = None;
        for _ in 0..600 {
            cli.send_input(&encode_player_input(&PlayerInput::default())).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(encode_player_input(&PlayerInput::default())));
            let (_, frame) = host.try_emit().unwrap();
            worlds[0].step(decode(frame), dt);
            let frame = cli.step_frame(&mut rcv).unwrap().expect("client frame");
            worlds[1].step(decode(frame), dt);
            if worlds[0].round_over() {
                assert!(worlds[1].round_over());
                let old = PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(1000), Fix64::ZERO)), ..Default::default() };
                host.set_local_input(Some(encode_player_input(&old)));
                let (seq, extra) = host.try_emit().unwrap();
                worlds[0].step(decode(extra), dt);
                assert!(cli.pump_learning(&mut rcv).unwrap());
                assert_eq!(cli.pending_len(), 0, "learning discards the old frame");
                assert_eq!(cli.expect_seq(), seq, "discarding does not advance the sequence");
                missing_seq = Some(seq);
                break;
            }
        }
        let missing_seq = missing_seq.expect("round ended");
        host.set_local_cfg(PlayerConfig::from_profile(&PlayerProfile::new(0, 8)).encode());
        cli.send_cfg(&PlayerConfig::from_profile(&PlayerProfile::new(1, 8)).encode()).unwrap();
        host.poll(&mut rcv);
        let all = host.collect_cfgs().expect("config collected");
        host.broadcast_cfgs(&all);
        assert!(cli.recv_cfg_all(&mut rcv).unwrap().is_some());
        for world in &mut worlds { world.round_number = 2; world.reset_round(); }
        assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "reset should establish same baseline");
        let next = PlayerInput { set_target: Some(Vec2::new(Fix64::from_num(-1000), Fix64::ZERO)), ..Default::default() };
        host.set_local_input(Some(encode_player_input(&next)));
        let (new_seq, frame) = host.try_emit().unwrap();
        worlds[0].step(decode(frame), dt);
        let requests = cli.frame_requests_sent();
        assert!(cli.step_frame(&mut rcv).unwrap().is_none(), "new frame exposes the sequence gap");
        assert_eq!(cli.frame_requests_sent(), requests + 1);
        host.poll(&mut rcv);
        let stale = cli.step_frame(&mut rcv).unwrap().expect("host retransmits the missing frame");
        assert_eq!(cli.expect_seq() - 1, missing_seq);
        assert_eq!(new_seq, missing_seq + 1);
        worlds[1].step(decode(stale), dt);
        assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "AUDIT_LEARNING_DROPPED_OLD_FRAME: retransmitted old-round input affected the new round");
    }

    #[test]
    #[ignore = "audit: different round-ending frame groups may settle different winners and scores"]
    fn audit_extra_round_frame_changes_settlement_and_score_survives_config_sync() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 2, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut cli = ClientLockstep::new(FakeSteamTransport { myself: 200, mail }, 1, Peer::Steam { id: 100, conn: None });
        let mut worlds = [World::new(2, 21), World::new(2, 21)];
        for world in &mut worlds {
            world.obstacles.clear();
            world.ice.clear();
            world.players[0].pos = Vec2::new(Fix64::from_num(-1800), Fix64::ZERO);
            world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            world.players[0].hp = Fix64::from_num(0.25);
            world.players[1].hp = Fix64::from_num(0.1);
        }
        let mut metas = [MatchState::new(MatchConfig::default(), &[0, 1], 8), MatchState::new(MatchConfig::default(), &[0, 1], 8)];
        for meta in &mut metas { meta.enter_first_round(); }
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rcv = [0u8; 8192];
        let decode = |entries: FrameData| {
            let mut out = vec![PlayerInput::default(); 2];
            for (idx, bytes) in entries { out[idx as usize] = decode_player_input(&bytes).unwrap(); }
            out
        };
        cli.send_input(&encode_player_input(&PlayerInput::default())).unwrap();
        host.poll(&mut rcv);
        for tick in 0..2 {
            host.set_local_input(Some(encode_player_input(&PlayerInput::default())));
            let (_, frame) = host.try_emit().unwrap();
            worlds[0].step(decode(frame), dt);
            assert!(worlds[0].round_over());
            assert_eq!(worlds[0].alive_count(), 1 - tick);
        }
        let frame = cli.step_frame(&mut rcv).unwrap().expect("client consumes only the first frame before settlement");
        worlds[1].step(decode(frame), dt);
        assert_eq!(worlds[0].round_winners(), Vec::<u32>::new());
        assert_eq!(worlds[1].round_winners(), vec![0]);
        for (world, meta) in worlds.iter().zip(metas.iter_mut()) {
            for winner in world.round_winners() { meta.register_round_win(winner); }
            meta.finish_round(world.placement());
        }
        assert_eq!(metas[0].profiles[0].score, 0);
        assert!(metas[1].profiles[0].score > 0);
        host.set_local_cfg(PlayerConfig::from_profile(&metas[0].profiles[0]).encode());
        cli.send_cfg(&PlayerConfig::from_profile(&metas[1].profiles[1]).encode()).unwrap();
        host.poll(&mut rcv);
        let all = host.collect_cfgs().expect("config collected");
        host.broadcast_cfgs(&all);
        let (received, _) = cli.recv_cfg_all(&mut rcv).unwrap().expect("client receives configs");
        for meta in &mut metas {
            for (index, bytes) in &received {
                PlayerConfig::decode(bytes).unwrap().apply_to(&mut meta.profiles[*index as usize]);
            }
        }
        assert_eq!(metas[0].profiles[0].score, metas[1].profiles[0].score, "AUDIT_ROUND_SETTLEMENT_SCORE: config sync does not reconcile differing round scores");
    }

    #[test]
    #[ignore = "audit: three-player round can settle different scores when update groups differ"]
    fn audit_three_peer_round_boundary_score_diverges_after_config_sync() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, state_hash, world_to_bytes};

        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 3, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let host_peer = Peer::Steam { id: 100, conn: None };
        let mut a = ClientLockstep::new(FakeSteamTransport { myself: 200, mail: mail.clone() }, 1, host_peer);
        let mut b = ClientLockstep::new(FakeSteamTransport { myself: 300, mail }, 2, host_peer);
        let mut worlds = [World::new(3, 21), World::new(3, 21), World::new(3, 21)];
        let mut metas = [
            MatchState::new(MatchConfig::default(), &[0, 1, 2], 8),
            MatchState::new(MatchConfig::default(), &[0, 1, 2], 8),
            MatchState::new(MatchConfig::default(), &[0, 1, 2], 8),
        ];
        for meta in &mut metas { meta.enter_first_round(); }
        for world in &mut worlds {
            world.obstacles.clear();
            world.ice.clear();
            world.players[0].pos = Vec2::ZERO;
            world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
            world.players[2].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            world.players[2].hp = Fix64::from_num(0.1);
        }
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rcv = [0u8; 8192];
        let decode = |entries: FrameData| {
            let mut inputs = vec![PlayerInput::default(); 3];
            for (idx, bytes) in entries { inputs[idx as usize] = decode_player_input(&bytes).unwrap(); }
            inputs
        };
        let empty = encode_player_input(&PlayerInput::default());
        a.send_input(&empty).unwrap();
        b.send_input(&empty).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(empty.clone()));
        let (_, frame) = host.try_emit().unwrap();
        worlds[0].step(decode(frame), dt);
        worlds[1].step(decode(a.step_frame(&mut rcv).unwrap().unwrap()), dt);
        worlds[2].step(decode(b.step_frame(&mut rcv).unwrap().unwrap()), dt);
        for world in &mut worlds {
            assert!(!world.players[2].alive && !world.round_over(), "first death leaves two opponents alive");
            // Controlled setup: the remaining two die on consecutive frames.
            world.players[0].pos = Vec2::new(Fix64::from_num(-1800), Fix64::ZERO);
            world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            world.players[0].hp = Fix64::from_num(0.25);
            world.players[1].hp = Fix64::from_num(0.1);
        }
        let mut host_at_end_frame = None;
        for tick in 0..2 {
            host.set_local_input(Some(empty.clone()));
            let (_, frame) = host.try_emit().unwrap();
            worlds[0].step(decode(frame), dt);
            assert!(worlds[0].round_over());
            assert_eq!(worlds[0].alive_count(), 1 - tick);
            if tick == 0 { host_at_end_frame = Some(worlds[0].clone()); }
        }
        worlds[1].step(decode(a.step_frame(&mut rcv).unwrap().unwrap()), dt);
        worlds[2].step(decode(b.step_frame(&mut rcv).unwrap().unwrap()), dt);
        // Positive control: at the same ending frame, the existing settlement inputs agree.
        let host_at_end_frame = host_at_end_frame.unwrap();
        assert_eq!(world_to_bytes(&host_at_end_frame), world_to_bytes(&worlds[1]));
        assert_eq!(world_to_bytes(&host_at_end_frame), world_to_bytes(&worlds[2]));
        let mut control_metas = metas.clone();
        for (world, meta) in [&host_at_end_frame, &worlds[1], &worlds[2]].into_iter().zip(control_metas.iter_mut()) {
            for winner in world.round_winners() { meta.register_round_win(winner); }
            meta.finish_round(world.placement());
        }
        let control_scores: Vec<_> = control_metas.iter().map(|m| m.profiles[0].score).collect();
        assert_eq!(control_scores, vec![1, 1, 1], "same ending frame should produce the same winner score");
        assert_eq!(worlds[0].round_winners(), Vec::<u32>::new());
        assert_eq!(worlds[1].round_winners(), vec![0]);
        assert_eq!(worlds[2].round_winners(), vec![0]);
        for (world, meta) in worlds.iter().zip(metas.iter_mut()) {
            for winner in world.round_winners() { meta.register_round_win(winner); }
            meta.finish_round(world.placement());
        }
        // The host eliminated A last, while both clients saw A survive. The
        // placement list, first-place counter and participation gold all agree.
        for meta in &metas {
            assert_eq!(meta.round_placements.as_slice(), &[vec![0, 1, 2]]);
            assert_eq!(meta.profiles[0].rounds_survived, 1);
            assert!(meta.profiles.iter().all(|p| p.gold == 30));
        }
        host.set_local_cfg(PlayerConfig::from_profile(&metas[0].profiles[0]).encode());
        a.send_cfg(&PlayerConfig::from_profile(&metas[1].profiles[1]).encode()).unwrap();
        b.send_cfg(&PlayerConfig::from_profile(&metas[2].profiles[2]).encode()).unwrap();
        host.poll(&mut rcv);
        let all = host.collect_cfgs().expect("three player configs collected");
        host.broadcast_cfgs(&all);
        let (a_cfgs, _) = a.recv_cfg_all(&mut rcv).unwrap().unwrap();
        let (b_cfgs, _) = b.recv_cfg_all(&mut rcv).unwrap().unwrap();
        for (meta, entries) in metas.iter_mut().zip([&all, &a_cfgs, &b_cfgs]) {
            for (idx, bytes) in entries {
                PlayerConfig::decode(bytes).unwrap().apply_to(&mut meta.profiles[*idx as usize]);
            }
        }
        let scores: Vec<_> = metas.iter().map(|m| m.profiles[0].score).collect();
        for world in &mut worlds { world.round_number = 2; world.reset_round(); }
        let hashes: Vec<_> = worlds.iter().map(state_hash).collect();
        assert_eq!(hashes, vec![hashes[0]; 3], "controlled reset should yield the same World hash");
        let host_world_bytes = world_to_bytes(&worlds[0]);
        let client_world_bytes = world_to_bytes(&worlds[1]);
        assert_eq!(host_world_bytes, client_world_bytes, "controlled reset should produce identical World bytes");
        let host_snapshot = pack_snapshot(&host_world_bytes, &metas[0]);
        let client_snapshot = pack_snapshot(&client_world_bytes, &metas[1]);
        assert_ne!(host_snapshot, client_snapshot, "full snapshots should retain the differing match state");
        let (_, restored_host_meta) = snapshot_from_bytes(&host_snapshot).unwrap();
        let (_, restored_client_meta) = snapshot_from_bytes(&client_snapshot).unwrap();
        assert_eq!(restored_host_meta.profiles[0].score, 0);
        assert_eq!(restored_client_meta.profiles[0].score, 1);
        assert_eq!(scores, vec![scores[0]; 3], "AUDIT_THREE_PEER_ROUND_SCORE: different update batches settled different winners and config sync did not reconcile scores");
    }

    #[test]
    #[ignore = "audit: deathmatch kill queue consumption may change a same-frame network hash"]
    fn audit_deathmatch_update_grouping_can_trigger_network_desync() {
        use game_core::world_ser::state_hash;
        let setup = || {
            let mut w = World::new(3, 990);
            w.configure_mode(2);
            w.obstacles.clear();
            w.players[0].pos = Vec2::ZERO;
            w.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
            w.players[1].hp = Fix64::from_num(5);
            w.players[2].pos = Vec2::new(Fix64::from_num(500), Fix64::ZERO);
            w
        };
        let dt = Fix64::from_num(1.0 / 60.0);
        let inputs = |tick: usize, cast_tick: usize| vec![PlayerInput { cast: if tick == cast_tick { Some((SkillId::S001, None)) } else { None }, ..Default::default() }, PlayerInput::default(), PlayerInput::default()];
        let mut dry = setup();
        let death_tick = (0..90).find(|tick| {
            dry.step(inputs(*tick, 0), dt);
            !dry.players[1].alive
        }).expect("expected an attributed kill");
        // Delay the cast so the kill falls just before a normal 30-frame checkpoint.
        let cast_tick = (28 + 30 - death_tick % 30) % 30;
        let expected_death_tick = death_tick + cast_tick;
        let mut frame_count = 0;
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let host_peer = Peer::Steam { id: 100, conn: None };
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 3, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut cli = ClientLockstep::new(FakeSteamTransport { myself: 200, mail: mail.clone() }, 1, host_peer);
        let mut other = ClientLockstep::new(FakeSteamTransport { myself: 300, mail }, 2, host_peer);
        let mut worlds = [setup(), setup()];
        let mut rcv = [0u8; 8192];
        for tick in 0..=expected_death_tick + 1 {
            let i = inputs(tick, cast_tick);
            cli.send_input(&encode_player_input(&i[1])).unwrap();
            other.send_input(&encode_player_input(&i[2])).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(encode_player_input(&i[0])));
            let (seq, frame) = host.try_emit().expect("host emits");
            let decode = |entries: FrameData| {
                let mut out = vec![PlayerInput::default(); 3];
                for (id, bytes) in entries { out[id as usize] = decode_player_input(&bytes).unwrap(); }
                out
            };
            worlds[0].step(decode(frame), dt);
            frame_count += 1;
            if frame_count % 30 == 0 { host.broadcast_state_hash(seq, state_hash(&worlds[0])); }
            let frame = cli.step_frame(&mut rcv).unwrap().expect("client receives frame");
            worlds[1].step(decode(frame), dt);
            let host_hash = cli.take_state_hash_for(seq);
            if tick == expected_death_tick {
                assert_eq!(frame_count % 30, 29);
                assert!(!worlds[0].round_over());
                assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]));
                assert_eq!(worlds[0].take_kills(), vec![(0, 1)]);
                // Client remains inside a multi-frame update and has not drained kills.
            } else if tick == expected_death_tick + 1 {
                assert_eq!(frame_count % 30, 0);
                let host_hash = host_hash.expect("checkpoint hash received before client comparison");
                assert_eq!(host_hash, state_hash(&worlds[1]), "AUDIT_STEAM_CHECKPOINT_EVENT_HASH: same authoritative frame should not differ because of per-update event draining");
            } else {
                assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]));
                assert!(worlds[0].take_kills().is_empty());
                assert!(worlds[1].take_kills().is_empty());
            }
        }
    }

    /// The host may collect an earlier learning update from an online player
    /// even though the player's final shop action succeeded before leaving Learning.
    #[test]
    #[ignore = "audit: a sale on the final learning update can be rolled back at kickoff"]
    fn audit_final_learning_sale_survives_config_collection() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::progress::PlayerConfig;

        fn kickoff(poll_after_sale: bool) -> Vec<(i32, bool, bool)> {
            let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
            let endpoint = |id| FakeSteamTransport { myself: id, mail: mail.clone() };
            let peer = Peer::Steam { id: 100, conn: None };
            let mut host = HostLockstep::new(endpoint(100), 3, true);
            host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
            let mut b = ClientLockstep::new(endpoint(200), 1, peer);
            let mut c = ClientLockstep::new(endpoint(300), 2, peer);
            let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
            meta.begin_first_round_config();
            let mut buf = [0u8; 8192];
            host.reset_cfgs();
            host.drain_cfg();
            host.set_local_cfg(PlayerConfig::from_profile(&meta.profiles[0]).encode());
            b.send_room_state(true, false, &[]).unwrap();
            c.send_room_state(true, false, &[]).unwrap();
            b.send_cfg(&PlayerConfig::from_profile(&meta.profiles[1]).encode()).unwrap();
            assert!(meta.profiles[2].buy_item(ItemId::Boots1));
            c.send_cfg(&PlayerConfig::from_profile(&meta.profiles[2]).encode()).unwrap();
            for _ in 0..15 {
                host.poll(&mut buf);
                assert!(host.all_cfgs());
            }
            // In both runs C sells on its last learning update. Only the
            // placement of the host's last inbox poll changes.
            if !poll_after_sale {
                host.poll(&mut buf);
                host.poll_cfg(&mut buf);
            }
            meta.learn_remaining = 0.01;
            assert_eq!(meta.phase, MatchPhase::Learning);
            assert!(meta.profiles[2].sell_item(ItemId::Boots1));
            assert_eq!(meta.profiles[2].gold, 19);
            let sold = PlayerConfig::from_profile(&meta.profiles[2]).encode();
            c.send_cfg(&sold).unwrap();
            c.pump_learning(&mut buf).unwrap();
            meta.tick_learning(0.02);
            assert_eq!(meta.phase, MatchPhase::Fighting);
            if poll_after_sale {
                host.poll(&mut buf);
                host.poll_cfg(&mut buf);
            }
            let collected = host.collect_cfgs().unwrap();
            host.broadcast_cfgs(&collected);
            c.send_cfg(&sold).unwrap(); // ClientWait resends before reading.
            let (b_configs, _) = b.recv_cfg_all(&mut buf).unwrap().unwrap();
            let (c_configs, _) = c.recv_cfg_all(&mut buf).unwrap().unwrap();
            [collected, b_configs, c_configs].into_iter().map(|entries| {
                let mut world = World::new(3, 222);
                let mut profile = meta.profiles[2].clone();
                let (_, bytes) = entries.iter().find(|(id, _)| *id == 2).unwrap();
                PlayerConfig::decode(bytes).unwrap().apply_to(&mut profile);
                world.players[2].apply_profile_sync(&profile);
                world.reset_round();
                (profile.gold, profile.items.contains(&ItemId::Boots1), world.players[2].item_fx.speed_add > 0.0)
            }).collect()
        }

        let expected = vec![(19, false, false); 3];
        assert_eq!(kickoff(true), expected, "control: the host read the sale before collection");
        assert_eq!(kickoff(false), expected, "AUDIT_FINAL_LEARNING_SALE: the final sale should survive kickoff");
    }

    #[test]
    fn steam_shop_cutoff_requires_final_sales_and_verified_configuration() {
        use game_core::{item::ItemId, meta::PlayerProfile, progress::PlayerConfig, world_ser::state_hash_bytes};

        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let endpoint = |myself| FakeSteamTransport { myself, mail: mail.clone() };
        let host_peer = Peer::Steam { id: 100, conn: None };
        let mut host = HostLockstep::new(endpoint(100), 3, true);
        host.set_client_identities(&[Some(200), Some(300)]);
        let mut b = ClientLockstep::new(endpoint(200), 1, host_peer);
        let mut c = ClientLockstep::new(endpoint(300), 2, host_peer);
        host.set_config_round(2);
        b.set_config_round(2);
        c.set_config_round(2);
        let mut profile = PlayerProfile::new(2, 8);
        profile.gold = 20;
        let cfg = |p: &PlayerProfile| PlayerConfig::from_profile(p).encode();
        let cfg_a = cfg(&PlayerProfile::new(0, 8));
        let cfg_b = cfg(&PlayerProfile::new(1, 8));
        assert!(profile.buy_item(ItemId::Boots1));
        let bought = cfg(&profile);
        assert!(profile.sell_item(ItemId::Boots1));
        let sold = cfg(&profile);
        let mut buf = [0; 8192];

        host.set_local_cfg(cfg_a.clone());
        b.send_room_state(true, false, &[]).unwrap();
        c.send_room_state(true, false, &[]).unwrap();
        b.send_final_cfg(&cfg_b).unwrap();
        c.send_cfg(&bought).unwrap();
        for _ in 0..30 { host.poll(&mut buf); }
        assert!(host.all_cfgs(), "the old gate already had a configuration for every slot");
        assert!(!host.all_final_cfgs());

        c.send_final_cfg(&sold).unwrap();
        c.send_cfg(&bought).unwrap();
        host.poll(&mut buf);
        assert!(host.all_final_cfgs());
        let authoritative = host.collect_cfgs().unwrap();
        assert_eq!(authoritative, vec![(0, cfg_a), (1, cfg_b), (2, sold)]);
        host.broadcast_final_cfgs(&authoritative);

        for cli in [&mut b, &mut c] {
            let (entries, participants) = cli.recv_cfg_all(&mut buf).unwrap().unwrap();
            assert_eq!(entries, authoritative);
            assert_eq!(participants, vec![0, 1, 2]);
        }
        let packet = Packet::PlayerCfgAll { round: 2, entries: authoritative, participants: vec![0, 1, 2] };
        let digest = state_hash_bytes(&packet.encode());
        b.send_cfg_verified(digest).unwrap();
        c.send_cfg_verified(digest ^ 1).unwrap();
        host.poll(&mut buf);
        assert!(host.try_emit().is_none());
        c.send_cfg_verified(digest).unwrap();
        host.poll(&mut buf);
        assert!(host.all_cfgs_verified());
        assert_eq!(host.try_emit().unwrap().0, 0);

        // Neither phase confirmation carries over to the next round.
        host.set_config_round(3);
        assert!(!host.all_final_cfgs());
        assert!(!host.all_cfgs_verified());
    }

    #[test]
    fn deathmatch_peers_settle_the_same_authoritative_frame_with_different_polling() {
        use game_core::fix::{Fix64, Vec2};
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::netcode::{decode_player_input, encode_player_input};
        use game_core::skill::SkillId;
        use game_core::world::{PlayerInput, World};
        use game_core::world_ser::state_hash;

        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let endpoint = |myself| FakeSteamTransport { myself, mail: mail.clone() };
        let host_peer = Peer::Steam { id: 100, conn: None };
        let mut host = HostLockstep::new(endpoint(100), 3, true);
        host.set_client_identities(&[Some(200), Some(300)]);
        let mut b = ClientLockstep::new(endpoint(200), 1, host_peer);
        let mut c = ClientLockstep::new(endpoint(300), 2, host_peer);
        let config = MatchConfig { game_mode: 2, win_score: 1, ..Default::default() };
        let mut meta = MatchState::new(config, &[0, 1, 2], 8);
        meta.enter_first_round();
        let mut world = World::new(3, 990);
        world.configure_mode(2);
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = Vec2::ZERO;
        world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
        world.players[1].hp = Fix64::from_num(5);
        world.players[2].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
        world.players[2].hp = Fix64::from_num(0.1);
        let [mut a_world, mut b_world, mut c_world] = [world.clone(), world.clone(), world];
        let [mut a_meta, mut b_meta, mut c_meta] = [meta.clone(), meta.clone(), meta];
        let apply = |world: &mut World, meta: &mut MatchState, frame: FrameData| {
            let mut inputs = vec![PlayerInput::default(); 3];
            for (slot, bytes) in frame {
                inputs[slot as usize] = decode_player_input(&bytes).unwrap();
            }
            world.step(inputs, Fix64::from_num(1.0 / 60.0));
            meta.settle_deathmatch_frame(world)
        };
        let neutral = encode_player_input(&PlayerInput::default());
        let cast = encode_player_input(&PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() });
        let mut buf = [0; 8192];
        let mut final_seq = None;
        for tick in 0..90 {
            b.send_room_state(true, false, &neutral).unwrap();
            c.send_room_state(true, false, &neutral).unwrap();
            host.set_local_input(Some(if tick == 5 { cast.clone() } else { neutral.clone() }));
            host.poll(&mut buf);
            let (seq, frame) = host.try_emit().unwrap();
            let ended = apply(&mut a_world, &mut a_meta, frame);
            let b_frame = b.step_frame(&mut buf).unwrap().unwrap();
            assert_eq!(apply(&mut b_world, &mut b_meta, b_frame), ended);
            if ended {
                final_seq = Some(seq);
                break;
            }
            assert!(!a_world.round_over());
        }
        let final_seq = final_seq.expect("the attributed kill reaches the target");
        // C receives the same frames as one backlog rather than one packet per tick.
        for seq in 0..=final_seq {
            let frame = c.step_frame(&mut buf).unwrap().unwrap();
            assert_eq!(apply(&mut c_world, &mut c_meta, frame), seq == final_seq);
        }
        for (other, state) in [(&b_world, &b_meta), (&c_world, &c_meta)] {
            assert_eq!(state_hash(other), state_hash(&a_world));
            assert_eq!(state.to_bytes(), a_meta.to_bytes());
        }
        assert_eq!(a_meta.phase, MatchPhase::Finished);
        assert_eq!(a_meta.round_placements.len(), 1);
    }

    /// 三人各自配置 → host 汇总/广播 → 三端世界回灌 → 帧同步推进。
    #[test]
    fn three_peers_sync_distinct_purchases_before_fighting() {
        use game_core::item::ItemId;
        use game_core::meta::PlayerProfile;
        use game_core::progress::PlayerConfig;
        use game_core::skill::CastKey;
        use game_core::world_ser::state_hash;
        let mail = Rc::new(RefCell::new(std::collections::HashMap::new()));
        let host_peer = Peer::Steam { id: 100, conn: None };
        let mut host = HostLockstep::new(FakeSteamTransport { myself: 100, mail: mail.clone() }, 3, true);
        host.set_client_identities(&[Some(200), Some(300), Some(400)][..host.expected_clients()]);
        let mut a = ClientLockstep::new(FakeSteamTransport { myself: 200, mail: mail.clone() }, 1, host_peer);
        let mut b = ClientLockstep::new(FakeSteamTransport { myself: 300, mail }, 2, host_peer);
        let mut profiles: Vec<_> = (0..3).map(|id| PlayerProfile::new(id, 8)).collect();
        profiles[1].gold = 100;
        profiles[2].gold = 100;
        assert!(profiles[1].purchase_skill(CastKey::D, SkillId::S002));
        assert!(profiles[1].upgrade_skill(SkillId::S002, 5));
        assert!(profiles[1].buy_item(ItemId::Boots1));
        assert!(profiles[2].purchase_skill(CastKey::E, SkillId::S008));
        assert!(profiles[2].buy_item(ItemId::Helm1));
        host.set_local_cfg(PlayerConfig::from_profile(&profiles[0]).encode());
        a.send_room_state(true, false, &[]).unwrap();
        b.send_room_state(true, false, &[]).unwrap();
        a.send_cfg(&PlayerConfig::from_profile(&profiles[1]).encode()).unwrap();
        b.send_cfg(&PlayerConfig::from_profile(&profiles[2]).encode()).unwrap();
        let mut rcv = [0u8; 8192];
        host.poll(&mut rcv);
        let configs = host.collect_cfgs().expect("all three configurations collected");
        host.broadcast_cfgs(&configs);
        let (a_cfgs, a_parts) = a.recv_cfg_all(&mut rcv).unwrap().expect("client A config");
        let (b_cfgs, b_parts) = b.recv_cfg_all(&mut rcv).unwrap().expect("client B config");
        assert_eq!(a_parts, vec![0, 1, 2]);
        assert_eq!(b_parts, a_parts);
        assert_eq!(a_cfgs, configs);
        assert_eq!(b_cfgs, configs);

        let mut worlds = [World::new(3, 222), World::new(3, 222), World::new(3, 222)];
        for (world, entries) in worlds.iter_mut().zip([&configs, &a_cfgs, &b_cfgs]) {
            for (id, bytes) in entries {
                let cfg = PlayerConfig::decode(bytes).expect("valid config");
                assert_eq!(cfg, PlayerConfig::from_profile(&profiles[*id as usize]));
                let mut profile = PlayerProfile::new(*id as u32, 8);
                cfg.apply_to(&mut profile);
                world.players[*id as usize].apply_profile_sync(&profile);
            }
            world.reset_round();
            assert_eq!(world.players[1].skill_levels[SkillId::S002.as_u32() as usize], 2);
            assert!(world.players[1].item_fx.speed_add > 0.0);
            assert!(world.players[2].item_fx.hp_add > 0.0);
        }
        let dt = Fix64::from_num(1.0 / 60.0);
        for tick in 0..60 {
            let target = Some(Vec2::new(Fix64::from_num(100), Fix64::ZERO));
            let inputs = [
                PlayerInput::default(),
                PlayerInput { cast: if tick == 0 { Some((SkillId::S002, target)) } else { None }, ..Default::default() },
                PlayerInput { cast: if tick == 0 { Some((SkillId::S008, target)) } else { None }, ..Default::default() },
            ];
            a.send_input(&encode_player_input(&inputs[1])).unwrap();
            b.send_input(&encode_player_input(&inputs[2])).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(encode_player_input(&inputs[0])));
            let (_, frame) = host.try_emit().expect("host frame");
            let frames = [frame, a.step_frame(&mut rcv).unwrap().expect("A frame"), b.step_frame(&mut rcv).unwrap().expect("B frame")];
            for (world, entries) in worlds.iter_mut().zip(frames) {
                let mut decoded = vec![PlayerInput::default(); 3];
                for (idx, bytes) in entries { decoded[idx as usize] = decode_player_input(&bytes).unwrap(); }
                world.step(decoded, dt);
            }
            assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[1]), "A diverged at tick {tick}");
            assert_eq!(state_hash(&worlds[0]), state_hash(&worlds[2]), "B diverged at tick {tick}");
        }
    }

    /// 三个模拟 Steam 身份驱动同一帧同步和游戏世界；一端暂时不发送输入时仍需一致。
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
