use super::*;
use net_steam::{steamworks::{sys, networking_types::NetworkingIdentity}, transport_steam::diagnostics as sdk};
use std::collections::BTreeSet;

pub(super) fn text(a: &[std::os::raw::c_char]) -> String {
    String::from_utf8_lossy(&a.iter().take_while(|&&x|x!=0).map(|&x|x as u8).collect::<Vec<_>>()).into_owned()
}
fn identity(raw: sys::SteamNetworkingIdentity) -> Value {
    let i=NetworkingIdentity::from(raw);
    json!({"description":i.debug_string(),"steam_id":i.steam_id().map(|s|s.raw().to_string())})
}
pub fn info(i: sys::SteamNetConnectionInfo_t) -> Value {
    json!({"state":format!("{:?}",i.m_eState),"state_raw":i.m_eState as i32,
        "end_reason":i.m_eEndReason,"end_debug":text(&i.m_szEndDebug),
        "identity_remote":identity(i.m_identityRemote),"connection_description":text(&i.m_szConnectionDescription),
        "pop_remote":i.m_idPOPRemote,"pop_relay":i.m_idPOPRelay})
}
fn realtime(q: sys::SteamNetConnectionRealTimeStatus_t) -> Value {
    json!({"ping_ms":q.m_nPing,"quality_local":q.m_flConnectionQualityLocal,"quality_remote":q.m_flConnectionQualityRemote,
        "in_packets_per_sec":q.m_flInPacketsPerSec,"out_packets_per_sec":q.m_flOutPacketsPerSec,
        "in_bytes_per_sec":q.m_flInBytesPerSec,"out_bytes_per_sec":q.m_flOutBytesPerSec,
        "pending_reliable":q.m_cbPendingReliable,"pending_unreliable":q.m_cbPendingUnreliable,
        "sent_unacked_reliable":q.m_cbSentUnackedReliable,"queue_time_us":q.m_usecQueueTime,"max_jitter_us":q.m_usecMaxJitter})
}
pub fn sample(id:u64) -> Value {
    let s=sdk::snapshot(id);
    json!({"peer_steam_id":id.to_string(),"state":format!("{:?}",s.state),"state_raw":s.state as i32,
        "info":s.info.map(info),"realtime":s.realtime.map(realtime)})
}
pub fn callbacks(t:&SteamTransport,log:&SharedLog, latest:&mut BTreeMap<u64,Value>, sampled:&mut BTreeMap<u64,Instant>) {
    for row in t.drain_diagnostic_events() {
        let (name,detail)=match row.body {
            sdk::DiagnosticBody::Backend{name,result,still_retrying,failure_type} => ("steam_backend",json!({
                "callback":name,"result_raw":result.map(|r|r as i32),"result_name":result.map(|r|format!("{r:?}")),
                "still_retrying":still_retrying,"ipc_failure_type":failure_type,"servers_online_after_callback_pump":t.servers_online()})),
            sdk::DiagnosticBody::SessionFailed(i) => {
                network_debug::relay(log,"session_failed_after_callback_pump");
                let remote=NetworkingIdentity::from(i.m_identityRemote).steam_id().map(|s|s.raw());
                let previous=remote.and_then(|id|latest.get(&id).cloned());
                let current=remote.map(|id|{
                    let now=Instant::now(); let mut s=sample(id);
                    s["sample_interval_us"]=json!(sampled.insert(id,now).map(|at|now.duration_since(at).as_micros()));
                    s["sample_reason"]=json!("session_failed_immediate");
                    latest.insert(id,s.clone()); s
                });
                ("p2p_session_failed_detail",json!({"peer_steam_id":remote.map(|id|id.to_string()),"callback_info":info(i),"previous_sample":previous,"current_sample":current}))
            }
        };
        record_callback(log,name,detail,row.at,row.utc);
    }
}

fn record_callback(log:&SharedLog,name:&str,mut detail:Value,at:Instant,utc:SystemTime) {
    detail["callback_mono_us"]=json!(at.saturating_duration_since(log.borrow().start).as_micros());
    detail["callback_utc_unix_ms"]=json!(utc.duration_since(UNIX_EPOCH).unwrap().as_millis());
    detail["callback_to_log_us"]=json!(at.elapsed().as_micros());
    // Row mono_us stays in append order. Retain the earlier callback capture
    // timestamp in detail, rather than backdating a later JSONL row.
    event(log,name,detail);
}
pub fn backend_status() -> bool {
    unsafe {sys::SteamAPI_ISteamUser_BLoggedOn(sys::SteamAPI_SteamUser_v023())}
}

