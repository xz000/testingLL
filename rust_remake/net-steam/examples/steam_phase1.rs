//! Stage 1 only: one receive owner, real SteamSession/SteamTransport, no World/lockstep.
use net::transport::{Peer, Transport};
use net_steam::session::{lobby_member_ids, lobby_owner, LobbyProgress, SteamSession};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{self, Write},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const APP: u32 = 908660;
const COUNT: u32 = 100;
const SIZE: usize = 512;
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
struct Log {
    file: File,
    start: Instant,
    run: String,
    node: String,
    commit: String,
}
impl Log {
    fn event(&mut self, kind: &str, detail: &str) {
        let utc = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        writeln!(self.file,"{{\"utc_unix_ms\":{utc},\"mono_us\":{},\"run_id\":{},\"node\":{},\"git_commit\":{},\"app_id\":{APP},\"event\":{},\"detail\":{}}}",
            self.start.elapsed().as_micros(),quoted(&self.run),quoted(&self.node),quoted(&self.commit),quoted(kind),detail).unwrap();
        self.file.flush().unwrap();
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Message {
    run: String,
    sender: usize,
    target: usize,
    kind: u8,
    seq: u32,
    payload: Vec<u8>,
}
fn payload(sender: usize, target: usize, seq: u32) -> Vec<u8> {
    (0..SIZE)
        .map(|i| {
            (i as u8)
                .wrapping_add(seq as u8)
                .wrapping_add((sender * 17 + target * 31) as u8)
        })
        .collect()
}
impl Message {
    fn encode(&self) -> Vec<u8> {
        let mut b = b"LLP1".to_vec();
        b.push(self.run.len() as u8);
        b.extend(self.run.as_bytes());
        b.extend([self.sender as u8, self.target as u8, self.kind]);
        b.extend(self.seq.to_le_bytes());
        b.extend(&self.payload);
        b
    }
    fn decode(b: &[u8]) -> Result<Self, String> {
        if b.len() < 5 || &b[..4] != b"LLP1" {
            return Err("format_magic".into());
        }
        let n = b[4] as usize;
        let h = 5 + n;
        if b.len() != h + 7 + SIZE {
            return Err("format_length".into());
        }
        let run = std::str::from_utf8(&b[5..h])
            .map_err(|_| "format_utf8")?
            .to_owned();
        let m = Self {
            run,
            sender: b[h] as usize,
            target: b[h + 1] as usize,
            kind: b[h + 2],
            seq: u32::from_le_bytes(b[h + 3..h + 7].try_into().unwrap()),
            payload: b[h + 7..].to_vec(),
        };
        if m.sender > 2 || m.target > 2 || m.sender == m.target {
            return Err("node_range".into());
        }
        if !matches!(m.kind, 1 | 2) {
            return Err("unknown_type".into());
        }
        Ok(m)
    }
}
struct Inbox {
    me: usize,
    run: String,
    ids: Vec<u64>,
    received: [u32; 3],
    ack: [u32; 3],
    outstanding: BTreeMap<usize, (u32, Instant)>,
    rtts: Vec<u128>,
}
impl Inbox {
    fn dispatch(
        &mut self,
        from: u64,
        data: &[u8],
    ) -> Result<(Message, Option<Message>, Option<u128>), String> {
        if !self.ids.contains(&from) || from == self.ids[self.me] {
            return Err("unexpected_steam_id".into());
        }
        let m = Message::decode(data)?;
        if m.run != self.run {
            return Err("wrong_run".into());
        }
        if self.ids[m.sender] != from || m.target != self.me {
            return Err("identity_mismatch".into());
        }
        if m.seq >= COUNT {
            return Err("seq_range".into());
        }
        let source = if m.kind == 1 { m.sender } else { self.me };
        let target = if m.kind == 1 { self.me } else { m.sender };
        if m.payload != payload(source, target, m.seq) {
            return Err("payload_mismatch".into());
        }
        if m.kind == 1 {
            if self.received[m.sender] != m.seq {
                return Err("duplicate_or_out_of_order_ping".into());
            }
            self.received[m.sender] += 1;
            let reply = Message {
                sender: self.me,
                target: m.sender,
                kind: 2,
                ..m.clone()
            };
            Ok((m, Some(reply), None))
        } else {
            let (seq, at) = self
                .outstanding
                .get(&m.sender)
                .ok_or("unsolicited_or_duplicate_pong")?;
            if *seq != m.seq || self.ack[m.sender] != m.seq {
                return Err("pong_seq".into());
            }
            let rtt = at.elapsed().as_micros();
            self.outstanding.remove(&m.sender);
            self.ack[m.sender] += 1;
            self.rtts.push(rtt);
            Ok((m, None, Some(rtt)))
        }
    }
    fn complete(&self) -> bool {
        (0..3)
            .filter(|&p| p != self.me)
            .all(|p| self.ack[p] == COUNT && self.received[p] == COUNT)
    }
}
fn atomic(path: &str, data: &str) -> io::Result<()> {
    fs::write(format!("{path}.tmp"), data)?;
    fs::rename(format!("{path}.tmp"), path)
}
fn msg_detail(m: &Message, peer: u64, len: usize, rtt: Option<u128>) -> String {
    format!("{{\"peer_steam_id\":\"{peer}\",\"sender\":{},\"target\":{},\"kind\":{},\"seq\":{},\"bytes\":{len},\"rtt_us\":{}}}",quoted(&["A","B","C"][m.sender]),quoted(&["A","B","C"][m.target]),quoted(if m.kind==1{"PING"}else{"PONG"}),m.seq,rtt.map(|x|x.to_string()).unwrap_or("null".into()))
}
fn perform(log: &mut Log, me: usize, ids: Vec<u64>, limit: u64) -> Result<(), String> {
    let mut sess = SteamSession::init(APP, 0).map_err(|e| e.to_string())?;
    let sid = sess.transport.steam_id();
    log.event(
        "identity",
        &format!(
            "{{\"steam_id\":\"{sid}\",\"expected\":{},\"actual_app\":{}}}",
            quoted(&format!("{ids:?}")),
            sess.transport.app_id()
        ),
    );
    if sid != ids[me] || sess.transport.app_id() != APP {
        return Err("local_identity_or_app_mismatch".into());
    }
    let mut lid = None;
    let result = (|| {
        let start = Instant::now();
        let mut op = false;
        let mut ready = false;
        let mut armed = false;
        let mut callback_count: u64 = 0;
        let mut last_callback = Instant::now();
        let mut max_callback_gap = Duration::ZERO;
        let mut complete = false;
        let mut running = false;
        let mut inbox = Inbox {
            me,
            run: log.run.clone(),
            ids: ids.clone(),
            received: [0; 3],
            ack: [0; 3],
            outstanding: BTreeMap::new(),
            rtts: vec![],
        };
        let mut states = BTreeMap::new();
        let mut last_send = [Instant::now(); 3];
        let mut buf = vec![0; 64 * 1024];
        let mut traffic_start = None;
        let mut tx_bytes = 0usize;
        let mut rx_bytes = 0usize;
        loop {
            if start.elapsed() > Duration::from_secs(limit) {
                return Err("global_timeout".into());
            }
            if fs::metadata("stop").is_ok() {
                return Err("controller_stop".into());
            }
            let callback_now = Instant::now();
            max_callback_gap = max_callback_gap.max(callback_now.duration_since(last_callback));
            last_callback = callback_now;
            sess.run_callbacks();
            callback_count += 1;
            if callback_count == 1 {
                log.event("callback_loop_active", "{}");
            }
            for event in sess.transport.drain_session_events() {
                log.event("p2p_callback", &format!("{{\"message\":{}}}", quoted(&event)));
            }
            if !op {
                if me == 0 {
                    sess.start_host_create(3, 4000).map_err(|e| e.to_string())?;
                    op = true;
                    log.event("lobby_create", "{}");
                } else if let Ok(s) = fs::read_to_string("join") {
                    let id = s.trim().parse().map_err(|_| "bad_lobby_command")?;
                    sess.start_join_by_id(id, 2000, 2)
                        .map_err(|e| e.to_string())?;
                    op = true;
                    log.event("lobby_join", &format!("{{\"lobby_id\":\"{id}\"}}"));
                }
            }
            if op && lid.is_none() {
                if let LobbyProgress::Done(r) = sess.tick_lobby() {
                    let id = r.map_err(|e| e.to_string())?.raw();
                    lid = Some(id);
                    log.event("lobby_enter", &format!("{{\"lobby_id\":\"{id}\"}}"));
                    atomic("lobby", &id.to_string()).map_err(|e| e.to_string())?;
                }
            }
            if let Some(id) = lid {
                let members = lobby_member_ids(&sess.transport, id);
                let owner = lobby_owner(&sess.transport, id);
                let valid = owner == ids[0]
                    && members.len() == 3
                    && ids.iter().all(|p| members.contains(p));
                if ready && !complete && !valid {
                    return Err("membership_changed".into());
                }
                if valid && !ready {
                    ready = true;
                    log.event(
                        "roster_verified",
                        &format!(
                            "{{\"lobby_id\":\"{id}\",\"owner\":\"{owner}\",\"members\":{}}}",
                            quoted(&format!("{members:?}"))
                        ),
                    );
                }
            }
            if armed && !running && fs::metadata("go").is_ok() {
                running = true;
                traffic_start.get_or_insert_with(Instant::now);
                log.event("traffic_start", "{}");
            }
            // The ONLY recv_from call in this executable. Dispatcher never calls transport.
            for _ in 0..256 {
                let Some((n, from)) = sess
                    .transport
                    .recv_from(&mut buf)
                    .map_err(|e| e.to_string())?
                else {
                    break;
                };
                let Peer::Steam { id, .. } = from else {
                    return Err("non_steam_peer".into());
                };
                if !ready {
                    return Err("message_before_roster".into());
                }
                match inbox.dispatch(id, &buf[..n]) {
                    Ok((m, reply, rtt)) => {
                        traffic_start.get_or_insert_with(Instant::now);
                        rx_bytes += n;
                        log.event("receive", &msg_detail(&m, id, n, rtt));
                        if let Some(reply) = reply {
                            let bytes = reply.encode();
                            sess.transport
                                .send_to(&bytes, &from)
                                .map_err(|e| e.to_string())?;
                            tx_bytes += bytes.len();
                            log.event("send_accepted", &msg_detail(&reply, id, bytes.len(), None));
                        }
                    }
                    Err(e) => {
                        log.event(
                            "reject",
                            &format!(
                                "{{\"peer_steam_id\":\"{id}\",\"bytes\":{n},\"reason\":{}}}",
                                quoted(&e)
                            ),
                        );
                        return Err(e);
                    }
                }
            }
            if ready && !armed {
                armed = true;
                log.event("armed", &format!("{{\"callback_count\":{callback_count}}}"));
                atomic("ready", "ok").map_err(|e| e.to_string())?;
            }
            for p in (0..3).filter(|&p| p != me) {
                let identity =
                    net_steam::steamworks::networking_types::NetworkingIdentity::new_steam_id(
                        net_steam::steamworks::SteamId::from_raw(ids[p]),
                    );
                let (state, info, _) = sess
                    .transport
                    .networking_messages()
                    .get_session_connection_info(&identity);
                let status = format!("{state:?} {:?}", info.as_ref().map(|i| i.end_reason()));
                if states.get(&p) != Some(&status) {
                    log.event(
                        "p2p_state",
                        &format!(
                            "{{\"peer_steam_id\":\"{}\",\"state\":{}}}",
                            ids[p],
                            quoted(&status)
                        ),
                    );
                    states.insert(p, status);
                }
                if let Some((seq, at)) = inbox.outstanding.get(&p) {
                    if at.elapsed() > Duration::from_secs(35) {
                        return Err(format!("request_timeout peer={} seq={seq}", ids[p]));
                    }
                } else if running
                    && inbox.ack[p] < COUNT
                    && last_send[p].elapsed() >= Duration::from_millis(50)
                {
                    let seq = inbox.ack[p];
                    let m = Message {
                        run: log.run.clone(),
                        sender: me,
                        target: p,
                        kind: 1,
                        seq,
                        payload: payload(me, p, seq),
                    };
                    let bytes = m.encode();
                    sess.transport
                        .send_to(
                            &bytes,
                            &Peer::Steam {
                                id: ids[p],
                                conn: None,
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    inbox.outstanding.insert(p, (seq, Instant::now()));
                    last_send[p] = Instant::now();
                    tx_bytes += bytes.len();
                    log.event("send_accepted", &msg_detail(&m, ids[p], bytes.len(), None));
                }
            }
            if inbox.complete() && !complete {
                complete = true;
                log.event("callback_stats", &format!("{{\"count\":{callback_count},\"max_gap_us\":{}}}", max_callback_gap.as_micros()));
                let elapsed = traffic_start.unwrap().elapsed().as_secs_f64();
                inbox.rtts.sort_unstable();
                let r = &inbox.rtts;
                let (direct, queued, recv) = sess.transport.send_stats();
                log.event("traffic_complete",&format!("{{\"ping_received\":200,\"pong_received\":200,\"tx_bytes\":{tx_bytes},\"rx_bytes\":{rx_bytes},\"duration_s\":{elapsed},\"received_bytes_per_s\":{},\"rtt_min_us\":{},\"rtt_p50_us\":{},\"rtt_max_us\":{},\"direct_sends\":{direct},\"queued_sends\":{queued},\"transport_received\":{recv}}}",rx_bytes as f64/elapsed,r[0],r[r.len()/2],r[r.len()-1]));
                atomic("complete", "ok").map_err(|e| e.to_string())?;
            }
            if complete && fs::metadata("release").is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
    })();
    // Leave the lobby before dropping Steam API. No second receive consumer is introduced.
    if let Some(id) = lid {
        sess.transport
            .matchmaking()
            .leave_lobby(net_steam::steamworks::LobbyId::from_raw(id));
        log.event("lobby_leave", &format!("{{\"lobby_id\":\"{id}\"}}"));
    }
    for _ in 0..20 {
        sess.run_callbacks();
        thread::sleep(Duration::from_millis(10));
    }
    result
}
fn main() {
    let args: Vec<_> = env::args().collect();
    if args.len() != 7 {
        eprintln!("usage: steam_phase1 RUN_ID NODE COMMIT A_ID,B_ID,C_ID MAX_SECONDS OUTPUT_DIR");
        std::process::exit(2)
    }
    let run = &args[1];
    let me = ["A", "B", "C"]
        .iter()
        .position(|n| *n == args[2])
        .expect("node A/B/C");
    assert!(
        !run.is_empty()
            && run.len() <= 64
            && run
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    let ids: Vec<u64> = args[4]
        .split(',')
        .map(|s| s.parse().expect("SteamID"))
        .collect();
    assert!(
        ids.len() == 3
            && ids.iter().all(|&i| i != 0)
            && ids[0] != ids[1]
            && ids[0] != ids[2]
            && ids[1] != ids[2]
    );
    let limit: u64 = args[5].parse().expect("seconds");
    assert!((10..=300).contains(&limit));
    fs::create_dir_all(&args[6]).unwrap();
    env::set_current_dir(&args[6]).unwrap();
    let mut log = Log {
        file: File::create("events.jsonl").unwrap(),
        start: Instant::now(),
        run: run.clone(),
        node: args[2].clone(),
        commit: args[3].clone(),
    };
    log.event(
        "start",
        &format!(
            "{{\"count_per_direction\":{COUNT},\"payload_bytes\":{SIZE},\"deadline_s\":{limit}}}"
        ),
    );
    let result = perform(&mut log, me, ids, limit);
    let ok = result.is_ok();
    let detail = format!(
        "{{\"status\":{},\"reason\":{}}}",
        quoted(if ok { "PASS" } else { "FAIL" }),
        quoted(&result.err().unwrap_or_default())
    );
    log.event("result", &detail);
    atomic("result.json", &detail).unwrap();
    if !ok {
        std::process::exit(1)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn inbox() -> Inbox {
        Inbox {
            me: 1,
            run: "r".into(),
            ids: vec![10, 20, 30],
            received: [0; 3],
            ack: [0; 3],
            outstanding: BTreeMap::new(),
            rtts: vec![],
        }
    }
    fn ping() -> Message {
        Message {
            run: "r".into(),
            sender: 0,
            target: 1,
            kind: 1,
            seq: 0,
            payload: payload(0, 1, 0),
        }
    }
    #[test]
    fn rejects_bad_identity_type_payload_and_sequence() {
        let m = ping();
        assert_eq!(
            inbox().dispatch(30, &m.encode()).unwrap_err(),
            "identity_mismatch"
        );
        assert_eq!(
            inbox().dispatch(99, &m.encode()).unwrap_err(),
            "unexpected_steam_id"
        );
        let mut bad = m.clone();
        bad.kind = 9;
        assert_eq!(
            inbox().dispatch(10, &bad.encode()).unwrap_err(),
            "unknown_type"
        );
        bad = m.clone();
        bad.payload[0] ^= 1;
        assert_eq!(
            inbox().dispatch(10, &bad.encode()).unwrap_err(),
            "payload_mismatch"
        );
        assert!(inbox().dispatch(10, &m.encode()[..10]).is_err());
        bad = m.clone();
        bad.run = "stale".into();
        assert_eq!(
            inbox().dispatch(10, &bad.encode()).unwrap_err(),
            "wrong_run"
        );
        let mut i = inbox();
        i.dispatch(10, &m.encode()).unwrap();
        assert_eq!(
            i.dispatch(10, &m.encode()).unwrap_err(),
            "duplicate_or_out_of_order_ping"
        );
    }
    #[test]
    fn mixed_ping_pong_dispatch_preserves_both() {
        let mut i = inbox();
        i.outstanding.insert(2, (0, Instant::now()));
        let pong = Message {
            run: "r".into(),
            sender: 2,
            target: 1,
            kind: 2,
            seq: 0,
            payload: payload(1, 2, 0),
        };
        for (id, m) in [(30, pong.clone()), (10, ping())] {
            i.dispatch(id, &m.encode()).unwrap();
        }
        assert_eq!(i.ack[2], 1);
        assert_eq!(i.received[0], 1);
        assert_eq!(
            i.dispatch(30, &pong.encode()).unwrap_err(),
            "unsolicited_or_duplicate_pong"
        );
    }
}
