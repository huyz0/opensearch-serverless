//! The quorum logs of members that left for good: collected by the lowest
//! live member that writes one, once the S3 epochs are gone and nothing in
//! the log is needed (docs/specs/stock-log-upkeep, departed members).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::Emulator;
use oss_cluster::lease::DeadOutcome;
use oss_format::ShardKey;
use oss_janitor::JanitorError;
use oss_janitor::node_log::{FencedLog, FencedQuorumLog};
use oss_stock_cluster_state::ClusterState;

use super::super::super::super::engine::Engine;

use super::super::super::super::Bucket;
use super::super::super::super::departed::{Departed, QuorumReads};
use super::super::super::super::support::without_logs;
use super::super::{Member, copy, hybrid, hybrid_on, member_as, write};
use super::{named, read_fleet};

/// A departed member's quorum log as the fence finds it.
#[derive(Default)]
struct Log {
    /// The highest sequence number it holds of `logs` shard 0.
    held: i64,
    /// Whether the register swap forgetting the closed epochs lands.
    refused: bool,
    /// Whether the fence fails (no peer holds the runs).
    unreadable: bool,
    fences: AtomicUsize,
    forgets: AtomicUsize,
    dropped: Mutex<Vec<String>>,
}

struct Fenced<'a>(&'a Log, Arc<str>);

impl FencedLog for Fenced<'_> {
    fn named(&self) -> Result<Vec<ShardKey>, JanitorError> {
        Ok(vec![ShardKey {
            index_uuid: Arc::clone(&self.1),
            shard: 0,
            index_name: Some("logs".into()),
        }])
    }

    fn max_seq_no_of(&self, _: &ShardKey) -> Result<i64, JanitorError> {
        Ok(self.0.held)
    }

    fn ends(&self) -> Result<std::collections::BTreeMap<u64, u64>, JanitorError> {
        Ok(std::collections::BTreeMap::new())
    }
}

impl FencedQuorumLog for Fenced<'_> {
    fn forget(&self) -> Result<bool, JanitorError> {
        self.0.forgets.fetch_add(1, Ordering::SeqCst);
        Ok(!self.0.refused)
    }
}

/// The reads, shared with the test through an `Arc`.
struct Reads(Arc<Log>, Arc<str>);

impl QuorumReads for Reads {
    fn fence(&self, _: &str) -> Result<Box<dyn FencedQuorumLog + '_>, JanitorError> {
        self.0.fences.fetch_add(1, Ordering::SeqCst);
        if self.0.unreadable {
            return Err(JanitorError::Log("no peer holds the runs".into()));
        }
        Ok(Box::new(Fenced(&self.0, Arc::clone(&self.1))))
    }

    fn forget(&self, node: &str) {
        self.0.dropped.lock().unwrap().push(node.to_owned());
    }
}

fn uuid(state: &ClusterState) -> Arc<str> {
    let index = state.metadata.indices.get("logs").unwrap();
    index.settings.get("index.uuid").unwrap().into()
}

/// Writes `member`'s lease again saying it writes a quorum log.
fn writes_quorum(member: &Member) {
    let bucket = &member._bucket;
    let mut lease = bucket
        .membership
        .read(&bucket.config.node_id)
        .unwrap()
        .unwrap();
    lease.quorum_log = true;
    bucket.membership.renew(&lease).unwrap();
}

/// Member-0 and member-1 (that wrote `a` and
/// published it when `s3`) gone with its quorum log marker.
fn rig(store: &Arc<Emulator>, s3: bool) -> (Member, Member) {
    let zero = member_as(store, "member-0", "process-0");
    let gone = member_as(store, "member-1", "process-1");
    if s3 {
        let state = hybrid();
        gone.writers.open(&state, &copy(&state, true)).unwrap();
        assert!(write(&gone.writers, "a").failure.is_none());
        let info = gone.writers.role.index_info("logs").unwrap();
        gone.writers.role.refresh(&info, 0).unwrap();
    }
    writes_quorum(&gone);
    let outcome = zero._bucket.membership.revoke_dead("member-1", "process-1");
    assert_eq!(outcome, DeadOutcome::Revoked);
    read_fleet(&zero._bucket);
    (zero, gone)
}