#[derive(Default)]
pub struct AppState {
    pub recv_calls:u64, pub recv_errors:u64, pub last_rx_us:Option<u128>, pub last_frame_seq:Option<u64>,
    pub inputs:BTreeMap<String,Value>, pub pending:BTreeSet<u64>, pub cache:BTreeSet<u64>,
    pub req_target:Option<u64>, pub last_req_us:Option<u128>, pub req_received:u64, pub cache_hits:u64,
    pub last_apply_us:Option<u128>, pub host_id:u64,
}
impl AppState {
    pub fn packet(&mut self,bytes:&[u8],peer:Peer,at:u128,tx:bool,log:&SharedLog) {
        match Packet::decode(bytes) {
            Some(Packet::Frame{seq,..}) if !tx && peer==Peer::Steam{id:self.host_id,conn:None} => {
                self.last_frame_seq=Some(seq); self.pending.insert(seq);
                while self.pending.len()>512 { self.pending.pop_last(); }
            }
            Some(Packet::ReqFrame{seq}) if tx => {self.req_target=Some(seq);self.last_req_us=Some(at);}
            Some(Packet::ReqFrame{seq}) => {
                self.req_received+=1; let hit=self.cache.contains(&seq);self.cache_hits+=u64::from(hit);
                event(log,"reqframe_received_diagnostic",json!({"peer":format!("{peer:?}"),"seq":seq,"cache_hit_observed":hit,"cache_min":self.cache.first(),"cache_max":self.cache.last(),"basis":"test_observed_generated_history_capacity_60_not_private_HostLockstep_accessor"}));
            }
            Some(Packet::Input{index,bytes}) if !tx => {
                let sample=bytes.get(1..9).map(|b|u64::from_be_bytes(b.try_into().unwrap())&0xffffff);
                self.inputs.insert(format!("{peer:?}"),json!({"mono_us":at,"slot":index,"sample_seq":sample}));
            }
            _=>{}
        }
    }
    pub fn applied(&mut self,seq:u64,host:bool,at:u128) {
        self.pending.remove(&seq); if self.req_target==Some(seq) {self.req_target=None;}
        self.last_apply_us=Some(at);
        if host {self.cache.insert(seq);while self.cache.len()>60 {self.cache.pop_first();}}
    }
    pub fn snapshot(&self,expect:u64,pending_actual:Option<usize>)->Value {
        let active:Vec<_>=self.pending.range(expect..).copied().collect();
        json!({"expect_seq":expect,"recv_calls":self.recv_calls,"recv_errors":self.recv_errors,"last_rx_us":self.last_rx_us,
            "last_frame_seq":self.last_frame_seq,"pending_count":pending_actual,"pending_min_observed":active.first(),"pending_max_observed":active.last(),"pending_observed_count":active.len(),"pending_count_matches_observation":pending_actual.map(|n|n==active.len()),
            "pending_range_basis":"decorator_authenticated_host_arrival_minus_applied; not_private_ClientLockstep_accessor",
            "reqframe_target_observed":self.req_target,"last_reqframe_tx_us":self.last_req_us,"last_apply_us":self.last_apply_us,
            "last_client_inputs":self.inputs,"reqframe_received":self.req_received,"cache_hits_observed":self.cache_hits})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn delayed_callback_keeps_append_time_monotonic() {
        let path=std::env::temp_dir().join(format!("ll-diag-{}-{}.jsonl",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        let start=Instant::now();
        let log=Rc::new(RefCell::new(Log{file:File::create(&path).unwrap(),start,run:"fixture".into(),node:"A".into(),commit:"fixture".into(),steam_id:Some(123)}));
        event(&log,"before",json!({}));
        record_callback(&log,"callback",json!({}),start,SystemTime::now());
        drop(log);
        let rows:Vec<Value>=fs::read_to_string(&path).unwrap().lines().map(|l|serde_json::from_str(l).unwrap()).collect();
        assert!(rows[1]["mono_us"].as_u64().unwrap()>=rows[0]["mono_us"].as_u64().unwrap());
        assert_eq!(rows[1]["detail"]["callback_mono_us"],0);
        fs::remove_file(path).unwrap();
    }
    #[test] fn callback_debug_fields_preserved() {
        let mut i:sys::SteamNetConnectionInfo_t=unsafe{std::mem::zeroed()};
        i.m_eEndReason=5003;i.m_szEndDebug[0]=b'X' as _;
        let row=info(i);assert_eq!(row["end_reason"],5003);assert_eq!(row["end_debug"],"X");
    }
    #[test] fn apply_clears_repair_and_bounds_history() {
        let mut s=AppState{req_target:Some(200),..Default::default()};s.pending.insert(201);
        s.applied(200,false,123);assert_eq!(s.req_target,None);assert!(s.pending.contains(&201));
        for seq in 0..600 {s.applied(seq,true,seq as u128);}
        assert_eq!(s.cache.len(),60);assert_eq!(s.cache.first(),Some(&540));
    }
}
