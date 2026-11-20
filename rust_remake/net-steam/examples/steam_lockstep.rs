//! Real Steam, production lockstep, no World. The decorator only records bytes;
//! all reads, authorization, ordering and repair belong to net::lockstep.
use game_core::{fix::{Fix64, Vec2}, netcode::encode_player_input, world::PlayerInput};
use net::{ClientLockstep, FrameData, HostLockstep, Packet, Peer, Transport};
use net_steam::{session::{lobby_member_ids, lobby_owner, LobbyProgress, SteamSession}, SteamTransport};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::BTreeMap, env, fs::{self, File}, io::{self, Write}, rc::Rc, thread, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

#[path = "steam_lockstep/diagnostics.rs"]
mod diagnostics;
#[path = "steam_lockstep/network_debug.rs"]
mod network_debug;
#[path = "steam_lockstep/readiness.rs"]
mod readiness;

const APP: u32 = 908660;
const TICK: Duration = Duration::from_nanos(1_000_000_000 / 60);
type SharedLog = Rc<RefCell<Log>>;
struct Log { file: File, start: Instant, run: String, node: String, commit: String, steam_id: Option<u64> }
impl Log {
    fn event(&mut self, event: &str, detail: Value) {
        self.event_at(event, detail, Instant::now(), SystemTime::now());
    }
    fn event_at(&mut self, event: &str, detail: Value, at: Instant, utc: SystemTime) {
        let row = json!({"utc_unix_ms": utc.duration_since(UNIX_EPOCH).unwrap().as_millis(),
            "mono_us":at.saturating_duration_since(self.start).as_micros(),"local_steam_id":self.steam_id.map(|id|id.to_string()),"run_id":self.run,"node":self.node,
            "git_commit":self.commit,"app_id":APP,"event":event,"detail":detail});
        writeln!(self.file,"{row}").unwrap();
        self.file.flush().unwrap();
    }
}
fn event(log: &SharedLog, name: &str, detail: Value) { log.borrow_mut().event(name, detail); }
fn atomic(name: &str, text: &str) -> io::Result<()> { fs::write(format!("{name}.tmp"), text)?; fs::rename(format!("{name}.tmp"), name) }
fn fnv(bytes: &[u8]) -> u64 { bytes.iter().fold(0xcbf29ce484222325, |h,b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)) }
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b|format!("{b:02x}")).collect() }
fn input(run: &str, slot: usize, sample: u32) -> Vec<u8> {
    let seed = fnv(run.as_bytes()) & 0xffffff;
    let x = (((slot as u64 + 1) << 56) | (seed << 24) | u64::from(sample)) as i64;
    let y = ((u64::from(sample) * 1103515245 + 12345 + slot as u64 * 97) ^ seed) as i64;
    encode_player_input(&PlayerInput { set_target: Some(Vec2::new(Fix64::from_bits(x),Fix64::from_bits(y))), ..Default::default() })
}
fn canonical(seq: u64, frame: &FrameData) -> Vec<u8> {
    let mut entries = frame.clone(); entries.sort_by_key(|x|x.0);
    let mut b = b"LLF1".to_vec(); b.extend(seq.to_le_bytes()); b.extend((entries.len() as u32).to_le_bytes());
    for (slot,bytes) in entries { b.push(slot); b.extend((bytes.len() as u32).to_le_bytes()); b.extend(bytes); }
    b
}
fn record_frame(log: &SharedLog, seq: u64, frame: &FrameData, role: &str) -> Result<(),String> {
    if frame.iter().map(|x|x.0).collect::<Vec<_>>() != [0,1,2] { return Err(format!("bad_frame_slots seq={seq}")); }
    event(log,"frame_applied",json!({"seq":seq,"role":role,"application_count":1,
        "hash":format!("{:016x}",fnv(&canonical(seq,frame))),
        "entries":frame.iter().map(|(slot,b)|json!({"slot":slot,"bytes":hex(b)})).collect::<Vec<_>>()}));
    Ok(())
}
/// Test-only outbound omission. No change to the production frame cache or wire.
struct DropOnce { target: Option<Peer>, fired: bool }
impl DropOnce {
    fn intercept(&mut self, bytes: &[u8], peer: &Peer) -> bool {
        if !self.fired && self.target.as_ref()==Some(peer) && matches!(Packet::decode(bytes),Some(Packet::Frame{seq:200,..})) {
            self.fired=true;
            return true;
        }
        false
    }
}
/// Field-order sentinels bracket the unchanged SteamTransport destructor.
/// They own only logger references, never another Steam Client reference.
struct DropEvent { log:SharedLog, name:&'static str }
impl Drop for DropEvent {
    fn drop(&mut self) { event(&self.log,self.name,json!({"boundary":"Rust field drop; not a direct SteamAPI_Shutdown hook"})); }
}
struct Observed {
    debug:network_debug::Guard,
    first_send_peers:std::collections::BTreeSet<String>,
    _steam_drop_begin:DropEvent,
    steam: SteamTransport,
    _steam_drop_end:DropEvent,
    log: SharedLog,
    drop_once: DropOnce,
    app: RefCell<diagnostics::AppState>,
}
fn packet_info(bytes: &[u8]) -> Value {
    match Packet::decode(bytes) {
        Some(Packet::Frame{seq,entries}) => json!({"kind":"Frame","seq":seq,"hash":format!("{:016x}",fnv(&canonical(seq,&entries)))}),
        Some(Packet::Input{index,bytes}) => json!({"kind":"Input","slot":index,"input_bytes":hex(&bytes)}),
        Some(Packet::ReqFrame{seq}) => json!({"kind":"ReqFrame","seq":seq}),
        Some(p) => json!({"kind":"Other","packet":format!("{p:?}")}),
        None => json!({"kind":"Malformed"}),
    }
}
impl Transport for Observed {
    fn send_to(&mut self, bytes: &[u8], peer: &Peer) -> io::Result<usize> {
        if self.drop_once.intercept(bytes,peer) {
            event(&self.log,"fault_drop",json!({"peer":format!("{peer:?}"),"packet":packet_info(bytes),"bytes":bytes.len(),
                "sdk_called":false,"reason":"test_only_drop_c_frame_200_once","transport_return":"simulated_local_omission_Ok_len_NOT_SDK_success"}));
            // Successful test-transport consumption simulates a lost packet;
            // no net_tx or sdk_send success is emitted for this omitted call.
            return Ok(bytes.len());
        }
        let first_send=self.first_send_peers.insert(format!("{peer:?}"));
        if first_send {network_debug::relay(&self.log,&format!("first_p2p_send_before peer={peer:?}"));}
        let at=self.log.borrow().start.elapsed().as_micros();
        self.app.borrow_mut().packet(bytes,*peer,at,true,&self.log);
        let before=self.steam.send_stats();
        let call_start=self.log.borrow().start.elapsed().as_micros();
        let result = self.steam.send_to(bytes,peer);
        let call_end=self.log.borrow().start.elapsed().as_micros();
        let after=self.steam.send_stats();
        for message in self.steam.drain_session_events() {event(&self.log,"p2p_callback",json!({"message":message}));}
        event(&self.log,"net_tx",json!({"peer":format!("{peer:?}"),"packet":packet_info(bytes),"bytes":bytes.len(),"accepted":result.is_ok(),"error":result.as_ref().err().map(ToString::to_string),
            "sdk_result_ok_code":if after.0==before.0+1 {Some(1)}else{None},"sdk_result_basis":"existing_safe_binding_Ok_maps_to_EResultOK; all_attempt_results_in_p2p_callback","sdk_direct":after.0==before.0+1,"queued":after.1>before.1,"sdk_call_window_start_us":call_start,"sdk_call_window_end_us":call_end}));
        if first_send {network_debug::relay(&self.log,&format!("first_p2p_send_after peer={peer:?}"));}
        result
    }
    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize,Peer)>> {
        self.app.borrow_mut().recv_calls+=1;
        let result = match self.steam.recv_from(buf) { Ok(r)=>r,Err(e)=>{
            self.app.borrow_mut().recv_errors+=1; event(&self.log,"transport_recv_error",json!({"error":e.to_string()}));return Err(e);
        }};
        if let Some((n,peer)) = result {
            let at=self.log.borrow().start.elapsed().as_micros();
            let mut state=self.app.borrow_mut();state.last_rx_us=Some(at);state.packet(&buf[..n],peer,at,false,&self.log);drop(state);
            event(&self.log,"net_rx",json!({"peer":format!("{peer:?}"),"packet":packet_info(&buf[..n]),"bytes":n})); }
        Ok(result)
    }
    fn local(&self) -> Peer { self.steam.local() }
    fn send_stats(&self) -> (u64,u64,u64) { self.steam.send_stats() }
    fn recv_tag_counts(&self) -> (u64,u64,u64) { self.steam.recv_tag_counts() }
}
enum Engine { Host(HostLockstep<Observed>), Client(ClientLockstep<Observed>) }
impl Engine {
    fn transport(&self) -> &Observed { match self { Self::Host(h)=>h.transport_ref(),Self::Client(c)=>c.transport_ref() } }
    fn diagnostic_state(&self,log:&SharedLog) {
        let (expect,pending)=match self {Self::Host(h)=>(h.next_seq(),None),Self::Client(c)=>(c.expect_seq(),Some(c.pending_len()))};
        event(log,"application_state",self.transport().app.borrow().snapshot(expect,pending));
    }
}
struct Callbacks { count:u64, last:Instant, max_gap:Duration, states:BTreeMap<u64,String>, latest:BTreeMap<u64,Value>, sampled:BTreeMap<u64,Instant>, last_sample:Option<Instant> }
impl Callbacks {
    fn new() -> Self { Self{count:0,last:Instant::now(),max_gap:Duration::ZERO,states:BTreeMap::new(),latest:BTreeMap::new(),sampled:BTreeMap::new(),last_sample:None} }
    fn pump(&mut self, t:&SteamTransport, log:&SharedLog, ids:&[u64]) {
        let now=Instant::now(); self.max_gap=self.max_gap.max(now.duration_since(self.last)); self.last=now;
        t.run_callbacks(); self.count+=1;
        network_debug::drain(log);
        if self.count==1 { event(log,"callback_loop_active",json!({})); }
        for message in t.drain_session_events() {
            if message.starts_with("request ") || message.starts_with("accept ") {network_debug::relay(log,"session_request_or_accept_observed_after_callback_pump");}
            event(log,"p2p_callback",json!({"message":message}));
        }
        diagnostics::callbacks(t,log,&mut self.latest,&mut self.sampled);
        if self.last_sample.is_none_or(|at|at.elapsed()>=Duration::from_millis(250)) {
            self.last_sample=Some(Instant::now());
            network_debug::relay(log,"periodic_including_diagnostic_window");
            event(log,"steam_backend_status",json!({"logged_on":diagnostics::backend_status(),"callback_online_flag":t.servers_online()}));
            for &id in ids.iter().filter(|&&id|id!=t.steam_id()) {
                let now=Instant::now();let mut snapshot=diagnostics::sample(id);
                snapshot["sample_interval_us"]=json!(self.sampled.insert(id,now).map(|at|now.duration_since(at).as_micros()));
                snapshot["sample_target_interval_us"]=json!(250000);
                snapshot["max_jitter_semantics"]=json!("SDK high water since previous query for this peer; failure queries also reset interval");
                let state=snapshot["state"].as_str().unwrap().to_string();
                if self.states.get(&id)!=Some(&state) {event(log,"p2p_state",json!({"peer_steam_id":id.to_string(),"state":state}));self.states.insert(id,state);snapshot["sample_reason"]=json!("state_change");}
                else {snapshot["sample_reason"]=json!("periodic");}
                event(log,"p2p_connection_sample",snapshot.clone());self.latest.insert(id,snapshot);
            }
        }
    }