/// As [`rig`], member-1's S3 epochs (the one its start opened) already
/// collected and the fleet read again.
fn s3_gone(store: &Arc<Emulator>) -> (Member, Member) {
    let (zero, gone) = rig(store, false);
    let bucket = &zero._bucket;
    let state = Some(Arc::new(hybrid_on("member-0")));
    Departed::over(
        bucket,
        Arc::new(AtomicBool::new(true)),
        Arc::new(move || state.clone()),
    )
    .tick(Instant::now());
    assert!(named(bucket).is_empty());
    read_fleet(bucket);
    (zero, gone)
}

fn pass(bucket: &Bucket, state: ClusterState, log: &Arc<Log>) -> Departed {
    let reads = Reads(Arc::clone(log), uuid(&hybrid()));
    let state = Some(Arc::new(state));
    Departed::over(
        bucket,
        Arc::new(AtomicBool::new(true)),
        Arc::new(move || state.clone()),
    )
    .with_quorum_reads(Box::new(reads))
}

/// Whether member-1's lease still carries its quorum log marker.
fn marked(bucket: &Bucket) -> bool {
    bucket
        .membership
        .read("member-1")
        .unwrap()
        .unwrap()
        .quorum_log
}

#[test]
fn a_settled_quorum_log_is_forgotten_and_its_marker_cleared() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    // The log holds nothing of the shard it names.
    let log = Arc::new(Log {
        held: -1,
        ..Log::default()
    });
    pass(bucket, hybrid_on("member-0"), &log).tick(Instant::now());
    assert_eq!(log.forgets.load(Ordering::SeqCst), 1, "the register forgot");
    assert!(!marked(bucket), "the marker cleared");
    assert_eq!(*log.dropped.lock().unwrap(), ["member-1"]);
}

#[test]
fn a_needed_quorum_log_stays_until_its_index_is_tombstoned() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let log = Arc::new(Log {
        held: 5,
        ..Log::default()
    });
    let state = hybrid_on("member-0");
    pass(bucket, state.clone(), &log).tick(Instant::now());
    assert_eq!(log.fences.load(Ordering::SeqCst), 1);
    assert_eq!(log.forgets.load(Ordering::SeqCst), 0, "nothing forgotten");
    assert!(marked(bucket));
    pass(bucket, without_logs(state, 30, true), &log).tick(Instant::now());
    assert!(!marked(bucket));
}

#[test]
fn a_register_that_moved_keeps_the_marker() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let log = Arc::new(Log {
        held: -1,
        refused: true,
        ..Log::default()
    });
    pass(bucket, hybrid_on("member-0"), &log).tick(Instant::now());
    assert_eq!(log.forgets.load(Ordering::SeqCst), 1);
    assert!(marked(bucket), "judged again on the next try");
    assert!(log.dropped.lock().unwrap().is_empty());
}

#[test]
fn the_s3_epochs_go_first_and_the_quorum_log_after_the_next_fleet_read() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = rig(&store, true);
    let bucket = &zero._bucket;
    assert!(!named(bucket).is_empty());
    // The log holds `a`, which the commit published.
    let log = Arc::new(Log {
        held: 0,
        ..Log::default()
    });
    let pass = pass(bucket, hybrid_on("member-0"), &log);
    pass.tick(Instant::now());
    assert!(named(bucket).is_empty(), "the S3 epochs collected");
    assert_eq!(
        log.fences.load(Ordering::SeqCst),
        0,
        "the quorum log not yet"
    );
    assert!(marked(bucket));
    read_fleet(bucket);
    pass.tick(Instant::now());
    assert!(!marked(bucket));
}

