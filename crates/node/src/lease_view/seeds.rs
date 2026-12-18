//! Asking seeds: the addresses of `discovery.seed_hosts`, taken in turn.
//!
//! A seed is only an address: who answers there is learnt from the transport
//! handshake, and what it hands over is a view like any peer's. Host names are
//! resolved when a seed is asked, not once at start, so a seed that moved is
//! still found; a resolution runs on a thread of its own under the caller's
//! deadline, and at most one runs a host, so a hung resolver never holds the
//! lease thread, never piles up threads and never blocks another host.
//!
//! A node alone in its view asks seeds at every refresh. After a round that
//! got no view it waits before asking again, from [`MIN_BACKOFF`] doubling
//! to [`MAX_BACKOFF`], so a lone node or a list of dead seeds does not cost
//! the lease thread its timeouts every period.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The most addresses one seed name is tried at: a headless service names
/// every member, and one of them may be this node.
pub const MAX_ADDRESSES: usize = 8;

/// The first wait after a round of seeds gave no view.
pub const MIN_BACKOFF: Duration = Duration::from_secs(1);

/// The longest wait between rounds of seeds that gave no view.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// One seed: its `host:port` and whether a resolution of it is running.
#[derive(Debug)]
struct Host {
    name: String,
    resolving: Arc<AtomicBool>,
}

/// When seeds may be asked again.
#[derive(Debug, Default)]
struct Backoff {
    wait: Option<Duration>,
    until: Option<Instant>,
}

/// The seeds of one node, the next one to ask, and when they may be asked.
#[derive(Debug)]
pub struct Seeds {
    hosts: Vec<Host>,
    next: AtomicUsize,
    backoff: Mutex<Backoff>,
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
            hosts: hosts
                .into_iter()
                .map(|name| Host {
                    name,
                    resolving: Arc::default(),
                })
                .collect(),
            next: AtomicUsize::new(first),
            backoff: Mutex::default(),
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

    /// Whether seeds may be asked at `now`: not inside the wait after a
    /// round that gave no view.
    pub fn due(&self, now: Instant) -> bool {
        let backoff = self.backoff.lock().unwrap_or_else(PoisonError::into_inner);
        backoff.until.is_none_or(|until| now >= until)
    }

    /// Notes a round at `now`: one that gave a view clears the wait, one that
    /// gave none doubles it, within [`MIN_BACKOFF`] to [`MAX_BACKOFF`].
    pub fn answered(&self, now: Instant, gave: bool) {
        let mut backoff = self.backoff.lock().unwrap_or_else(PoisonError::into_inner);
        if gave {
            *backoff = Backoff::default();
            return;
        }
        let wait = backoff
            .wait
            .map_or(MIN_BACKOFF, |w| w.saturating_mul(2).min(MAX_BACKOFF));
        backoff.wait = Some(wait);
        backoff.until = now.checked_add(wait);
    }

    /// The addresses of the next seed in turn, at most [`MAX_ADDRESSES`],
    /// resolved within `timeout`; none when it does not resolve in time or
    /// a resolution of it is running.
    #[must_use]
    pub fn next(&self, timeout: Duration) -> Vec<SocketAddr> {
        let at = self.next.fetch_add(1, Ordering::Relaxed);
        let Some(host) = at
            .checked_rem(self.hosts.len())
            .and_then(|at| self.hosts.get(at))
        else {
            return Vec::new();
        };
        if let Ok(address) = host.name.parse::<SocketAddr>() {
            // ALLOC: one address.
            return vec![address];
        }
        if host.resolving.swap(true, Ordering::AcqRel) {
            return Vec::new();
        }
        let (tx, rx) = sync_channel(1);
        // ALLOC: the host name, once a seed name is resolved.
        let name = host.name.clone();
        let resolving = Arc::clone(&host.resolving);
        // The default stack: a resolver's NSS modules may need more than a
        // small one, and an overflow would end the process.
        let spawned = std::thread::Builder::new()
            .name("seed-resolve".to_owned())
            .spawn(move || {
                // ALLOC: at most MAX_ADDRESSES addresses.
                let found: Vec<SocketAddr> = name
                    .to_socket_addrs()
                    .map(|a| a.take(MAX_ADDRESSES).collect())
                    .unwrap_or_default();
                resolving.store(false, Ordering::Release);
                let _ = tx.try_send(found);
            });
        if spawned.is_err() {
            host.resolving.store(false, Ordering::Release);
            return Vec::new();
        }
        rx.recv_timeout(timeout).unwrap_or_default()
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
        let named = seeds.next(wait);
        assert!(
            !named.is_empty() && named.len() <= MAX_ADDRESSES,
            "{named:?}"
        );
        assert!(
            named
                .iter()
                .all(|a| a.port() == 9302 && a.ip().is_loopback())
        );
        assert_eq!(seeds.next(wait), ["127.0.0.1:9301".parse().unwrap()]);
        assert!(
            seeds.next(wait).iter().all(|a| a.port() == 9302),
            "round again"
        );
    }

    #[test]
    fn a_resolution_running_blocks_its_own_host_only_and_a_late_one_is_no_answer() {
        let seeds = Seeds::new(hosts(&["localhost:9300", "localhost:9301"]), 0).unwrap();
        seeds.hosts[0].resolving.store(true, Ordering::Release);
        let wait = Duration::from_secs(5);
        assert!(seeds.next(wait).is_empty(), "one at a time for a host");
        assert!(!seeds.next(wait).is_empty(), "another host resolves");
        seeds.hosts[0].resolving.store(false, Ordering::Release);
        let started = Instant::now();
        // A wait of nothing ends before the resolver can answer, mostly; when
        // it happened to answer at once the answer is still a good one.
        let late = seeds.next(Duration::ZERO);
        assert!(late.iter().all(|a| a.port() == 9300));
        while seeds.hosts[0].resolving.load(Ordering::Acquire) {
            assert!(started.elapsed() < wait, "the guard clears");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!seeds.next(wait).is_empty());
    }

    #[test]
    fn rounds_with_no_view_wait_longer_each_time_and_an_answer_clears_the_wait() {
        let seeds = Seeds::new(hosts(&["127.0.0.1:9300"]), 0).unwrap();
        let t0 = Instant::now();
        assert!(seeds.due(t0));
        seeds.answered(t0, false);
        assert!(!seeds.due(t0));
        assert!(!seeds.due(t0 + MIN_BACKOFF - Duration::from_millis(1)));
        assert!(seeds.due(t0 + MIN_BACKOFF));
        let t1 = t0 + MIN_BACKOFF;
        seeds.answered(t1, false);
        assert!(!seeds.due(t1 + MIN_BACKOFF));
        assert!(seeds.due(t1 + MIN_BACKOFF * 2), "doubled");
        for _ in 0..10 {
            seeds.answered(t1, false);
        }
        assert!(!seeds.due(t1 + MAX_BACKOFF - Duration::from_millis(1)));
        assert!(seeds.due(t1 + MAX_BACKOFF), "capped");
        seeds.answered(t1, true);
        assert!(seeds.due(t1), "an answer clears it");
        seeds.answered(t1, false);
        assert!(seeds.due(t1 + MIN_BACKOFF), "and starts the wait again");
    }
}
