//! A stopping member's closes: bounded by the stop's deadline, as many at
//! once as the engine allows, and a panicking close not stopping the rest.

// ARITH: test deadlines and counts.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::super::committed::Committed;
use super::super::super::shard_actions::{Copy, SearchAsk, Searched};
use super::super::DataPlane;
use super::super::engine::{Engine, NoBucket};
use super::super::plan::{Assigned, Ledger};
use super::super::report::Reporter;
use super::super::support::Recorder;
use super::{Closes, MOST_AT_ONCE, close_all};

/// An engine whose every close takes `pause`, at most `at_once` at a time,
/// recording the most that ran together; a close of shard 0 panics when
/// `panics` is set. With `wave` set, a close first waits (up to 5 s) until
/// that many run together, so a late-starting worker is still counted.
struct Slow {
    pause: Duration,
    at_once: usize,
    panics: bool,
    wave: Option<usize>,
    running: AtomicUsize,
    peak: AtomicUsize,
    closed: Mutex<Vec<i32>>,
}

impl Slow {
    fn new(pause: Duration, at_once: usize) -> Self {
        Self {
            pause,
            at_once,
            panics: false,
            wave: None,
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            closed: Mutex::default(),
        }
    }
}

impl Engine for Slow {
    fn open(&self, s: &ClusterState, a: &Assigned) -> Result<(), String> {
        NoBucket.open(s, a)
    }

    fn promote(&self, s: &ClusterState, a: &Assigned) -> Result<(), String> {
        NoBucket.promote(s, a)
    }

    fn drop_deleted(&self, _: &ShardId) {}

    fn forget_deleted(&self, _: &ClusterState) {}

    fn close(&self, shard: &ShardId) {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        if let Some(wave) = self.wave {
            let until = Instant::now() + Duration::from_secs(5);
            while self.peak.load(Ordering::SeqCst) < wave && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        std::thread::sleep(self.pause);
        self.running.fetch_sub(1, Ordering::SeqCst);
        assert!(
            !(self.panics && shard.id == 0),
            "the close of shard 0 fails"
        );
        self.closed.lock().unwrap().push(shard.id);
    }

    fn closes_at_once(&self) -> usize {
        self.at_once
    }

    fn bulk(&self, r: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        NoBucket.bulk(r)
    }

    fn get(&self, r: &GetRequest) -> Result<GetResponse, RemoteException> {
        NoBucket.get(r)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        NoBucket.search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        NoBucket.refresh(shard)
    }

    fn stats(&self, s: &ShardId, f: &CommonStatsFlags) -> Result<CommonStats, RemoteException> {
        NoBucket.stats(s, f)
    }
}

/// A ledger holding shards `0..n` of one index.
fn holding(n: i32) -> Mutex<Ledger> {
    let mut ledger = Ledger::default();
    for id in 0..n {
        ledger.opened(Assigned {
            shard: ShardId {
                index: Index {
                    name: "logs".into(),
                    uuid: "logs-uuid".into(),
                },
                id,
            },
            copy: Copy {
                allocation_id: format!("a{id}"),
                primary: true,
                primary_term: 1,
            },
            initializing: true,
            relocation_target: false,
            recovery: "existing",
            closed: false,
        });
    }
    Mutex::new(ledger)
}

// docs/specs/stock-ebs AC-19
#[test]
fn a_stop_closes_as_many_copies_at_once_as_the_engine_allows() {
    let ledger = holding(16);
    let mut engine = Slow::new(Duration::from_millis(300), 8);
    engine.wave = Some(8);
    let started = Instant::now();
    let done = close_all(&ledger, &engine, None);
    assert_eq!(
        done,
        Closes {
            closed: 16,
            left: 0
        }
    );
    assert_eq!(engine.peak.load(Ordering::SeqCst), 8);
    // Two waves of eight, not sixteen closes one after another (4.8 s).
    assert!(
        started.elapsed() < Duration::from_millis(3_000),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(ledger.lock().unwrap().held().count(), 0);
}

// docs/specs/stock-ebs AC-19
#[test]
fn a_stop_starts_no_close_past_its_deadline_and_leaves_those_copies_held() {
    let ledger = holding(10);
    let engine = Slow::new(Duration::from_millis(500), 1);
    let started = Instant::now();
    let done = close_all(
        &ledger,
        &engine,
        Some(started + Duration::from_millis(1_250)),
    );
    // Closes start at 0, 500 and 1,000 ms; the fourth would start past 1,250.
    assert_eq!(done, Closes { closed: 3, left: 7 });
    assert!(
        started.elapsed() < Duration::from_millis(2_500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(ledger.lock().unwrap().held().count(), 7, "left held");
}

#[test]
fn a_close_that_panics_does_not_stop_the_others() {
    let ledger = holding(4);
    let mut engine = Slow::new(Duration::ZERO, 2);
    engine.panics = true;
    let done = close_all(&ledger, &engine, None);
    assert_eq!(done, Closes { closed: 4, left: 0 });
    let mut closed = engine.closed.lock().unwrap().clone();
    closed.sort_unstable();
    assert_eq!(closed, [1, 2, 3]);
}

#[test]
fn no_more_closes_run_at_once_than_the_ceiling_and_none_with_nothing_held() {
    let engine = Slow::new(Duration::from_millis(20), usize::MAX);
    let done = close_all(&holding(MOST_AT_ONCE as i32 * 2), &engine, None);
    assert_eq!(done.closed, MOST_AT_ONCE * 2);
    assert!(engine.peak.load(Ordering::SeqCst) <= MOST_AT_ONCE);
    let idle = Slow::new(Duration::ZERO, 0);
    assert_eq!(
        close_all(&holding(0), &idle, None),
        Closes { closed: 0, left: 0 }
    );
}

// docs/specs/stock-ebs AC-19
#[test]
fn a_deadline_set_before_the_plane_wakes_bounds_the_planes_closes() {
    let engine = Arc::new(Slow::new(Duration::from_millis(300), 1));
    let committed = Arc::new(Committed::default());
    let plane = DataPlane::start(
        "rust-1".to_owned(),
        Arc::clone(&committed),
        (Arc::new(holding(6)), Arc::default()),
        (
            Arc::clone(&engine) as Arc<dyn Engine>,
            Arc::new(Recorder::default()) as Arc<dyn Reporter>,
        ),
    )
    .unwrap();
    // As a member's stop begins: the deadline, then the reads end, which
    // wakes the plane to close its copies.
    plane.stop_by(Instant::now() + Duration::from_millis(450));
    committed.close();
    drop(plane);
    let closed = engine.closed.lock().unwrap().len();
    assert!((1..6).contains(&closed), "{closed} of 6 closed");
}