#[test]
fn a_member_back_under_the_name_leaves_its_log_unfenced() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let log = Arc::new(Log {
        held: -1,
        ..Log::default()
    });
    // Back between the fleet read and the look, before the state lists it.
    let back = member_as(&store, "member-1", "process-2");
    writes_quorum(&back);
    pass(bucket, hybrid_on("member-0"), &log).tick(Instant::now());
    assert_eq!(
        log.fences.load(Ordering::SeqCst),
        0,
        "its open epoch untouched"
    );
    assert!(marked(bucket));
}

#[test]
fn another_process_of_the_name_dead_too_leaves_the_log_to_the_next_fleet_read() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let log = Arc::new(Log {
        held: -1,
        ..Log::default()
    });
    let back = member_as(&store, "member-1", "process-2");
    writes_quorum(&back);
    let outcome = bucket.membership.revoke_dead("member-1", "process-2");
    assert_eq!(outcome, DeadOutcome::Revoked);
    pass(bucket, hybrid_on("member-0"), &log).tick(Instant::now());
    assert_eq!(
        log.fences.load(Ordering::SeqCst),
        0,
        "not the process judged"
    );
    assert!(marked(bucket));
}

#[test]
fn an_unreadable_log_keeps_the_marker_and_waits() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let log = Arc::new(Log {
        held: -1,
        unreadable: true,
        ..Log::default()
    });
    let pass = pass(bucket, hybrid_on("member-0"), &log);
    let now = Instant::now();
    pass.tick(now);
    pass.tick(now + Duration::from_secs(60));
    assert_eq!(log.fences.load(Ordering::SeqCst), 1, "waits ten minutes");
    assert!(marked(bucket));
    pass.tick(now + Duration::from_secs(601));
    assert_eq!(log.fences.load(Ordering::SeqCst), 2);
}

#[test]
fn a_collector_reading_no_quorum_log_reads_nothing() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let state = Some(Arc::new(hybrid_on("member-0")));
    let before = super::requests(&store);
    Departed::over(
        bucket,
        Arc::new(AtomicBool::new(true)),
        Arc::new(move || state.clone()),
    )
    .tick(Instant::now());
    assert_eq!(super::requests(&store), before);
    assert!(marked(bucket));
}

/// `state` also listing a node named `name`.
fn with_node(mut state: ClusterState, name: &str) -> ClusterState {
    let mut node = state.nodes.nodes.get("member-0").unwrap().clone();
    name.clone_into(&mut node.name);
    name.clone_into(&mut node.id);
    state.nodes.nodes.insert(name.to_owned(), node);
    state
}

#[test]
fn the_lowest_member_writing_a_quorum_log_collects_it() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store);
    let bucket = &zero._bucket;
    let log = Arc::new(Log {
        held: -1,
        ..Log::default()
    });
    // A lower name writing a quorum log collects instead.
    let lower = member_as(&store, "a-member", "process-a");
    writes_quorum(&lower);
    read_fleet(bucket);
    let state = with_node(hybrid_on("member-0"), "a-member");
    pass(bucket, state.clone(), &log).tick(Instant::now());
    assert_eq!(log.fences.load(Ordering::SeqCst), 0);
    // One writing none does not stand in the way.
    let store2 = Arc::new(Emulator::new(1 << 30, 7));
    let (zero, _gone) = s3_gone(&store2);
    let _plain = member_as(&store2, "a-member", "process-a");
    read_fleet(&zero._bucket);
    pass(&zero._bucket, state, &log).tick(Instant::now());
    assert!(
        !marked(&zero._bucket),
        "collected past a lower, plain member"
    );
}

#[test]
fn a_lease_the_fleet_read_found_dead_but_live_again_is_left_alone() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let alive = member_as(&store, "member-1", "process-1");
    writes_quorum(&alive);
    let bucket = &zero._bucket;
    // A stale fleet read: the same process, its lease live in the store.
    let lease = bucket.membership.read("member-1").unwrap().unwrap();
    bucket.departed.set(vec![lease]);
    let log = Arc::new(Log {
        held: -1,
        ..Log::default()
    });
    pass(bucket, hybrid_on("member-0"), &log).tick(Instant::now());
    assert_eq!(log.fences.load(Ordering::SeqCst), 0);
    assert!(marked(bucket));
}
