//! Test-only networking diagnostics. Uses the exact generated 0.13.0 ABI.
//! The SDK callback never calls Steam, writes files, or waits for a lock.
use super::*;
use net_steam::steamworks::sys;
use std::{collections::VecDeque, ffi::CStr, sync::{Mutex, OnceLock, atomic::{AtomicBool, AtomicU64, Ordering}}};

const CAPACITY: usize = 1024;
const BYTE_BUDGET: usize = 4 * 1024 * 1024;
struct Message { at:Instant, utc:SystemTime, level:i32, bytes:Vec<u8>, relay_notice:bool }
struct Buffer { rows:VecDeque<Message>, bytes:usize }
struct Sink {
    buffer:Mutex<Buffer>, captured:AtomicU64, full:AtomicU64,
    contended:AtomicU64, allocation:AtomicU64, max_callback_us:AtomicU64,
}
impl Sink {
    fn new()->Self { Self{buffer:Mutex::new(Buffer{rows:VecDeque::with_capacity(CAPACITY),bytes:0}),
        captured:AtomicU64::new(0),full:AtomicU64::new(0),contended:AtomicU64::new(0),allocation:AtomicU64::new(0),max_callback_us:AtomicU64::new(0)} }
    fn capture(&self,level:i32,bytes:&[u8],at:Instant,utc:SystemTime,relay_notice:bool) {
        match self.buffer.try_lock() {
            Ok(mut b)=>{
                if b.rows.len()==CAPACITY || bytes.len()>BYTE_BUDGET.saturating_sub(b.bytes) {self.full.fetch_add(1,Ordering::Relaxed);}
                else {
                    let mut owned=Vec::new();
                    if owned.try_reserve_exact(bytes.len()).is_err() {self.allocation.fetch_add(1,Ordering::Relaxed);}
                    else {
                        owned.extend_from_slice(bytes); b.bytes+=owned.len();
                        b.rows.push_back(Message{at,utc,level,bytes:owned,relay_notice});self.captured.fetch_add(1,Ordering::Relaxed);
                    }
                }
            }
            Err(_)=>{self.contended.fetch_add(1,Ordering::Relaxed);}
        }
        self.max_callback_us.fetch_max(at.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,Ordering::Relaxed);
    }
    fn take(&self)->Vec<Message> {
        let mut out=Vec::with_capacity(64);
        if let Ok(mut b)=self.buffer.try_lock() {for _ in 0..64 {if let Some(r)=b.rows.pop_front(){b.bytes-=r.bytes.len();out.push(r);}else{break;}}}
        out
    }
    fn stats(&self)->Value {
        let depth=self.buffer.try_lock().ok().map(|b|(b.rows.len(),b.bytes));
        json!({"captured":self.captured.load(Ordering::Relaxed),"dropped_full_or_byte_budget":self.full.load(Ordering::Relaxed),
            "dropped_contended_or_poisoned":self.contended.load(Ordering::Relaxed),"dropped_allocation":self.allocation.load(Ordering::Relaxed),
            "max_callback_us":self.max_callback_us.load(Ordering::Relaxed),"queue_depth_and_bytes":depth,"capacity":CAPACITY,"byte_budget":BYTE_BUDGET})
    }
}
static SINK:OnceLock<Sink>=OnceLock::new();
// Signature checked by the generated FSteamNetworkingSocketsDebugOutput alias.
// No handwritten extern declarations, function-pointer casts, or transmute.
unsafe extern "C" fn sdk_output(level:sys::ESteamNetworkingSocketsDebugOutputType,ptr:*const std::os::raw::c_char) {
    let at=Instant::now();let utc=SystemTime::now();
    if let Some(s)=SINK.get() {
        let bytes=if ptr.is_null(){&[]}else{CStr::from_ptr(ptr).to_bytes()};
        s.capture(level as i32,bytes,at,utc,false);
    }
}
const SDK_CALLBACK:sys::FSteamNetworkingSocketsDebugOutput=Some(sdk_output);

pub struct Guard { active:AtomicBool }
impl Guard {
    pub fn install(t:&mut SteamTransport,log:&SharedLog)->Result<Self,String> {
        SINK.get_or_init(Sink::new);
        unsafe {
            let utils=sys::SteamAPI_SteamNetworkingUtils_SteamAPI_v004();
            if utils.is_null(){return Err("SteamNetworkingUtils_v004 unavailable".into());}
            sys::SteamAPI_ISteamNetworkingUtils_SetDebugOutputFunction(utils,
                sys::ESteamNetworkingSocketsDebugOutputType::k_ESteamNetworkingSocketsDebugOutputType_Msg,SDK_CALLBACK);
        }
        // Use an existing safe Callback implementation, without accessing its
        // private layout. Observe the notice, then query details on the main thread.
        super::readiness::install(t,log);
        event(log,"network_debug_enabled",json!({"level":"Msg","level_raw":5,"capacity":CAPACITY,"byte_budget":BYTE_BUDGET,
            "queue":"bounded Mutex::try_lock; drop on contention; no blocking lock","explicit_relay_init":false}));
        Ok(Self{active:AtomicBool::new(true)})
    }
    fn stop(&self) {
        if self.active.swap(false,Ordering::Relaxed) {unsafe {
            sys::SteamAPI_ISteamNetworkingUtils_SetDebugOutputFunction(sys::SteamAPI_SteamNetworkingUtils_SteamAPI_v004(),
                sys::ESteamNetworkingSocketsDebugOutputType::k_ESteamNetworkingSocketsDebugOutputType_None,None);
        }}
    }
    pub fn finish(&self,log:&SharedLog) {
        self.stop();
        for _ in 0..(CAPACITY/64+1) {drain(log);}
        stats(log);
    }
}
impl Drop for Guard {fn drop(&mut self){self.stop();}}

