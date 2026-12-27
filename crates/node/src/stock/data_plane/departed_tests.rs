//! The write logs of members that left for good: collected by the lowest
//! live member once published past, kept while anything in them is
//! unpublished and its head the departed member's
//! (docs/specs/stock-log-upkeep, departed members).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::lease::DeadOutcome;
use oss_stock_cluster_state::ClusterState;

use super::super::super::Bucket;
use super::super::super::departed::Departed;
use super::super::super::engine::Engine;
use super::super::super::log_upkeep::LogUpkeep;
use super::super::super::support::without_logs;
use super::{Member, copy, hybrid, hybrid_on, member_as, write};

/// Member-1, primary of `logs` with write `a` (published when `publish`),
/// then gone: its lease revoked by `by`, which reads the fleet.
fn departed(store: &Arc<Emulator>, publish: bool, by: &Member) -> Member {
    let state = hybrid();
    let gone = member_as(store, "member-1", "process-1");
    gone.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&gone.writers, "a").failure.is_none());
    if publish {
        let info = gone.writers.role.index_info("logs").unwrap();
        gone.writers.role.refresh(&info, 0).unwrap();
    }
    let outcome = by._bucket.membership.revoke_dead("member-1", "process-1");
    assert_eq!(outcome, DeadOutcome::Revoked);
    read_fleet(&by._bucket);
    gone
}

/// The fleet read the lease's renewal makes, leaving the dead leases.
fn read_fleet(bucket: &Bucket) {
    let refreshed = bucket.membership.refresh().unwrap();
    bucket.departed.set(refreshed.dead_with_epochs);
}

fn pass(bucket: &Bucket, state: ClusterState) -> Departed {
    let state = Some(Arc::new(state));
    Departed::over(
        bucket,
        Arc::new(AtomicBool::new(true)),
        Arc::new(move || state.clone()),
    )
}

/// The epochs member-1's lease names.
fn named(bucket: &Bucket) -> Vec<oss_format::NodeLogEpoch> {
    bucket
        .membership
        .read("member-1")
        .unwrap()
        .unwrap()
        .node_log
}

/// Whether slot 0 of each of `epochs` of member-1's log is in the store.
fn first_slots(bucket: &Bucket, epochs: &[oss_format::NodeLogEpoch]) -> Vec<bool> {
    let log = oss_writer::log::NodeLogStore::new(
        Arc::clone(&bucket.store),
        &bucket.config.base,
        "member-1",
    )
    .unwrap();
    epochs
        .iter()
        .map(|e| {
            let key = log.key(u64::try_from(e.epoch).unwrap(), 0).unwrap();
            bucket.store.head(&key).unwrap().is_some()
        })
        .collect()
}

fn requests(store: &Emulator) -> u64 {
    [
        S3Op::Get,
        S3Op::GetRange,
        S3Op::Head,
        S3Op::Put,
        S3Op::List,
        S3Op::Delete,
    ]
    .iter()
    .map(|op| store.meter().count(*op))
    .sum()
}

#[test]
fn a_departed_members_published_log_is_forgotten_then_deleted() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let _gone = departed(&store, true, &zero);
    let bucket = &zero._bucket;
    let epochs = named(bucket);
    assert!(!epochs.is_empty());
    assert!(first_slots(bucket, &epochs).iter().all(|&s| s));
    pass(bucket, hybrid_on("member-0")).tick(Instant::now());
    assert!(named(bucket).is_empty(), "the lease forgot them");
    assert!(first_slots(bucket, &epochs).iter().all(|&s| !s), "deleted");
}

#[test]
fn a_departed_members_unpublished_log_waits_for_its_head_to_be_taken() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let _gone = departed(&store, false, &zero);
    let bucket = &zero._bucket;
    let epochs = named(bucket);
    // Even a tombstoned index waits while the departed member holds its
    // head: a takeover may still replay it.
    let tombstoned = without_logs(hybrid_on("member-0"), 30, true);
    let pass = pass(bucket, tombstoned);
    let now = Instant::now();
    pass.tick(now);
    assert_eq!(named(bucket), epochs);
    assert!(first_slots(bucket, &epochs).iter().all(|&s| s));
    let before = requests(&store);
    pass.tick(now + Duration::from_secs(60));
    assert_eq!(requests(&store), before, "not due again for ten minutes");
    pass.tick(now + Duration::from_secs(601));
    assert!(requests(&store) > before, "judged again");
}

