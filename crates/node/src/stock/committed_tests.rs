//! Tests of the applied-state slot.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Committed;

fn state(version: i64) -> Arc<oss_stock_cluster_state::ClusterState> {
    Arc::new(super::super::data_plane::test_state(version, "rust-1", &[]))
}

fn soon(ms: u64) -> Instant {
    Instant::now()
        .checked_add(Duration::from_millis(ms))
        .unwrap()
}

#[test]
fn an_empty_slot_waits_to_its_deadline() {
    let slot = Committed::default();
    assert!(slot.get().is_none());
    let start = Instant::now();
    assert!(slot.wait_newer(None, soon(30)).is_none());
    assert!(start.elapsed() >= Duration::from_millis(30));
}

#[test]
fn a_newer_state_wakes_a_waiter() {
    let slot = Arc::new(Committed::default());
    slot.applied(state(3));
    let waiter = {
        let slot = Arc::clone(&slot);
        std::thread::spawn(move || slot.wait_newer(Some(3), soon(10_000)).map(|s| s.version))
    };
    std::thread::sleep(Duration::from_millis(20));
    slot.applied(state(4));
    assert_eq!(waiter.join().ok().flatten(), Some(4));
    // A version already passed answers at once.
    assert_eq!(
        slot.wait_newer(Some(2), soon(10_000)).map(|s| s.version),
        Some(4)
    );
}

#[test]
fn following_and_closing_are_changes() {
    let slot = Committed::default();
    let seen = slot.wait_change(u64::MAX, soon(0));
    assert!(seen.leader.is_none() && !seen.closed);
    slot.following(Some("m1".to_owned()));
    let next = slot.wait_change(seen.changes, soon(10_000));
    assert_eq!(next.leader.as_deref(), Some("m1"));
    assert_ne!(next.changes, seen.changes);
    // Unchanged, the wait ends at the deadline.
    assert_eq!(
        slot.wait_change(next.changes, soon(10)).changes,
        next.changes
    );
    slot.close();
    let closed = slot.wait_change(next.changes, soon(10_000));
    assert!(closed.closed);
    // A closed slot answers waiters at once.
    assert!(slot.wait_newer(Some(100), soon(10_000)).is_none());
}