fn message_detail(r:&Message,start:Instant)->Value {
    let utf8=std::str::from_utf8(&r.bytes);
    json!({"level_raw":r.level,"level_name":match r.level {1=>"Bug",2=>"Error",3=>"Important",4=>"Warning",5=>"Msg",6=>"Verbose",7=>"Debug",8=>"Everything",_=>"Other"},
        "message":String::from_utf8_lossy(&r.bytes),"raw_bytes_hex_if_invalid_utf8":if utf8.is_err(){Some(hex(&r.bytes))}else{None},
        "callback_mono_us":r.at.saturating_duration_since(start).as_micros(),"callback_utc_unix_ms":r.utc.duration_since(UNIX_EPOCH).unwrap().as_millis(),
        "callback_to_log_us":r.at.elapsed().as_micros(),"timestamp_semantics":"SDK callback invocation; row mono_us/utc_unix_ms are main-thread log write time"})
}
pub fn drain(log:&SharedLog) {
    super::readiness::drain(log);
    if let Some(s)=SINK.get() {for r in s.take(){
        let detail=message_detail(&r,log.borrow().start);
        if r.relay_notice {event(log,"relay_status_callback",detail);relay(log,"relay_callback_main_thread_query");}
        else {event(log,"steam_network_debug",detail);}
    }}
}
pub fn stats(log:&SharedLog){super::readiness::stats(log);if let Some(s)=SINK.get(){event(log,"network_debug_queue_stats",s.stats());}}

/// Observation only: do NOT call InitRelayNetworkAccess or CheckPingDataUpToDate.
pub fn relay(log:&SharedLog,stage:&str) {
    super::readiness::sample(log,stage);
    unsafe {
        let utils=sys::SteamAPI_SteamNetworkingUtils_SteamAPI_v004();
        let mut status:sys::SteamRelayNetworkStatus_t=std::mem::zeroed();
        let avail=sys::SteamAPI_ISteamNetworkingUtils_GetRelayNetworkStatus(utils,&mut status);
        let mut location:sys::SteamNetworkPingLocation_t=std::mem::zeroed();
        let age=sys::SteamAPI_ISteamNetworkingUtils_GetLocalPingLocation(utils,&mut location);
        event(log,"relay_status",json!({"stage":stage,"availability_raw":avail as i32,"availability":format!("{avail:?}"),
            "network_config_raw":status.m_eAvailNetworkConfig as i32,"network_config":format!("{:?}",status.m_eAvailNetworkConfig),
            "any_relay_raw":status.m_eAvailAnyRelay as i32,"any_relay":format!("{:?}",status.m_eAvailAnyRelay),
            "debug_message":super::diagnostics::text(&status.m_debugMsg),"ping_measurement_in_progress":status.m_bPingMeasurementInProgress!=0,
            "ping_location_available":age>=0.0,"ping_location_age_s":age,
            "measurement_source":"SteamRelayNetworkStatus_t.m_bPingMeasurementInProgress; no IsPingMeasurementInProgress API in this SDK",
            "explicit_relay_init":false,"query_thread":"main_API_thread"}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn bounded_queue_preserves_order_and_counts_full() {
        let s=Sink::new();for _ in 0..CAPACITY+7{s.capture(5,b"original SDK text\n",Instant::now(),SystemTime::now(),false);}
        assert_eq!(s.captured.load(Ordering::Relaxed),CAPACITY as u64);assert_eq!(s.full.load(Ordering::Relaxed),7);
        assert_eq!(s.take()[0].bytes,b"original SDK text\n");
    }
    #[test] fn contended_callback_returns_without_waiting() {
        let s=Sink::new();let _held=s.buffer.lock().unwrap();
        s.capture(4,b"text",Instant::now(),SystemTime::now(),false);
        assert_eq!(s.contended.load(Ordering::Relaxed),1);
    }
    #[test] fn callback_copies_text_and_keeps_capture_time_separate() {
        let s=Sink::new();let origin=Instant::now();let raw=std::ffi::CString::new("SDK owned temporary").unwrap();
        let bytes=unsafe{CStr::from_ptr(raw.as_ptr()).to_bytes()};
        s.capture(4,bytes,origin,SystemTime::now(),false);drop(raw);
        let r=s.take().pop().unwrap();assert_eq!(r.bytes,b"SDK owned temporary");
        assert_eq!(message_detail(&r,origin)["callback_mono_us"],0);
    }
    #[test] fn concurrent_producers_account_for_every_message() {
        let s=std::sync::Arc::new(Sink::new());let threads:Vec<_>=(0..4).map(|_|{let s=s.clone();std::thread::spawn(move||{
            for _ in 0..1000{s.capture(5,b"thread",Instant::now(),SystemTime::now(),false);}
        })}).collect();for t in threads{t.join().unwrap();}
        assert_eq!(s.captured.load(Ordering::Relaxed)+s.full.load(Ordering::Relaxed)+s.contended.load(Ordering::Relaxed),4000);
        assert!(s.buffer.lock().unwrap().rows.len()<=CAPACITY);
    }
    #[test] fn byte_budget_drops_whole_message_without_truncation() {
        let s=Sink::new();s.capture(5,&vec![b'x';BYTE_BUDGET+1],Instant::now(),SystemTime::now(),false);
        assert_eq!(s.full.load(Ordering::Relaxed),1);assert!(s.take().is_empty());
    }
}
