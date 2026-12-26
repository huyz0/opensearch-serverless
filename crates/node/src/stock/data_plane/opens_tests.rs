//! A state's opens run at once, as many as the engine allows, each
//! settled in plan order; a stop starts no more of them and keeps the
//! ones open held, and a panicking open lets go of what it took.

// ARITH: test deadlines and counts.
#![allow(clippy::arithmetic_side_effects, reason = "test deadlines")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::super::shard_actions::{SearchAsk, Searched};
use super::super::Plane;
use super::super::engine::{Engine, NoBucket};
use super::super::plan::{Assigned, Ledger};
use super::super::report::{FAILURE, Reporter, STARTED};
use super::super::support::{Recorder, test_state};
use super::super::{Closing, Later};
use super::{Opened, open_all};

/// An engine whose every open takes `pause` and waits (up to 5 s) until
/// `wave` run together, recording the most that ran at once; shard 1's
/// open is refused, shard 2's panics, and the first open sets `stop_on_open`.
struct Slow {
    at_once: usize,
    wave: usize,
    pause: Duration,
    running: AtomicUsize,
    peak: AtomicUsize,
    stop_on_open: Option<Arc<AtomicBool>>,
    /// Every open succeeds, the lower shards taking the longer.
    all_open: bool,
    /// Set once an open raised the stop: only the first one does.
    stopped_once: AtomicBool,
    calls: Mutex<Vec<String>>,
}

impl Slow {
    fn new(at_once: usize, wave: usize) -> Self {
        Self {
            at_once,
            wave,
            pause: Duration::from_millis(50),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            stop_on_open: None,
            all_open: false,
            stopped_once: AtomicBool::new(false),
            calls: Mutex::default(),
        }
    }

    fn calls(&self) -> Vec<String> {
        let mut calls = self.calls.lock().unwrap().clone();
        calls.sort();
        calls
    }
}

impl Engine for Slow {
    fn open(&self, _: &ClusterState, a: &Assigned) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("open {}", a.shard.id));
        if let Some(stop) = &self.stop_on_open
            && !self.stopped_once.swap(true, Ordering::SeqCst)
        {
            stop.store(true, Ordering::Release);
        }
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(5);
        while self.peak.load(Ordering::SeqCst) < self.wave && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let slower = if self.all_open {
            4 - a.shard.id.min(4)
        } else {
            1
        };
        std::thread::sleep(self.pause * u32::try_from(slower).unwrap());
        self.running.fetch_sub(1, Ordering::SeqCst);
        if self.all_open {
            return Ok(());
        }
        match a.shard.id {
            1 => Err("shard 1 is refused".to_owned()),
            2 => panic!("the open of shard 2 fails"),
            _ => Ok(()),
        }
    }

    fn promote(&self, s: &ClusterState, a: &Assigned) -> Result<(), String> {
        NoBucket.promote(s, a)
    }

    fn drop_deleted(&self, _: &ShardId) {}

    fn forget_deleted(&self, _: &ClusterState) {}

    fn close(&self, shard: &ShardId) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("close {}", shard.id));
    }

    fn opens_at_once(&self) -> usize {
        self.at_once
    }

    fn closes_at_once(&self) -> usize {
        // Not how many open at once: a wrapper must forward that itself.
        self.at_once + 100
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

/// A state assigning primaries of `logs` shards `0..n` to `rust-1`.
fn assigning(n: i32) -> ClusterState {
    let ids: Vec<String> = (0..n).map(|id| format!("a{id}")).collect();
    let placed: Vec<_> = (0..n)
        .map(|id| (id, true, state::INITIALIZING, ids[id as usize].as_str()))
        .collect();
    test_state(20, "rust-1", &placed)
}

/// The copies `state` assigns to `rust-1`, as the ledger plans them.
fn copies(state: &ClusterState) -> Vec<Assigned> {
    let mut copies: Vec<Assigned> = Ledger::default()
        .plan(state, "rust-1")
        .into_iter()
        .filter_map(|step| match step {
            super::super::plan::Step::Open(a) => Some(a),
            _ => None,
        })
        .collect();
    copies.sort_by_key(|a| a.shard.id);
    copies
}

fn plane(engine: Arc<Slow>) -> (Plane, Arc<Recorder>) {
    let reporter = Arc::new(Recorder::default());
    let plane = Plane {
        local: "rust-1".to_owned(),
        ledger: Arc::new(Mutex::new(Ledger::default())),
        settled: Arc::default(),
        engine: engine as Arc<dyn Engine>,
        reporter: Arc::clone(&reporter) as Arc<dyn Reporter>,
        stopping: Arc::default(),
        stop_by: Arc::default(),
    };
    (plane, reporter)
}

#[test]
fn a_states_opens_run_as_many_at_once_as_the_engine_allows_each_outcome_in_order() {
    let state = assigning(6);
    let copies = copies(&state);
    let engine = Slow::new(4, 4);
    let started = Instant::now();
    let (outcomes, at_once) = open_all(&engine, &state, &copies, &|| false);
    assert_eq!(at_once, 4);
    assert_eq!(engine.peak.load(Ordering::SeqCst), 4);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "no open waited out its wave"
    );
    assert_eq!(
        outcomes,
        vec![
            Opened::Open,
            Opened::Refused("shard 1 is refused".to_owned()),
            Opened::Panicked,
            Opened::Open,
            Opened::Open,
            Opened::Open,
        ]
    );
}

