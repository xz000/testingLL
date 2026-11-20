//! Windowless, three-account Steam transport probe. Not the game's match state machine.
use net::transport::{Peer, Transport};
use net_steam::SteamTransport;
use std::collections::HashSet;
use std::env;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

const PREFIX: &str = "WARLOCK_HEADLESS_PROBE_V1";

fn parse_args(args: &[String]) -> Result<(u32, String, Vec<u64>), String> {
    if args.len() != 4 {
        return Err("usage: headless_steam_probe APP_ID RUN_TOKEN PEER_ID_1,PEER_ID_2".into());
    }
    let app_id = args[1].parse::<u32>().map_err(|_| "invalid AppID")?;
    if app_id == 0 { return Err("AppID must not be zero".into()); }
    let token = &args[2];
    if token.is_empty() || token.len() > 64 || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("RUN_TOKEN must be 1-64 ASCII letters, digits, '-' or '_'".into());
    }
    let peers = args[3].split(',').map(|s| s.parse::<u64>().map_err(|_| "invalid peer SteamID".to_string())).collect::<Result<Vec<_>, _>>()?;
    if peers.len() != 2 || peers[0] == 0 || peers[1] == 0 || peers[0] == peers[1] {
        return Err("provide exactly two distinct, nonzero peer SteamIDs".into());
    }
    Ok((app_id, token.clone(), peers))
}

fn parse_message<'a>(data: &'a [u8], token: &str) -> Option<&'a str> {
    let text = std::str::from_utf8(data).ok()?;
    let mut parts = text.split('|');
    if parts.next()? != PREFIX || parts.next()? != token { return None; }
    let kind = parts.next()?;
    if parts.next().is_some() || !matches!(kind, "PING" | "PONG") { return None; }
    Some(kind)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let (app_id, token, peers) = parse_args(&args).map_err(|s| io::Error::new(io::ErrorKind::InvalidInput, s))?;
    let mut transport = SteamTransport::init(app_id, 0)?;
    let me = transport.steam_id();
    if peers.contains(&me) { return Err("peer list must not include this account".into()); }
    println!("probe-start my_steam_id={me} run={token} peers={peers:?}");
    let ping = format!("{PREFIX}|{token}|PING");
    let pong = format!("{PREFIX}|{token}|PONG");
    let start = Instant::now();
    let timeout = Duration::from_secs(90);
    let mut last_send = None;
    let mut complete_since = None;
    let mut got_ping = HashSet::new();
    let mut got_pong = HashSet::new();
    let mut buf = [0u8; 4096];
    while start.elapsed() < timeout {
        transport.run_callbacks();
        if last_send.is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(500)) {
            for id in &peers { transport.send_to(ping.as_bytes(), &Peer::Steam { id: *id, conn: None })?; }
            last_send = Some(Instant::now());
        }
        while let Some((n, from)) = transport.recv_from(&mut buf)? {
            let Peer::Steam { id, .. } = from else { continue };
            if !peers.contains(&id) { continue; }
            match parse_message(&buf[..n], &token) {
                Some("PING") => {
                    if got_ping.insert(id) { println!("received-ping peer={id}"); }
                    transport.send_to(pong.as_bytes(), &from)?;
                }
                Some("PONG") => { if got_pong.insert(id) { println!("received-pong peer={id}"); } }
                _ => {}
            }
        }
        if got_ping.len() == 2 && got_pong.len() == 2 {
            let since = complete_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(5) {
                println!("PROBE_PASS bidirectional_peers=2");
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(format!("PROBE_TIMEOUT received_ping={} received_pong={}", got_ping.len(), got_pong.len()).into())
}

fn main() {
    if let Err(e) = run() { eprintln!("PROBE_ERROR {e}"); std::process::exit(1); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn args_reject_duplicate_peers_and_bad_token() {
        let a = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(parse_args(&a(&["probe", "1", "run-1", "10,20"])).is_ok());
        assert!(parse_args(&a(&["probe", "1", "run-1", "10,10"])).is_err());
        assert!(parse_args(&a(&["probe", "1", "run|1", "10,20"])).is_err());
    }
    #[test]
    fn messages_require_exact_run_and_kind() {
        assert_eq!(parse_message(b"WARLOCK_HEADLESS_PROBE_V1|abc|PING", "abc"), Some("PING"));
        assert_eq!(parse_message(b"WARLOCK_HEADLESS_PROBE_V1|other|PING", "abc"), None);
        assert_eq!(parse_message(b"WARLOCK_HEADLESS_PROBE_V1|abc|PING|extra", "abc"), None);
    }
}