    fn stats(&self, log:&SharedLog) { network_debug::stats(log); event(log,"callback_stats",json!({"count":self.count,"max_gap_us":self.max_gap.as_micros()})); }
}
fn check_deadline(start:Instant, limit:u64) -> Result<(),String> {
    if start.elapsed()>Duration::from_secs(limit) { return Err("global_timeout".into()); }
    if fs::metadata("stop").is_ok() { return Err("controller_stop".into()); }
    Ok(())
}
fn perform(log:&SharedLog, me:usize, ids:&[u64], limit:u64, target:u64, inject:bool, auth_mode:&str) -> Result<(),String> {
    let start=Instant::now();
    let mut callbacks=Callbacks::new();
    let mut sess=SteamSession::init(APP,0).map_err(|e|e.to_string())?;
    log.borrow_mut().steam_id=Some(sess.transport.steam_id());
    event(log,"identity",json!({"steam_id":sess.transport.steam_id().to_string(),"slot":me,"host_steam_id":ids[0].to_string(),"actual_app":sess.transport.app_id(),"role":if me==0{"host"}else{"client"},"expected_ids":ids.iter().map(ToString::to_string).collect::<Vec<_>>()}));
    if sess.transport.steam_id()!=ids[me] || sess.transport.app_id()!=APP { return Err("identity_or_app_mismatch".into()); }
    let debug=network_debug::Guard::install(&mut sess.transport,log)?;
    event(log,"steam_initialized",json!({"steam_id":sess.transport.steam_id().to_string()}));
    network_debug::relay(log,"steam_initialized");
    if matches!(auth_mode,"auth-prewarm"|"auth-gate-only") {
        let preflight=(||->Result<(),String>{
            event(log,"authentication_preflight_start",json!({"timeout_s":90,"ready_value":100,"explicit_relay_init":false,"mode":auth_mode,"explicit_auth_init":auth_mode=="auth-prewarm"}));
            if auth_mode=="auth-prewarm" { readiness::initialize(log)?; }
            let wait=Instant::now();let mut last=Instant::now()-Duration::from_millis(250);
            loop {
                check_deadline(start,limit).map_err(|e|format!("authentication_preflight: {e}"))?;
                callbacks.pump(&sess.transport,log,ids);
                if last.elapsed()>=Duration::from_millis(250) {
                    last=Instant::now();
                    if readiness::sample(log,if auth_mode=="auth-prewarm"{"auth_prewarm_wait"}else{"auth_gate_only_wait"})==100 {
                        event(log,"authentication_preflight_result",json!({"status":"PASS","wait_us":wait.elapsed().as_micros()}));return Ok(());
                    }
                }
                if wait.elapsed()>=Duration::from_secs(90) {
                    readiness::sample(log,if auth_mode=="auth-prewarm"{"auth_prewarm_timeout"}else{"auth_gate_only_timeout"});
                    return Err("authentication_preflight: not Current within 90s".into());
                }
                thread::sleep(Duration::from_millis(2));
            }
        })();
        if let Err(reason)=preflight {
            event(log,"authentication_preflight_result",json!({"status":"FAIL","reason":reason}));
            callbacks.stats(log);debug.finish(log);return Err(reason);
        }
    }
    let mut lobby=None; let mut started=false;
    let setup=(|| -> Result<(),String> {
        loop {
            check_deadline(start,limit)?; callbacks.pump(&sess.transport,log,ids);
            if !started {
                if me==0 { sess.start_host_create(3,4000).map_err(|e|e.to_string())?; started=true; event(log,"lobby_create",json!({})); }
                else if let Ok(join)=fs::read_to_string("join") { let id=join.trim().parse().map_err(|_|"bad_join")?; sess.start_join_by_id(id,2000,2).map_err(|e|e.to_string())?; started=true; event(log,"lobby_join",json!({"lobby_id":id.to_string()})); }
            }
            if started && lobby.is_none() {
                if let LobbyProgress::Done(r)=sess.tick_lobby() { let id=r.map_err(|e|e.to_string())?.raw(); lobby=Some(id); event(log,"lobby_enter",json!({"lobby_id":id.to_string()})); network_debug::relay(log,"lobby_entered"); atomic("lobby",&id.to_string()).map_err(|e|e.to_string())?; }
            }
            if let Some(id)=lobby {
                let members=lobby_member_ids(&sess.transport,id);
                if lobby_owner(&sess.transport,id)==ids[0] && members.len()==3 && ids.iter().all(|p|members.contains(p)) {
                    event(log,"roster_verified",json!({"lobby_id":id.to_string(),"owner":ids[0].to_string(),"members":members.iter().map(ToString::to_string).collect::<Vec<_>>(),"slot_ids":ids.iter().enumerate().map(|(slot,id)|json!({"slot":slot,"steam_id":id.to_string()})).collect::<Vec<_>>()}));
                    break;
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        sess.prepare_transport().map_err(|e|e.to_string())
    })();
    let drop_once=DropOnce{target:if inject && me==0 {Some(Peer::Steam{id:ids[2],conn:None})}else{None},fired:false};
    let transport=Observed{debug,first_send_peers:Default::default(),
        _steam_drop_begin:DropEvent{log:log.clone(),name:"steam_transport_drop_begin"},
        steam:sess.into_transport(),
        _steam_drop_end:DropEvent{log:log.clone(),name:"steam_transport_drop_end"},
        log:log.clone(),drop_once,app:RefCell::new(diagnostics::AppState{host_id:ids[0],..Default::default()})};
    let mut engine=if me==0 {
        let mut h=HostLockstep::new(transport,3,true); h.set_local_identity(ids[0]); h.set_client_identities(&[Some(ids[1]),Some(ids[2])]); Engine::Host(h)
    }else{ Engine::Client(ClientLockstep::new(transport,me as u8,Peer::Steam{id:ids[0],conn:None})) };
    let result=setup.and_then(|_| {
        let run=log.borrow().run.clone(); let mut buf=vec![0;256*1024];
        let mut armed=false; let mut go=false; let mut complete=false; let mut applied=0u64; let mut sample=0u32;
        let mut next_input=Instant::now(); let mut next_emit=Instant::now(); let mut last_progress=Instant::now();
        let mut wait_since:Option<Instant>=None; let mut last_stats=Instant::now(); let mut last_requests=0;
        loop {
            check_deadline(start,limit)?; callbacks.pump(&engine.transport().steam,log,ids);
            if armed && !go && fs::metadata("go").is_ok() { network_debug::relay(log,"go_before_begin"); go=true; last_progress=Instant::now(); event(log,"go",json!({"target_frames":target})); }
            // One production receive owner exists even before GO. No test P2P
            // is emitted before GO; the host waits for both authenticated inputs.
            match &mut engine { Engine::Host(h)=>h.poll(&mut buf),Engine::Client(c)=>{ c.pump_frames(&mut buf).map_err(|e|e.to_string())?; } }
            if !armed { network_debug::relay(log,"ready_before_publish"); armed=true; event(log,"armed",json!({"callback_count":callbacks.count,"receive_loop_active":true})); atomic("ready","ok").map_err(|e|e.to_string())?; }
            let now=Instant::now();
            if go && !complete && now>=next_input {
                if sample>=0xffffff { return Err("sample_limit".into()); }
                let bytes=input(&run,me,sample);
                match &mut engine { Engine::Host(h)=>h.set_local_input(Some(bytes.clone())),Engine::Client(c)=>c.send_input(&bytes).map_err(|e|e.to_string())? }
                event(log,"input_submitted",json!({"slot":me,"sample":sample,"bytes":hex(&bytes)})); sample+=1;
                // No catch-up burst of input submissions after a Windows pause.
                next_input=now+TICK;
            }
            if go && !complete {
                match &mut engine {
                    Engine::Host(h)=>{
                        if (applied>0 || h.saw_all_clients()) && now>=next_emit {
                            event(log,"frame_generation_start",json!({"seq":applied}));
                            let (seq,frame)=h.try_emit().ok_or("host_emit_refused")?;
                            if seq!=applied { return Err(format!("host_seq expected={applied} got={seq}")); }
                            h.transport_ref().app.borrow_mut().applied(seq,true,log.borrow().start.elapsed().as_micros());
                            record_frame(log,seq,&frame,"host")?; applied+=1; last_progress=now;
                            next_emit=now+TICK;
                        }
                    }
                    Engine::Client(c)=>{
                        for _ in 0..64 {
                            if applied>=target { break; }
                            let seq=c.expect_seq();
                            let Some(frame)=c.step_frame(&mut buf).map_err(|e|e.to_string())? else { break; };
                            if seq!=applied || c.expect_seq()!=seq+1 { return Err(format!("client_seq expected={applied} got={seq}")); }
                            c.transport_ref().app.borrow_mut().applied(seq,false,log.borrow().start.elapsed().as_micros());
                            record_frame(log,seq,&frame,"client")?; applied+=1; last_progress=now;
                            if let Some(at)=wait_since.take() { event(log,"frame_progress_resumed",json!({"seq":seq,"wait_us":at.elapsed().as_micros()})); }
                        }
                        if c.frame_requests_sent()!=last_requests { event(log,"repair_requests",json!({"total":c.frame_requests_sent(),"expect_seq":c.expect_seq(),"pending":c.pending_len()})); last_requests=c.frame_requests_sent(); }
                    }
                }
                if applied==target {
                    complete=true; event(log,"lockstep_complete",json!({"frames":applied,"highest_contiguous_seq":applied-1,"repair_requests":last_requests,"stats":engine.transport().send_stats()}));
                    callbacks.stats(log); atomic("complete","ok").map_err(|e|e.to_string())?;
                }else if last_progress.elapsed()>Duration::from_millis(250) && wait_since.is_none() {
                    wait_since=Some(last_progress); event(log,"waiting_frame",json!({"expect_seq":applied}));
                }
                if !complete && last_progress.elapsed()>Duration::from_secs(35) { event(log,"phase_timeout",json!({"expect_seq":applied,"reason":"no_frame_progress_35s"})); return Err(format!("frame_stall seq={applied}")); }
            }
            if last_stats.elapsed()>=Duration::from_millis(250) {
                callbacks.stats(log);
                engine.diagnostic_state(log);
                last_stats=Instant::now();
            }
            // After reaching the target keep servicing ReqFrame until all nodes
            // complete. Do not leave the lobby while peers are still consuming.
            if complete && fs::metadata("release").is_ok() { return Ok(()); }
            thread::sleep(Duration::from_millis(1));
        }
    });
    if let Err(reason)=&result {
        event(log,"diagnostic_drain",json!({"reason":reason,"seconds":45}));
        let drain=Instant::now(); let mut last_drain_stats=Instant::now(); engine.diagnostic_state(log); let mut buf=vec![0;256*1024];
        while drain.elapsed()<Duration::from_secs(45) && start.elapsed()<Duration::from_secs(limit) {
            callbacks.pump(&engine.transport().steam,log,ids);
            match &mut engine { Engine::Host(h)=>h.poll(&mut buf),Engine::Client(c)=>{ let _=c.pump_frames(&mut buf); } }
            if last_drain_stats.elapsed()>=Duration::from_millis(250) {callbacks.stats(log);engine.diagnostic_state(log);last_drain_stats=Instant::now();}
            thread::sleep(Duration::from_millis(5));
        }
    }
    event(log,"teardown_begin",json!({"perform_ok":result.is_ok()}));
    callbacks.stats(log); engine.diagnostic_state(log);
    if let Some(id)=lobby {
        event(log,"leave_lobby_begin",json!({"lobby_id":id.to_string()}));
        engine.transport().steam.matchmaking().leave_lobby(net_steam::steamworks::LobbyId::from_raw(id));
        event(log,"leave_lobby_end",json!({"lobby_id":id.to_string()}));
        event(log,"lobby_leave",json!({"lobby_id":id.to_string()}));
    }
    event(log,"debug_finish_begin",json!({}));
    engine.transport().debug.finish(log);
    event(log,"debug_finish_end",json!({}));
    event(log,"engine_drop_begin",json!({}));
    drop(engine);
    event(log,"engine_drop_end",json!({}));
    event(log,"perform_returning",json!({"perform_ok":result.is_ok()}));
    result
}
fn main() {
    let args:Vec<_>=env::args().collect();
    assert!((8..=10).contains(&args.len()),"steam_lockstep RUN NODE COMMIT A_ID,B_ID,C_ID TIMEOUT OUTPUT_DIR FRAMES [none|drop-c-200-once] [observe-only|auth-prewarm|auth-gate-only]");
    let mode=args.get(8).map(String::as_str).unwrap_or("none");
    assert!(matches!(mode,"none"|"drop-c-200-once"),"unknown fault mode");
    let auth_mode=args.get(9).map(String::as_str).unwrap_or("observe-only");
    assert!(matches!(auth_mode,"observe-only"|"auth-prewarm"|"auth-gate-only"),"unknown authentication mode");
    let me=["A","B","C"].iter().position(|n|*n==args[2]).expect("node");
    let ids:Vec<u64>=args[4].split(',').map(|s|s.parse().expect("SteamID")).collect();
    assert!(ids.len()==3 && ids.iter().all(|&id|id>0) && ids[0]!=ids[1] && ids[0]!=ids[2] && ids[1]!=ids[2]);
    let limit=args[5].parse().expect("timeout"); let target=args[7].parse().expect("frames");
    assert!((10..=300).contains(&limit) && (1..=12000).contains(&target));
    env::set_current_dir(&args[6]).unwrap();
    let log=Rc::new(RefCell::new(Log{file:File::create("events.jsonl").unwrap(),start:Instant::now(),run:args[1].clone(),node:args[2].clone(),commit:args[3].clone(),steam_id:None}));
    assert!(mode=="none" || target>201,"injection needs seq 201 to expose the gap");
    event(&log,"start",json!({"target_frames":target,"hz":60,"deadline_s":limit,"canonical":"LLF1/u64LE_seq/u32LE_count/(u8_slot,u32LE_len,bytes),sorted_slot","hash":"FNV1a64","fault_mode":mode}));
    event(&log,"authentication_mode",json!({"mode":auth_mode,"explicit_relay_init":false}));
    let result=perform(&log,me,&ids,limit,target,mode=="drop-c-200-once",auth_mode);
    event(&log,"main_after_perform",json!({"perform_ok":result.is_ok()}));
    let detail=json!({"status":if result.is_ok(){"PASS"}else{"FAIL"},"reason":result.as_ref().err()});
    event(&log,"result",detail.clone()); atomic("result.json",&detail.to_string()).unwrap();
    if result.is_err() { std::process::exit(1); }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn fault_only_omits_one_target_frame_once() {
        let c=Peer::Steam{id:300,conn:None}; let b=Peer::Steam{id:200,conn:None};
        let frame=Packet::Frame{seq:200,entries:vec![]}.encode();
        let mut gate=DropOnce{target:Some(c),fired:false};
        assert!(!gate.intercept(&frame,&b));
        assert!(!gate.intercept(&Packet::Frame{seq:201,entries:vec![]}.encode(),&c));
        assert!(!gate.intercept(&Packet::ReqFrame{seq:200}.encode(),&c));
        assert!(gate.intercept(&frame,&c));
        assert!(!gate.intercept(&frame,&c),"repair must reach the SDK");
        let mut disabled=DropOnce{target:None,fired:false};
        assert!(!disabled.intercept(&frame,&c));
    }
    #[test] fn canonical_sort_and_content() {
        let a=vec![(1,input("run",1,9)),(0,input("run",0,10))]; let mut b=a.clone(); b.reverse();
        assert_eq!(canonical(1,&a),canonical(1,&b)); assert_ne!(canonical(1,&a),canonical(2,&a));
        b[0].1[3]^=1; assert_ne!(canonical(1,&a),canonical(1,&b));
    }
    #[test] fn input_is_valid_varied_and_held_safe() {
        for slot in 0..3 { for sample in [0,1,600,3600] {
            let a=input("run",slot,sample); let p=game_core::netcode::decode_player_input(&a).unwrap();
            assert_eq!(encode_player_input(&p),a); assert_ne!(a,input("other",slot,sample));
            assert_ne!(a,input("run",slot,sample+1)); assert!(p.cast.is_none() && p.queued.is_empty() && !p.stop_move && !p.clear_queue);
        } }
    }
}