#[test]
fn an_engine_that_opens_one_at_a_time_opens_in_turn() {
    let state = assigning(3);
    let copies = copies(&state);
    let mut engine = Slow::new(1, 1);
    engine.pause = Duration::ZERO;
    let (outcomes, at_once) = open_all(&engine, &state, &copies, &|| false);
    assert_eq!(at_once, 1);
    assert_eq!(engine.peak.load(Ordering::SeqCst), 1);
    assert_eq!(outcomes.len(), 3);
    assert_eq!(engine.calls(), vec!["open 0", "open 1", "open 2"]);
}

#[test]
fn no_open_starts_once_the_member_is_stopping() {
    let state = assigning(3);
    let copies = copies(&state);
    let engine = Slow::new(4, 1);
    let (outcomes, _) = open_all(&engine, &state, &copies, &|| true);
    assert_eq!(outcomes, vec![Opened::NotRun; 3]);
    assert!(engine.calls().is_empty());
}

#[test]
fn a_plane_settles_each_open_and_lets_go_of_what_a_panicking_open_took() {
    let engine = Arc::new(Slow::new(4, 3));
    let (plane, reporter) = plane(Arc::clone(&engine));
    let state = assigning(3);
    assert!(plane.apply(&state));
    assert_eq!(engine.peak.load(Ordering::SeqCst), 3);
    assert_eq!(
        engine.calls(),
        vec!["close 2", "open 0", "open 1", "open 2"]
    );
    let mut sent: Vec<&str> = reporter.take().into_iter().map(|r| r.1).collect();
    sent.sort_unstable();
    assert_eq!(sent, vec![FAILURE, FAILURE, STARTED]);
    let ledger = plane.ledger.lock().unwrap();
    assert_eq!(ledger.held().count(), 1, "only shard 0 is held");
}

#[test]
fn a_stop_during_the_opens_keeps_each_open_copy_held_and_reports_none() {
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = Slow::new(1, 1);
    engine.pause = Duration::ZERO;
    engine.stop_on_open = Some(Arc::clone(&stop));
    let engine = Arc::new(engine);
    let (mut plane, reporter) = plane(Arc::clone(&engine));
    plane.stopping = stop;
    assert!(
        !plane.apply(&assigning(3)),
        "the reports owed were not sent"
    );
    // Shard 0 opened as the stop came: held, so the stop closes it; the
    // rest never started.
    assert_eq!(engine.calls(), vec!["open 0"]);
    assert!(reporter.take().is_empty());
    let ledger = plane.ledger.lock().unwrap();
    let held: Vec<i32> = ledger.held().map(|a| a.shard.id).collect();
    assert_eq!(held, vec![0]);
}

/// The shard each recorded report names, in the order sent.
fn reported(reporter: &Recorder) -> Vec<i32> {
    reporter
        .take()
        .into_iter()
        .map(|(_, action, body)| {
            assert_eq!(action, STARTED);
            oss_stock_wire::cluster_shard::StartedShardEntry::read(
                &mut oss_transport::stream::Input::new(&body),
            )
            .unwrap()
            .shard
            .id
        })
        .collect()
}

#[test]
fn copies_opened_at_once_are_reported_in_plan_order_whichever_opens_first() {
    let mut engine = Slow::new(4, 4);
    engine.all_open = true;
    let engine = Arc::new(engine);
    let (plane, reporter) = plane(Arc::clone(&engine));
    let state = assigning(4);
    let planned: Vec<i32> = Ledger::default()
        .plan(&state, "rust-1")
        .into_iter()
        .filter_map(|step| match step {
            super::super::plan::Step::Open(a) => Some(a.shard.id),
            _ => None,
        })
        .collect();
    assert!(plane.apply(&state));
    assert_eq!(engine.peak.load(Ordering::SeqCst), 4);
    assert_eq!(reported(&reporter), planned);
}

#[test]
fn a_stop_during_opens_at_once_starts_no_more_and_the_rest_open_on_the_next_state() {
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = Slow::new(2, 1);
    engine.all_open = true;
    engine.stop_on_open = Some(Arc::clone(&stop));
    let engine = Arc::new(engine);
    let (mut plane, reporter) = plane(Arc::clone(&engine));
    plane.stopping = Arc::clone(&stop);
    assert!(!plane.apply(&assigning(6)));
    // At most the two workers' first opens ran; each is held, none reported.
    let opened = engine.calls().len();
    assert!((1..=2).contains(&opened), "{opened} opens started");
    assert!(reporter.take().is_empty());
    assert_eq!(plane.ledger.lock().unwrap().held().count(), opened);
    // Not stopped after all: the next state opens the rest and reports
    // every copy started, those held at the stop too.
    engine.calls.lock().unwrap().clear();
    stop.store(false, Ordering::Release);
    let mut next = assigning(6);
    next.version = 21;
    let _ = plane.apply(&next);
    assert_eq!(plane.ledger.lock().unwrap().held().count(), 6);
    let mut started = reported(&reporter);
    started.sort_unstable();
    assert_eq!(started, vec![0, 1, 2, 3, 4, 5]);
}

#[test]
fn the_wrappers_forward_how_many_open_at_once() {
    let inner: Arc<dyn Engine> = Arc::new(Slow::new(7, 1));
    let later = Later::default();
    assert!(later.set(Arc::clone(&inner)));
    assert_eq!(later.opens_at_once(), 7);
    let closing = Closing::new(inner, Arc::new(|| None), Arc::new(|_: &str, _: u32| Ok(())));
    assert_eq!(closing.opens_at_once(), 7);
}
