//! The writer thread of the zone-loss cases: writes until told to stop
//! and keeps what it saw.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::support;

/// What a writer thread saw: the ids acknowledged, each with its instant,
/// and the last refusal with how many writes were refused.
pub(crate) struct Seen {
    pub(crate) acked: Vec<(u32, Instant)>,
    pub(crate) refused: u32,
    /// Refusals that were not a 503.
    pub(crate) other: Vec<String>,
    pub(crate) last_refusal: String,
    /// When the last refused write was sent.
    pub(crate) last_refused_sent: Option<Instant>,
}

/// Writes documents 2, 3, ... to `addr` until `stop`, retrying an id
/// until it is acknowledged; only a 2xx counts.
pub(crate) fn write_until(addr: std::net::SocketAddr, stop: &AtomicBool) -> Seen {
    let mut seen = Seen {
        acked: Vec::new(),
        refused: 0,
        other: Vec::new(),
        last_refusal: String::new(),
        last_refused_sent: None,
    };
    let mut id = 2u32;
    while !stop.load(Ordering::Relaxed) {
        let body = format!(r#"{{"n":{id}}}"#);
        let sent = Instant::now();
        let put = support::request(
            addr,
            "PUT",
            &format!("/kept/_doc/{id}"),
            Some(body.as_bytes()),
        );
        if (200..300).contains(&put.status) {
            seen.acked.push((id, Instant::now()));
            id += 1;
        } else {
            seen.refused += 1;
            if put.status != 503 && seen.other.len() < 5 {
                seen.other.push(format!("{} {}", put.status, put.text()));
            }
            seen.last_refusal = format!("{} {}", put.status, put.text());
            seen.last_refused_sent = Some(sent);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    seen
}
