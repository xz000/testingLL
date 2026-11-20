//! Test-only Authentication/Relay observation. No changes to production startup.
use super::*;
use net_steam::steamworks::{sys, Callback};
use std::{collections::VecDeque, ffi::c_void, sync::{Mutex, OnceLock, atomic::{AtomicU64,Ordering}}};
type Avail=sys::ESteamNetworkingAvailability;
const CURRENT:Avail=Avail::k_ESteamNetworkingAvailability_Current;
enum Body { Auth(sys::SteamNetAuthenticationStatus_t), Relay(sys::SteamRelayNetworkStatus_t) }
struct Row { at:Instant, utc:SystemTime, body:Body }
struct Events { queue:Mutex<VecDeque<Row>>, dropped:AtomicU64 }
static EVENTS:OnceLock<Events>=OnceLock::new();
fn push(body:Body) {
    let row=Row{at:Instant::now(),utc:SystemTime::now(),body};
    if let Some(q)=EVENTS.get() {match q.queue.try_lock() {
        Ok(mut v) if v.len()<256=>v.push_back(row),
        _=>{q.dropped.fetch_add(1,Ordering::Relaxed);}
    }}
}
// The existing generated repr(C) types and IDs are used, following the same
// Callback::from_raw read_unaligned pattern as steamworks' impl_callback!.
// No handwritten ABI structs or conversions of private safe-wrapper layouts.
struct AuthCallback(sys::SteamNetAuthenticationStatus_t);
unsafe impl Callback for AuthCallback {
    const ID:i32=sys::SteamNetAuthenticationStatus_t_k_iCallback as i32;
    unsafe fn from_raw(p:*mut c_void)->Self {Self(p.cast::<sys::SteamNetAuthenticationStatus_t>().read_unaligned())}
}
struct RelayCallback(sys::SteamRelayNetworkStatus_t);
unsafe impl Callback for RelayCallback {
    const ID:i32=sys::SteamRelayNetworkStatus_t_k_iCallback as i32;
    unsafe fn from_raw(p:*mut c_void)->Self {Self(p.cast::<sys::SteamRelayNetworkStatus_t>().read_unaligned())}
}
pub fn install(t:&mut SteamTransport,log:&SharedLog) {
    EVENTS.get_or_init(||Events{queue:Mutex::new(VecDeque::with_capacity(256)),dropped:AtomicU64::new(0)});
    t.register_callback(|r:AuthCallback|push(Body::Auth(r.0)));
    // One handler per callback ID. Replaces the previous notice-only handler;
    // the complete generated Relay payload is copied before the SDK releases it.
    t.register_callback(|r:RelayCallback|push(Body::Relay(r.0)));
    event(log,"initialization_policy",json!({"explicit_auth_init":false,"explicit_relay_init":false,
        "auth_callback_id":AuthCallback::ID,"relay_callback_id":RelayCallback::ID,
        "callback_time_basis":"manual dispatch invocation, not SDK internal transition time"}));
}
fn raw_text(v:&[std::os::raw::c_char])->Value {
    json!({"debug_message":super::diagnostics::text(v),"debug_buffer_hex":hex(&v.iter().map(|&b|b as u8).collect::<Vec<_>>())})
}
fn auth_detail(s:&sys::SteamNetAuthenticationStatus_t)->Value {
    let mut v=raw_text(&s.m_debugMsg);v["availability_raw"]=json!(s.m_eAvail as i32);
    v["availability"]=json!(format!("{:?}",s.m_eAvail));v
}
fn relay_detail(s:&sys::SteamRelayNetworkStatus_t)->Value {
    let mut v=raw_text(&s.m_debugMsg);v["availability_raw"]=json!(s.m_eAvail as i32);
    v["availability"]=json!(format!("{:?}",s.m_eAvail));
    v["network_config_raw"]=json!(s.m_eAvailNetworkConfig as i32);
    v["any_relay_raw"]=json!(s.m_eAvailAnyRelay as i32);
    v["ping_measurement_in_progress"]=json!(s.m_bPingMeasurementInProgress!=0);v
}
pub fn drain(log:&SharedLog) {
    let Some(q)=EVENTS.get() else{return};
    let batch:Vec<_>=if let Ok(mut v)=q.queue.try_lock(){v.drain(..).collect()}else{Vec::new()};
    for r in batch {
        let (name,mut v)=match r.body {Body::Auth(s)=>("authentication_callback",auth_detail(&s)),Body::Relay(s)=>("relay_status_callback_full",relay_detail(&s))};
        v["callback_mono_us"]=json!(r.at.saturating_duration_since(log.borrow().start).as_micros());
        v["callback_utc_unix_ms"]=json!(r.utc.duration_since(UNIX_EPOCH).unwrap().as_millis());
        v["callback_to_log_us"]=json!(r.at.elapsed().as_micros());
        event(log,name,v);
    }
}
pub fn sample(log:&SharedLog,stage:&str)->i32 {
    unsafe {
        let sockets=sys::SteamAPI_SteamNetworkingSockets_SteamAPI_v012();
        if sockets.is_null(){event(log,"authentication_status_unavailable",json!({"stage":stage}));return 0;}
        let mut s:sys::SteamNetAuthenticationStatus_t=std::mem::zeroed();
        let returned=sys::SteamAPI_ISteamNetworkingSockets_GetAuthenticationStatus(sockets,&mut s);
        let mut v=auth_detail(&s);v["stage"]=json!(stage);v["returned_raw"]=json!(returned as i32);
        v["ready"]=json!(returned==CURRENT);v["query_thread"]=json!("main_API_thread");
        event(log,"authentication_status",v);returned as i32
    }
}
pub fn initialize(log:&SharedLog)->Result<(),String> {
    let before=log.borrow().start.elapsed().as_micros();
    event(log,"authentication_init_attempt",json!({"explicit_call_number":1}));
    unsafe {
        let sockets=sys::SteamAPI_SteamNetworkingSockets_SteamAPI_v012();
        if sockets.is_null(){return Err("authentication_preflight: sockets interface unavailable".into());}
        let r=sys::SteamAPI_ISteamNetworkingSockets_InitAuthentication(sockets);
        let after=log.borrow().start.elapsed().as_micros();
        event(log,"authentication_init_result",json!({"returned_raw":r as i32,"returned":format!("{r:?}"),
            "call_start_mono_us":before,"call_end_mono_us":after,"explicit_call_number":1}));
    }
    Ok(())
}
pub fn stats(log:&SharedLog) {if let Some(q)=EVENTS.get(){event(log,"readiness_callback_queue_stats",json!({"dropped":q.dropped.load(Ordering::Relaxed),"capacity":256}));}}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn authentication_callback_preserves_entire_generated_payload() {
        let mut raw:sys::SteamNetAuthenticationStatus_t=unsafe{std::mem::zeroed()};
        raw.m_eAvail=Avail::k_ESteamNetworkingAvailability_Failed;raw.m_debugMsg[0]=b'X' as _;raw.m_debugMsg[255]=42;
        let copied=unsafe{AuthCallback::from_raw((&mut raw as *mut sys::SteamNetAuthenticationStatus_t).cast())};
        raw.m_debugMsg[0]=0;assert_eq!(copied.0.m_debugMsg[0],b'X' as std::os::raw::c_char);assert_eq!(copied.0.m_debugMsg[255],42);
        assert_eq!(auth_detail(&copied.0)["availability_raw"],-101);
    }
    #[test] fn relay_callback_preserves_config_and_ping_state() {
        let mut raw:sys::SteamRelayNetworkStatus_t=unsafe{std::mem::zeroed()};
        raw.m_eAvail=CURRENT;raw.m_eAvailNetworkConfig=Avail::k_ESteamNetworkingAvailability_Waiting;raw.m_bPingMeasurementInProgress=1;
        let copied=unsafe{RelayCallback::from_raw((&mut raw as *mut sys::SteamRelayNetworkStatus_t).cast())};
        assert_eq!(relay_detail(&copied.0)["network_config_raw"],2);assert_eq!(relay_detail(&copied.0)["ping_measurement_in_progress"],true);
        assert_eq!(AuthCallback::ID,1222);
    }
}
