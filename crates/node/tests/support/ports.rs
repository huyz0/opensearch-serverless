//! Ports for node processes a test starts and must name before they bind:
//! voters list each other's transport addresses up front.
//!
//! A port taken by binding to port 0 and closing again is in the kernel's
//! ephemeral range, where any outgoing connection or another test's
//! `bind(0)` may take it before the node binds it; a node then fails to
//! start, or the test speaks HTTP to another process's listener. These
//! ports come from below that range instead, each handed out once per test
//! process and checked free when handed out. Test processes start their
//! search far apart by process id, but two may still check the same port
//! free before either node binds it.

use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};

/// The first port handed out: above the well-known and registered
/// services a test machine runs.
const LOW: u32 = 10_000;

/// One past the last: Linux's ephemeral range starts at 32768.
const HIGH: u32 = 32_000;

/// A port no other call in this process has returned, free now, and below
/// the ephemeral range.
///
/// # Panics
///
/// When no port in the range is free.
pub fn spare_port() -> u16 {
    // Test processes started together begin far apart, by process id.
    static NEXT: AtomicU32 = AtomicU32::new(u32::MAX);
    let span = HIGH - LOW;
    let _ = NEXT.compare_exchange(
        u32::MAX,
        std::process::id().wrapping_mul(7_919) % span,
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    for _ in 0..span {
        let offset = NEXT.fetch_add(1, Ordering::Relaxed) % span;
        let port = u16::try_from(LOW + offset).expect("below 32000");
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port between {LOW} and {HIGH}");
}
