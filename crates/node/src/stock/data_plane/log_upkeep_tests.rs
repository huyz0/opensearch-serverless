//! The write-log epochs a member's earlier process left: dropped from the
//! lease once published past, then deleted; kept while anything in them is
//! unpublished and its index is not proven deleted
//! (docs/specs/stock-log-upkeep).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_stock_cluster_state::ClusterState;

use super::super::super::Bucket;
use super::super::super::engine::Engine;
use super::super::super::log_upkeep::LogUpkeep;
use super::super::super::support::without_logs;
use super::{Member, copy, found, hybrid, member_as, write};

/// Member-1's first process, primary of `logs` with write `a`, published
/// when `publish`; and member-1 back as a second process.
fn restarted(store: &Arc<Emulator>, publish: bool) -> (Member, Member) {
    let state = hybrid();
    let old = member_as(store, "member-1", "process-1");
    old.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&old.writers, "a").failure.is_none());
    if publish {
        let info = old.writers.role.index_info("logs").unwrap();
        old.writers.role.refresh(&info, 0).unwrap();
    }
    (old, member_as(store, "member-1", "process-2"))
}

fn upkeep(bucket: &Bucket, state: Option<ClusterState>, holding: bool) -> LogUpkeep {
    let state = state.map(Arc::new);
    LogUpkeep::over(
        bucket,
        Arc::new(AtomicBool::new(holding)),
        Arc::new(move || state.clone()),
    )
}

/// The epochs member-1's lease register names below the second process's.
fn earlier_named(bucket: &Bucket) -> usize {
    let lease = bucket.membership.read("member-1").unwrap().unwrap();
    let first = i64::try_from(bucket.first_epoch).unwrap();
    lease.node_log.iter().filter(|e| e.epoch < first).count()
}

/// Whether slot 0 of each inherited epoch is still in the log.
fn first_slots(bucket: &Bucket, epochs: &[i64]) -> Vec<bool> {
    epochs
        .iter()
        .map(|&e| {
            let key = bucket.log.key(u64::try_from(e).unwrap(), 0).unwrap();
            bucket.store.head(&key).unwrap().is_some()
        })
        .collect()
}

#[test]
fn published_epochs_leave_the_lease_then_their_slots_go() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (_old, back) = restarted(&store, true);
    let bucket = &back._bucket;
    let inherited: Vec<i64> = bucket.keeper.inherited().iter().map(|e| e.epoch).collect();
    assert!(
        !inherited.is_empty(),
        "the first process's epoch is inherited"
    );
    let pass = upkeep(bucket, Some(hybrid()), true);
    let now = Instant::now();
    pass.tick(now);
    assert!(
        bucket.keeper.inherited().is_empty(),
        "dropped from later leases"
    );
    assert_eq!(first_slots(bucket, &inherited), vec![true; inherited.len()]);
    pass.tick(now);
    assert_eq!(
        first_slots(bucket, &inherited),
        vec![true; inherited.len()],
        "kept until a lease without them lands"
    );
    bucket.keeper.renew(&bucket.committer).unwrap();
    assert_eq!(earlier_named(bucket), 0);
    pass.tick(now);
    assert_eq!(
        first_slots(bucket, &inherited),
        vec![false; inherited.len()]
    );
}

#[test]
fn an_unpublished_write_keeps_the_epochs_until_taken_and_published() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (_old, mut back) = restarted(&store, false);
    let bucket = &back._bucket;
    let inherited = bucket.keeper.inherited();
    assert!(!inherited.is_empty());
    // A state that no longer lists the index, without a tombstone, proves
    // nothing; one that tombstones it still waits for the earlier
    // process's head.
    let state = hybrid();
    for (judged, tombstone) in [
        (hybrid(), false),
        (without_logs(state.clone(), 30, false), false),
        (without_logs(state.clone(), 30, true), true),
    ] {
        let pass = upkeep(bucket, Some(judged), true);
        pass.tick(Instant::now());
        assert_eq!(
            bucket.keeper.inherited(),
            inherited,
            "tombstone {tombstone}"
        );
    }
    // Taken back by the new process, replayed and published: settled.
    back.writers.hold_tries = 1;
    back.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(found(&back.writers, "a"));
    let info = back.writers.role.index_info("logs").unwrap();
    back.writers.role.refresh(&info, 0).unwrap();
    let bucket = &back._bucket;
    let pass = upkeep(bucket, Some(state), true);
    pass.tick(Instant::now());
    assert!(bucket.keeper.inherited().is_empty());
}

#[test]
fn a_judgment_that_keeps_them_waits_and_a_shut_gate_reads_nothing() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (_old, back) = restarted(&store, false);
    let bucket = &back._bucket;
    let requests = || {
        [S3Op::Get, S3Op::GetRange, S3Op::Head, S3Op::Put, S3Op::List]
            .iter()
            .map(|op| store.meter().count(*op))
            .sum::<u64>()
    };
    for (state, holding) in [(None, true), (Some(hybrid()), false)] {
        let before = requests();
        upkeep(bucket, state, holding).tick(Instant::now());
        assert_eq!(requests(), before, "nothing read");
    }
    let pass = upkeep(bucket, Some(hybrid()), true);
    let now = Instant::now();
    pass.tick(now);
    let before = requests();
    pass.tick(now + Duration::from_secs(60));
    assert_eq!(requests(), before, "not due again for ten minutes");
    pass.tick(now + Duration::from_secs(601));
    assert!(requests() > before, "judged again");
}

#[test]
fn a_member_that_inherited_nothing_reads_nothing() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let one = member_as(&store, "member-9", "process-1");
    let bucket = &one._bucket;
    assert!(bucket.keeper.inherited().is_empty());
    let before = store.meter().count(S3Op::Get) + store.meter().count(S3Op::Head);
    upkeep(bucket, Some(hybrid()), true).tick(Instant::now());
    assert_eq!(
        store.meter().count(S3Op::Get) + store.meter().count(S3Op::Head),
        before
    );
}
