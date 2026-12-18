//! Asking seeds: the addresses of `discovery.seed_hosts`, taken in turn.
//!
//! A seed is only an address: who answers there is learnt from the transport
//! handshake, and what it hands over is a view like any peer's. Host names are
//! resolved when a seed is asked, not once at start, so a seed that moved is
//! still found; a resolution runs on a thread of its own under the caller's
//! deadline, and at most one runs at a time, so a hung resolver never holds
//! the lease thread and never piles up threads.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::time::Duration;

/// The seeds of one node, the next one to ask, and the guard on its
/// resolutions.
#[derive(Debug)]
pub struct Seeds {
    hosts: Vec<String>,
    next: AtomicUsize,
    resolving: Arc<AtomicBool>,
}

impl Seeds {
    /// The seeds `hosts` lists (`host:port` each), asked in turn from the one
    /// `roll` picks, or `None` for none: nodes started together start on
    /// different seeds, and each node tries every seed before one twice.
    #[must_use]
    pub fn new(hosts: Vec<String>, roll: u64) -> Option<Self> {
        let len = u64::try_from(hosts.len()).ok()?;
        let first = usize::try_from(roll.checked_rem(len)?).ok()?;
        Some(Self {
            hosts,
            next: AtomicUsize::new(first),
            resolving: Arc::default(),
        })
    }

    /// How many seeds there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    /// Whether there are none; never, as [`Seeds::new`] refuses an empty list.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// The address of the next seed in turn, resolved within `timeout`;
    /// `None` when it does not resolve in time or a resolution is running.
    #[must_use]
    pub fn next(&self, timeout: Duration) -> Option<SocketAddr> {
        let at = self.next.fetch_add(1, Ordering::Relaxed);
        let host = self.hosts.get(at.checked_rem(self.hosts.len())?)?;
        if let Ok(address) = host.parse::<SocketAddr>() {
            return Some(address);
        }
        if self.resolving.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (tx, rx) = sync_channel(1);
        // ALLOC: the host name, once a seed name is resolved.
        let name = host.clone();
        let resolving = Arc::clone(&self.resolving);
        let spawned = std::thread::Builder::new()
            .name("seed-resolve".to_owned())
            .stack_size(64 * 1024)
            .spawn(move || {
                let first = name.to_socket_addrs().ok().and_then(|mut a| a.next());
                resolving.store(false, Ordering::Release);
                let _ = tx.try_send(first);
            });
        if spawned.is_err() {
            self.resolving.store(false, Ordering::Release);
            return None;
        }
        rx.recv_timeout(timeout).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(list: &[&str]) -> Vec<String> {
        list.iter().map(|h| (*h).to_owned()).collect()
    }

    #[test]
    fn seeds_are_asked_in_turn_from_the_rolled_one_and_a_name_is_resolved() {
        assert!(Seeds::new(Vec::new(), 0).is_none());
        let seeds = Seeds::new(hosts(&["127.0.0.1:9301", "localhost:9302"]), 3).unwrap();
        assert_eq!(seeds.len(), 2);
        assert!(!seeds.is_empty());
        let wait = Duration::from_secs(5);
        let named = seeds.next(wait).expect("localhost resolves");
        assert_eq!(named.port(), 9302, "3 picks the second");
        assert!(named.ip().is_loopback());
        assert_eq!(seeds.next(wait), Some("127.0.0.1:9301".parse().unwrap()));
        assert_eq!(
            seeds.next(wait).map(|a| a.port()),
            Some(9302),
            "round again"
        );
    }

    #[test]
    fn a_resolution_running_is_not_started_twice_and_a_late_one_is_no_answer() {
        let seeds = Seeds::new(hosts(&["localhost:9300"]), 0).unwrap();
        seeds.resolving.store(true, Ordering::Release);
        assert_eq!(seeds.next(Duration::from_secs(5)), None, "one at a time");
        seeds.resolving.store(false, Ordering::Release);
        assert_eq!(seeds.next(Duration::ZERO), None, "no time to wait");
        let started = std::time::Instant::now();
        while seeds.resolving.load(Ordering::Acquire) {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the guard clears"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(seeds.next(Duration::from_secs(5)).is_some());
    }
}