#[test]
fn an_unpublished_log_with_no_head_goes_only_once_its_index_is_tombstoned() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let _gone = departed(&store, false, &zero);
    let state = hybrid_on("member-0");
    let bucket = &zero._bucket;
    // The heads purged, as a reclaim of the deleted index does: nothing
    // is published, so only the tombstone lets the log go.
    let uuid = state
        .metadata
        .indices
        .get("logs")
        .unwrap()
        .settings
        .get("index.uuid");
    let removed = bucket
        .registers
        .head_registers(Arc::clone(&bucket.store), &bucket.config.base)
        .unwrap()
        .delete_all_of("logs", 1, uuid.unwrap())
        .unwrap();
    assert_eq!(removed, 1);
    let epochs = named(bucket);
    pass(bucket, state.clone()).tick(Instant::now());
    assert_eq!(named(bucket), epochs, "no proof of deletion");
    pass(bucket, without_logs(state, 30, true)).tick(Instant::now());
    assert!(named(bucket).is_empty());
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
fn a_member_the_state_lists_or_another_collector_leaves_it_unread() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let _gone = departed(&store, true, &zero);
    let bucket = &zero._bucket;
    let epochs = named(bucket);
    // A lower name with a live lease collects instead; one without a live
    // lease does not stand in the way.
    let _lower = member_as(&store, "a-member", "process-a");
    read_fleet(bucket);
    let listed = with_node(hybrid_on("member-0"), "member-1");
    let other = with_node(hybrid_on("member-0"), "a-member");
    for state in [listed, other] {
        let before = requests(&store);
        pass(bucket, state).tick(Instant::now());
        assert_eq!(requests(&store), before, "nothing read");
        assert_eq!(named(bucket), epochs);
    }
    let cut_off = with_node(hybrid_on("member-0"), "a-member-cut-off");
    pass(bucket, cut_off).tick(Instant::now());
    assert!(
        named(bucket).is_empty(),
        "collected past a lower, cut-off name"
    );
}

#[test]
fn a_member_back_under_the_name_keeps_its_log() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let _gone = departed(&store, true, &zero);
    let bucket = &zero._bucket;
    let epochs = named(bucket);
    // Back between the fleet read and the look, before the state lists it.
    let back = member_as(&store, "member-1", "process-2");
    pass(bucket, hybrid_on("member-0")).tick(Instant::now());
    // Its slots were settled and are deleted; the lease keeps naming the
    // epochs for the member's own restart settle, which drops them.
    assert_eq!(named(bucket), epochs, "the forget lost to the live lease");
    assert!(first_slots(bucket, &epochs).iter().all(|&s| !s));
    let state = Some(Arc::new(hybrid()));
    let settle = LogUpkeep::over(
        &back._bucket,
        Arc::new(AtomicBool::new(true)),
        Arc::new(move || state.clone()),
    );
    settle.tick(Instant::now());
    assert!(back._bucket.keeper.inherited().is_empty());
}

#[test]
fn a_failed_delete_leaves_the_log_named_and_a_collected_one_is_not_judged_again() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    let _gone = departed(&store, true, &zero);
    let bucket = &zero._bucket;
    let epochs = named(bucket);
    store.fail_next(S3Op::Delete, 1);
    let pass = pass(bucket, hybrid_on("member-0"));
    let now = Instant::now();
    pass.tick(now);
    assert_eq!(named(bucket), epochs, "named while owed");
    let before = requests(&store);
    pass.tick(now + Duration::from_secs(60));
    assert_eq!(requests(&store), before, "judged again in ten minutes");
    pass.tick(now + Duration::from_secs(601));
    assert!(named(bucket).is_empty());
    assert!(first_slots(bucket, &epochs).iter().all(|&s| !s), "deleted");
    // The fleet view still names the epochs: not judged again.
    let before = requests(&store);
    pass.tick(now + Duration::from_secs(1300));
    assert_eq!(requests(&store), before);
}

#[test]
fn no_departed_member_reads_nothing() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let zero = member_as(&store, "member-0", "process-0");
    read_fleet(&zero._bucket);
    let before = requests(&store);
    pass(&zero._bucket, hybrid_on("member-0")).tick(Instant::now());
    assert_eq!(requests(&store), before);
}

#[path = "departed_quorum_tests.rs"]
mod quorum;
