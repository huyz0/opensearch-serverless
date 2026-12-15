//! The requests and TLS connections a gateway may have to interrupt, and the
//! poll that interrupts them when the source revokes access.
use super::denial;
use oss_blob::branch::live::{Access, Ticket};
use oss_rest::{Denial, peer::Peer};
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

/// Wakes whoever waits on a registration; see `oss_edge::OutputWaker`.
pub(super) type Waker = Arc<dyn Fn() + Send + Sync>;

/// One admitted request or TLS connection.
pub(super) struct Running {
    pub(super) endpoint: Option<std::net::SocketAddr>,
    pub(super) buffered: std::sync::OnceLock<Arc<Ticket>>,
    pub(super) peer: Option<Peer>,
    pub(super) expires: AtomicU64,
    pub(super) cancelled: AtomicBool,
    /// The TLS connection waiting on this registration, woken when it ends
    /// or its deadline moves.
    pub(super) wake: std::sync::OnceLock<Waker>,
}

impl Running {
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(peer) = &self.peer {
            peer.cancel();
        }
        self.notify();
    }
    pub(super) fn expired(&self) -> bool {
        let end = self.expires.load(Ordering::Acquire);
        end != u64::MAX && crate::security_audit::wall_millis() >= end
    }
    pub(super) fn active(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire) && !self.expired()
    }
    /// The deadline, in wall-clock milliseconds, if there is one.
    #[cfg(feature = "edge")]
    pub(super) fn deadline(&self) -> Option<u64> {
        Some(self.expires.load(Ordering::Acquire)).filter(|end| *end != u64::MAX)
    }
    /// Moves the deadline earlier, never later, and wakes the waiter.
    pub(super) fn shorten(&self, end: u64) {
        self.expires.fetch_min(end, Ordering::AcqRel);
        self.notify();
    }
    fn notify(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }
}

/// The gateway's admitted work and its cancellation poll.
pub(super) struct Watch {
    pub(super) relay: Option<crate::boot::checkpoint::Relay>,
    pub(super) access: Access,
    pub(super) running: Mutex<Vec<Weak<Running>>>,
    /// How often a busy gateway reads the access register.
    pub(super) poll: Duration,
    /// The most requests, and separately TLS connections, tracked at once.
    pub(super) max: usize,
}

impl Watch {
    pub(super) fn new(
        relay: Option<crate::boot::checkpoint::Relay>,
        access: Access,
        poll: Duration,
        max: usize,
    ) -> Self {
        Self {
            relay,
            access,
            // ALLOC: one weak reference per tracked request and connection, at most 2 * max.
            running: Mutex::new(Vec::with_capacity(max.saturating_mul(2).min(4096))),
            poll,
            max,
        }
    }

    pub(super) fn track(
        self: &Arc<Self>,
        peer: Option<Peer>,
        endpoint: Option<std::net::SocketAddr>,
        expires: Option<u64>,
    ) -> Result<Arc<Running>, Denial> {
        let mut list = self.running.lock().map_err(|_| denial(503))?;
        let start = list.is_empty();
        if list.len() >= self.max {
            list.retain(|entry| entry.strong_count() != 0);
            let same = list
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|r| r.endpoint.is_some() == endpoint.is_some())
                .count();
            if same >= self.max {
                return Err(denial(503));
            }
        }
        if let Some(addr) = endpoint
            && list
                .iter()
                .filter_map(Weak::upgrade)
                .any(|r| r.endpoint == Some(addr))
        {
            return Err(denial(503));
        }
        if start {
            let watch = self.clone();
            std::thread::Builder::new()
                .name("branch-cancellation".into())
                .spawn(move || watch.poll())
                .map_err(|_| denial(503))?;
        }
        // ALLOC: one connection reference per admitted worker, capped at `max` per kind.
        let active = Arc::new(Running {
            peer,
            endpoint,
            buffered: std::sync::OnceLock::new(),
            expires: AtomicU64::new(expires.unwrap_or(u64::MAX)),
            cancelled: AtomicBool::new(false),
            wake: std::sync::OnceLock::new(),
        });
        list.push(Arc::downgrade(&active));
        Ok(active)
    }

    // Only the authenticated preface can bind output to a TLS socket.
    pub(super) fn bind(
        &self,
        addr: std::net::SocketAddr,
        expires: Option<u64>,
        ticket: &Arc<Ticket>,
    ) -> Result<(), Denial> {
        let list = self.running.lock().map_err(|_| denial(503))?;
        let output = list
            .iter()
            .filter_map(Weak::upgrade)
            .find(|r| r.endpoint == Some(addr))
            .ok_or_else(|| denial(503))?;
        drop(list);
        if let Some(end) = expires {
            output.shorten(end);
        }
        let registered = output.buffered.get_or_init(|| ticket.clone());
        if !Arc::ptr_eq(registered, ticket)
            || output.cancelled.load(Ordering::Acquire)
            || output.expired()
        {
            return Err(denial(503));
        }
        Ok(())
    }

    fn poll(&self) {
        let period = self.poll;
        // Leave room for a first peer timeout within the usual poll period.
        let mut delay = if self.relay.is_some() {
            period.checked_div(2).unwrap_or_default()
        } else {
            period
        };
        loop {
            std::thread::sleep(delay);
            delay = period;
            let Ok(mut list) = self.running.lock() else {
                return;
            };
            list.retain(|entry| entry.strong_count() != 0);
            if list.is_empty() {
                return;
            }
            // ALLOC: capture at most 2 * max weak references before the remote read.
            let mut snapshot = list.clone();
            drop(list);
            snapshot.retain(|entry| {
                entry
                    .upgrade()
                    .is_some_and(|r| r.peer.is_some() || r.buffered.get().is_some())
            });
            if snapshot.is_empty() {
                continue;
            }
            let started = std::time::Instant::now();
            let open = match &self.relay {
                Some(peer) => self.access.poll_via(|msg| peer.poll(msg)),
                None => self.access.accepting(),
            }
            .unwrap_or(false);
            if self.relay.is_some() {
                delay = period.saturating_sub(
                    started
                        .elapsed()
                        .min(period.checked_div(2).unwrap_or_default()),
                );
            }
            for request in snapshot.iter().filter_map(Weak::upgrade) {
                if !open || request.expired() {
                    request.cancel();
                }
            }
        }
    }
}
