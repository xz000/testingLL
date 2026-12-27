//! Passive diagnostics using the existing SDK ABI. No reads from message queues.
use super::{record_session_event, SteamTransport};
use steamworks::{sys, Callback};
use std::{collections::VecDeque, ffi::c_void, sync::{Arc, Mutex, atomic::Ordering}, time::{Instant, SystemTime}};

pub struct DiagnosticEvent {
    pub at: Instant,
    pub utc: SystemTime,
    pub body: DiagnosticBody,
}
// Keep the SDK snapshot inline so capturing a failure needs no extra allocation.
#[allow(clippy::large_enum_variant)]
pub enum DiagnosticBody {
    Backend { name: &'static str, result: Option<sys::EResult>, still_retrying: Option<bool>, failure_type: Option<u8> },
    SessionFailed(sys::SteamNetConnectionInfo_t),
}
pub type Events = Arc<Mutex<VecDeque<DiagnosticEvent>>>;
fn push(q: &Events, body: DiagnosticBody) {
    let row = DiagnosticEvent { at: Instant::now(), utc: SystemTime::now(), body };
    let mut q = q.lock().unwrap();
    if q.len() == 256 { q.pop_front(); }
    q.push_back(row);
}
// Use Callback's documented raw conversion pattern. Read the generated ABI type
// unaligned, as steamworks' own impl_callback! does; never transmute safe wrappers.
macro_rules! raw_callback {
    ($name:ident, $raw:ident, $id:ident) => {
        struct $name(sys::$raw);
        unsafe impl Callback for $name {
            const ID: i32 = sys::$id as i32;
            unsafe fn from_raw(p: *mut c_void) -> Self { Self(p.cast::<sys::$raw>().read_unaligned()) }
        }
    };
}
raw_callback!(Disconnected, SteamServersDisconnected_t, SteamServersDisconnected_t_k_iCallback);
raw_callback!(Connected, SteamServersConnected_t, SteamServersConnected_t_k_iCallback);
raw_callback!(ConnectFailure, SteamServerConnectFailure_t, SteamServerConnectFailure_t_k_iCallback);
raw_callback!(IpcFailure, IPCFailure_t, IPCFailure_t_k_iCallback);
raw_callback!(SessionFailed, SteamNetworkingMessagesSessionFailed_t, SteamNetworkingMessagesSessionFailed_t_k_iCallback);

pub(super) fn install_backend(t: &mut SteamTransport) {
    let q=t.diagnostic_events.clone(); let flag=t.servers_online.clone();
    let history = t.member_history.clone();
    t.register_callback(move |cb: Disconnected| {
        flag.store(false, Ordering::Relaxed);
        if let Ok(mut h) = history.lock() { h.clear(); }
        push(&q, DiagnosticBody::Backend{name:"SteamServersDisconnected_t",result:Some(cb.0.m_eResult),still_retrying:None,failure_type:None});
        eprintln!("[steam] SteamServersDisconnected result={:?}",cb.0.m_eResult);
    });
    let q=t.diagnostic_events.clone(); let flag=t.servers_online.clone(); let refresh=t.lobby_refresh_requested.clone();
    t.register_callback(move |cb: Connected| {
        let _ = cb.0;
        flag.store(true, Ordering::Relaxed); refresh.store(true, Ordering::Relaxed);
        push(&q, DiagnosticBody::Backend{name:"SteamServersConnected_t",result:None,still_retrying:None,failure_type:None});
        eprintln!("[steam] SteamServersConnected");
    });
    let q=t.diagnostic_events.clone();
    t.register_callback(move |cb: ConnectFailure| push(&q, DiagnosticBody::Backend{name:"SteamServerConnectFailure_t",result:Some(cb.0.m_eResult),still_retrying:Some(cb.0.m_bStillRetrying),failure_type:None}));
    let q=t.diagnostic_events.clone();
    t.register_callback(move |cb: IpcFailure| push(&q, DiagnosticBody::Backend{name:"IPCFailure_t",result:None,still_retrying:None,failure_type:Some(cb.0.m_eFailureType)}));
}
pub(super) fn install_failure(client: &steamworks::Client, text: Arc<Mutex<VecDeque<String>>>, q: Events) -> steamworks::CallbackHandle {
    client.register_callback(move |cb: SessionFailed| {
        // Copy full callback info now. The main API thread queries the current
        // session immediately after run_callbacks, avoiding callback reentrancy.
        push(&q, DiagnosticBody::SessionFailed(cb.0.m_info));
        let info=cb.0.m_info;
        let remote=steamworks::networking_types::NetworkingIdentity::from(info.m_identityRemote).debug_string();
        let reason = steamworks::networking_types::NetConnectionEnd::from(info.m_eEndReason);
        let message=format!("failed remote={remote} state={:?} reason={reason:?} end_reason_raw={}",info.m_eState,info.m_eEndReason);
        eprintln!("[steam-p2p] networking session {message}");
        record_session_event(&text,message);
    })
}

pub struct Snapshot {
    pub state: sys::ESteamNetworkingConnectionState,
    pub info: Option<sys::SteamNetConnectionInfo_t>,
    pub realtime: Option<sys::SteamNetConnectionRealTimeStatus_t>,
}
/// Call on the same thread as run_callbacks. This query never opens a session.
pub fn snapshot(id: u64) -> Snapshot {
    unsafe {
        let mut identity: sys::SteamNetworkingIdentity=std::mem::zeroed();
        sys::SteamAPI_SteamNetworkingIdentity_SetSteamID64(&mut identity,id);
        let mut info=std::mem::zeroed(); let mut realtime=std::mem::zeroed();
        let state=sys::SteamAPI_ISteamNetworkingMessages_GetSessionConnectionInfo(
            sys::SteamAPI_SteamNetworkingMessages_SteamAPI_v002(), &identity, &mut info, &mut realtime);
        let valid=state != sys::ESteamNetworkingConnectionState::k_ESteamNetworkingConnectionState_None;
        Snapshot{state,info:valid.then_some(info),realtime:valid.then_some(realtime)}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn raw_backend_preserves_result_and_retry() {
        let mut raw=sys::SteamServerConnectFailure_t{m_eResult:sys::EResult::k_EResultNoConnection,m_bStillRetrying:true};
        let parsed=unsafe{ConnectFailure::from_raw((&mut raw as *mut sys::SteamServerConnectFailure_t).cast())};
        assert_eq!(parsed.0.m_eResult as i32,3); assert!(parsed.0.m_bStillRetrying);
    }
    #[test] fn callback_queue_is_bounded_and_ordered() {
        let q=Arc::new(Mutex::new(VecDeque::new()));
        for n in 0..300 {push(&q,DiagnosticBody::Backend{name:"test",result:None,still_retrying:None,failure_type:Some(n as u8)});}
        let q=q.lock().unwrap(); assert_eq!(q.len(),256);
        assert!(matches!(q.front().unwrap().body,DiagnosticBody::Backend{failure_type:Some(44),..}));
    }
}
