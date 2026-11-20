use net::transport::{Peer, Transport};
use net_steam::session::{lobby_member_ids, lobby_owner, LobbyProgress, SteamSession};
use std::{env, fs, thread, time::{Duration, Instant}};

fn run() -> Result<(), String> {
    let a: Vec<String> = env::args().collect();
    if a.len() != 8 { return Err("expected run node host initiator ids dir seconds".into()); }
    let index = |s: &str| ["A", "B", "C"].iter().position(|v| *v == s).expect("node");
    let (me, host, initiator) = (index(&a[2]),index(&a[3]),index(&a[4]));
    let ids: Vec<u64> = a[5].split(',').map(|s| s.parse().unwrap()).collect();
    let limit: u64 = a[7].parse().unwrap();
    env::set_current_dir(&a[6]).map_err(|e|e.to_string())?;
    let now=Instant::now();
    let log=|event:&str| { use std::io::Write; let mut f=fs::OpenOptions::new().create(true).append(true).open("events.jsonl").unwrap(); let utc=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(); writeln!(f,"{{\"utc_unix_ms\":{utc},\"mono_us\":{},\"run_id\":{:?},\"node\":{:?},\"event\":{:?}}}",now.elapsed().as_micros(),a[1],a[2],event).unwrap(); };
    let mut sess=SteamSession::init(908660,0).map_err(|e|e.to_string())?;
    let sid=sess.transport.steam_id();
    if ids.len()!=3 || sid!=ids[me] || sess.transport.app_id()!=908660 {return Err("identity mismatch".into())}
    log(&format!("identity node={} steam={} host={} initiator={} run={}",a[2],sid,a[3],a[4],a[1]));
    let mut pending=false; let mut lobby=None; let mut armed=false; let mut started=false;
    let mut sent=[false;3];let mut ack=[false;3];let mut failed=[false;3]; let mut deadline=None; let mut buf=[0u8;4096];
    let mut calls=0u64; let mut last=Instant::now(); let mut gap=Duration::ZERO; let mut states=std::collections::BTreeMap::new(); let mut last_stats=Instant::now();
    loop {
        gap=gap.max(last.elapsed()); last=Instant::now(); sess.run_callbacks(); calls+=1;
        if last_stats.elapsed()>=Duration::from_secs(1){log(&format!("callbacks count={calls} max_gap_us={}",gap.as_micros()));last_stats=Instant::now();}
        for e in sess.transport.drain_session_events(){log(&format!("sdk {e}"));}
        for p in (0..3).filter(|&p|p!=me){let identity=net_steam::steamworks::networking_types::NetworkingIdentity::new_steam_id(net_steam::steamworks::SteamId::from_raw(ids[p]));let (state,info,_)=sess.transport.networking_messages().get_session_connection_info(&identity);let s=format!("{state:?} {:?}",info.as_ref().map(|v|v.end_reason()));if states.get(&p)!=Some(&s){log(&format!("state peer={p} {s}"));states.insert(p,s);}}
        if now.elapsed()>Duration::from_secs(limit) {return Err("global_timeout".into())}
        if !pending { if me==host {sess.start_host_create(3,4000).map_err(|e|e.to_string())?;pending=true;}
            else if let Ok(s)=fs::read_to_string("join"){sess.start_join_by_id(s.trim().parse().map_err(|_|"lobby parse")?,2000,2).map_err(|e|e.to_string())?;pending=true;}}
        if pending&&lobby.is_none(){if let LobbyProgress::Done(r)=sess.tick_lobby(){let id=r.map_err(|e|e.to_string())?.raw();lobby=Some(id);fs::write("lobby",id.to_string()).unwrap();log(&format!("lobby {id}"));}}
        if let Some(id)=lobby {let members=lobby_member_ids(&sess.transport,id); if !armed && lobby_owner(&sess.transport,id)==ids[host]&&members.len()==3&&ids.iter().all(|p|members.contains(p)) { armed=true;log("armed");fs::write("ready","ok").unwrap();}}
        if armed&&!started&&fs::metadata("go").is_ok(){started=true;log("start");}
        while let Some((n,from))=sess.transport.recv_from(&mut buf).map_err(|e|e.to_string())? {
            let Peer::Steam{id,..}=from else {return Err("non steam".into())};
            let p=ids.iter().position(|&x|x==id).ok_or("unexpected peer")?;
            let s=std::str::from_utf8(&buf[..n]).map_err(|_|"utf8")?;
            if s==format!("{}:PING:{initiator}:{me}",a[1]) && p==initiator && me!=initiator {
                log(&format!("receive_ping peer={p}"));let reply=format!("{}:PONG:{me}:{initiator}",a[1]);
                sess.transport.send_to(reply.as_bytes(),&from).map_err(|e|e.to_string())?;log(&format!("reply peer={p}"));
            }else if s==format!("{}:PONG:{p}:{me}",a[1])&&me==initiator&&sent[p] {ack[p]=true;log(&format!("ack peer={p}"));}
            else {return Err(format!("unexpected message from {p}"))}
        }
        if started&&me==initiator&&deadline.is_none()&&!sent.iter().any(|s|*s){
            for p in (0..3).filter(|&p|p!=me) {let m=format!("{}:PING:{me}:{p}",a[1]);log(&format!("send_attempt peer={p}"));sess.transport.send_to(m.as_bytes(),&Peer::Steam{id:ids[p],conn:None}).map_err(|e|e.to_string())?;sent[p]=true;}
            deadline=Some(Instant::now());
        }
        if let Some(t)=deadline {if t.elapsed()>Duration::from_secs(35) {for p in 0..3 {if sent[p]&&!ack[p]{failed[p]=true}}; log(&format!("outcome ack={ack:?} timeout={failed:?}"));fs::write("complete",if failed.iter().any(|x|*x){"fail"}else{"ok"}).unwrap();deadline=None;}}
        if me==initiator && sent.iter().enumerate().all(|(p,s)|p==me||(*s&&ack[p])) && !std::path::Path::new("complete").exists(){log(&format!("outcome ack={ack:?}"));fs::write("complete","ok").unwrap();deadline=None;}
        if fs::metadata("release").is_ok(){if let Some(id)=lobby {sess.transport.matchmaking().leave_lobby(net_steam::steamworks::LobbyId::from_raw(id));}return Ok(())}
        thread::sleep(Duration::from_millis(10));
    }
}
fn main(){if let Err(e)=run(){eprintln!("FAIL {e}");std::process::exit(1)}}
