//! What a node's transport has carried: frames and bytes sent and received,
//! and the sockets open, kept as plain atomics so a stats scrape reads them
//! without touching a socket. Each frame is counted once, where it is
//! written or read whole, so a call costs a few relaxed additions.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// The counters of one node's transport, server and client together.
#[derive(Debug, Default)]
pub struct Traffic {
    rx_count: AtomicU64,
    rx_bytes: AtomicU64,
    tx_count: AtomicU64,
    tx_bytes: AtomicU64,
    pub(crate) server_open: AtomicUsize,
    pub(crate) outbound: AtomicUsize,
}

/// A reading of [`Traffic`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrafficCounts {
    /// Inbound channels open now.
    pub server_open: usize,
    /// Outbound sockets open now.
    pub outbound: usize,
    /// Frames received.
    pub rx_count: u64,
    /// Bytes of the frames received, as they came on the wire.
    pub rx_bytes: u64,
    /// Frames sent.
    pub tx_count: u64,
    /// Bytes of the frames sent, as they went on the wire.
    pub tx_bytes: u64,
}

impl Traffic {
    /// A frame of `bytes` wire bytes was received.
    pub(crate) fn received(&self, bytes: usize) {
        self.rx_count.fetch_add(1, Ordering::Relaxed);
        self.rx_bytes
            .fetch_add(u64::try_from(bytes).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// A frame of `bytes` wire bytes was sent.
    pub(crate) fn sent(&self, bytes: usize) {
        self.tx_count.fetch_add(1, Ordering::Relaxed);
        self.tx_bytes
            .fetch_add(u64::try_from(bytes).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// The counters now. Each is read on its own, so a frame in flight may
    /// show in a count and not yet in its bytes.
    #[must_use]
    pub fn counts(&self) -> TrafficCounts {
        TrafficCounts {
            server_open: self.server_open.load(Ordering::Relaxed),
            outbound: self.outbound.load(Ordering::Relaxed),
            rx_count: self.rx_count.load(Ordering::Relaxed),
            rx_bytes: self.rx_bytes.load(Ordering::Relaxed),
            tx_count: self.tx_count.load(Ordering::Relaxed),
            tx_bytes: self.tx_bytes.load(Ordering::Relaxed),
        }
    }
}
