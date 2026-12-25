//! Tests of when the member renews its bucket node lease.

// ARITH: test deadlines a few seconds past now.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::super::super::committed::{Committed, Seen};
use super::super::support::test_state;
use super::{Fence, Fenced, Release, holds};

const LOCAL: &str = "rust-1";
const TICK: Duration = Duration::from_millis(5);

/// Counts renewals and records each release.
#[derive(Default)]
struct Recorder {
    renewals: AtomicUsize,
    revoked: AtomicBool,
    released: Mutex<Vec<Release>>,
}

impl Fenced for Recorder {
    fn renew_if_due(&self, _: Instant) {
        self.renewals.fetch_add(1, Ordering::AcqRel);
    }

    fn take_revoked(&self) -> bool {
        self.revoked.swap(false, Ordering::AcqRel)
    }

    fn release(&self, why: Release) {
        self.released.lock().unwrap().push(why);
    }
}

impl Recorder {
    fn renewals(&self) -> usize {
        self.renewals.load(Ordering::Acquire)
    }

    fn released(&self) -> Vec<Release> {
        self.released.lock().unwrap().clone()
    }
}

fn manager(state: &oss_stock_cluster_state::ClusterState) -> String {
    state.nodes.cluster_manager.clone().unwrap()
}

fn seen(listed: bool, leader: Option<&str>) -> Seen {
    let mut state = test_state(10, LOCAL, &[]);
    if !listed {
        state.nodes.nodes.remove(LOCAL);
    }
    let leader = leader.map_or_else(|| None, |l| Some(l.replace("{manager}", &manager(&state))));
    Seen {
        state: Some(Arc::new(state)),
        leader,
        closed: false,
        changes: 1,
    }
}

/// Waits until `done` holds, at most a few seconds.
fn eventually(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "not reached in time");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn only_a_listed_member_following_the_states_manager_holds() {
    assert_eq!(holds(&seen(true, Some("{manager}")), LOCAL), Ok(()));
    assert_eq!(
        holds(&seen(false, Some("{manager}")), LOCAL),
        Err(Release::NotListed)
    );
    assert_eq!(holds(&seen(true, None), LOCAL), Err(Release::NoManager));
    assert_eq!(
        holds(&seen(true, Some("another-manager")), LOCAL),
        Err(Release::NoManager)
    );
    let empty = Seen {
        state: None,
        leader: Some("m".to_owned()),
        closed: false,
        changes: 0,
    };
    assert_eq!(holds(&empty, LOCAL), Err(Release::NoManager));
}

#[test]
fn the_lease_is_renewed_only_while_held_and_let_go_once_when_not() {
    let committed = Arc::new(Committed::default());
    let recorder = Arc::new(Recorder::default());
    let fence = Fence::start(
        LOCAL.to_owned(),
        Arc::clone(&committed),
        Arc::clone(&recorder) as Arc<dyn Fenced>,
        TICK,
    )
    .unwrap();
    // Before a manager: no renewal, nothing to let go of.
    std::thread::sleep(TICK * 4);
    assert_eq!(recorder.renewals(), 0);
    assert!(recorder.released().is_empty());
    let state = test_state(10, LOCAL, &[]);
    let leader = manager(&state);
    committed.applied(Arc::new(state));
    committed.following(Some(leader.clone()));
    eventually(|| recorder.renewals() >= 2);
    // The manager lost: renewals stop and the shards go, once.
    committed.following(None);
    eventually(|| recorder.released() == vec![Release::NoManager]);
    let stopped = recorder.renewals();
    std::thread::sleep(TICK * 4);
    assert!(recorder.renewals() <= stopped.saturating_add(1));
    assert_eq!(recorder.released(), vec![Release::NoManager]);
    // Back with a state that does not list the member: still nothing held.
    let mut dropped = test_state(11, LOCAL, &[]);
    dropped.nodes.nodes.remove(LOCAL);
    committed.applied(Arc::new(dropped));
    committed.following(Some(leader.clone()));
    std::thread::sleep(TICK * 4);
    assert_eq!(recorder.released(), vec![Release::NoManager]);
    // Listed again, renewals resume; then removed, the shards go.
    committed.applied(Arc::new(test_state(12, LOCAL, &[])));
    let resumed = recorder.renewals();
    eventually(|| recorder.renewals() > resumed.saturating_add(1));
    let mut removed = test_state(13, LOCAL, &[]);
    removed.nodes.nodes.remove(LOCAL);
    committed.applied(Arc::new(removed));
    eventually(|| recorder.released().len() == 2);
    assert_eq!(recorder.released()[1], Release::NotListed);
    drop(fence);
    assert_eq!(recorder.released().last(), Some(&Release::Stopping));
}

#[test]
fn a_revoked_lease_lets_go_of_the_shards() {
    let committed = Arc::new(Committed::default());
    let recorder = Arc::new(Recorder::default());
    let state = test_state(10, LOCAL, &[]);
    let leader = manager(&state);
    committed.applied(Arc::new(state));
    committed.following(Some(leader));
    let fence = Fence::start(
        LOCAL.to_owned(),
        Arc::clone(&committed),
        Arc::clone(&recorder) as Arc<dyn Fenced>,
        TICK,
    )
    .unwrap();
    eventually(|| recorder.renewals() >= 1);
    recorder.revoked.store(true, Ordering::Release);
    eventually(|| recorder.released() == vec![Release::Revoked]);
    drop(fence);
    assert_eq!(
        recorder.released(),
        vec![Release::Revoked, Release::Stopping]
    );
}
