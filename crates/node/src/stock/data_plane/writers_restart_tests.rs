//! Tests of a stock member's takeover after a full restart: every member
//! is back under its `node.name`, so a head's holder is listed again, and
//! its lease, enrolled before the member joins, names its new process.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::Emulator;

use super::super::engine::Engine;
use super::tests::{Member, copy, found, hybrid, member, member_as, write};

/// Member-1's old process holding the primary with an acknowledged write,
/// its claim unexpired, and member-1 back as a new process.
fn restarted(store: &Arc<Emulator>) -> (Member, Member) {
    let state = hybrid();
    let old = member_as(store, "member-1", "process-1");
    old.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&old.writers, "a").failure.is_none());
    (old, member_as(store, "member-1", "process-2"))
}

/// The taker read the acknowledged write and writes; the old process,
/// paused rather than gone, is fenced out.
fn taken(old: &Member, taker: &Member) {
    assert!(
        found(&taker.writers, "a"),
        "the acknowledged write survives"
    );
    assert!(write(&taker.writers, "b").failure.is_none());
    assert!(
        write(&old.writers, "c").failure.is_some(),
        "the old process is fenced"
    );
    assert!(!found(&taker.writers, "c"));
}

/// Another member takes over within one retry, never waiting for the old
/// claim: the oracle sees member-1's lease name a later process than the
/// head's.
#[test]
fn another_member_takes_a_head_of_a_restarted_members_old_process() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let (old, _back) = restarted(&store);
    let two = member(&store, "member-2");
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let started = Instant::now();
    two.writers.promote(&state, &copy(&state, true)).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    taken(&old, &two);
}

/// The restarted member takes its own name's head at the next term without
/// asking the oracle, replaying the old process's log.
#[test]
fn a_restarted_member_takes_back_its_old_processs_head() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let (old, mut back) = restarted(&store);
    back.writers.hold_tries = 1;
    back.writers.open(&state, &copy(&state, true)).unwrap();
    taken(&old, &back);
}
