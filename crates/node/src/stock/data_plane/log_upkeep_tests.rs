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

/// Whether each slot `from..to` of `epoch` is in the log.
fn slots(bucket: &Bucket, epoch: i64, from: u64, to: u64) -> Vec<bool> {
    (from..to)
        .map(|slot| {
            let key = bucket.log.key(u64::try_from(epoch).unwrap(), slot).unwrap();
            bucket.store.head(&key).unwrap().is_some()
        })
        .collect()
}

#[test]
fn published_epochs_leave_the_lease_then_their_slots_go() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (_old, back) = restarted(&store, true);
    let bucket = &back._bucket;
    let inherited = bucket.keeper.inherited();
    let [earlier] = inherited.as_slice() else {
        panic!("the first process's one epoch is inherited: {inherited:?}");
    };
    let pass = upkeep(bucket, Some(hybrid()), true);
    let now = Instant::now();
    pass.tick(now);
    let left = bucket.keeper.inherited();
    let [marker] = left.as_slice() else {
        panic!("only the emptied epoch is named: {left:?}");
    };
    assert_eq!(marker.epoch, earlier.epoch, "the highest stays named");
    assert_eq!(marker.trim, marker.landed);
    let (from, to) = (
        u64::try_from(earlier.trim).unwrap(),
        u64::try_from(marker.trim).unwrap(),
    );
    assert!(to > from, "at least the fence");
    assert!(slots(bucket, earlier.epoch, from, to).iter().all(|&s| s));
    pass.tick(now);
    assert!(
        slots(bucket, earlier.epoch, from, to).iter().all(|&s| s),
        "kept until a lease without them lands"
    );
    bucket.keeper.renew(&bucket.committer).unwrap();
    let lease = bucket.membership.read("member-1").unwrap().unwrap();
    assert!(lease.node_log.contains(marker));
    assert!(!lease.node_log.contains(earlier));
    pass.tick(now);
    assert!(
        slots(bucket, earlier.epoch, from, to + 1)
            .iter()
            .all(|&s| !s),
        "the trim point through the fence, and nothing past it"
    );
    pass.tick(now + Duration::from_secs(3 * 3600));
    assert_eq!(
        bucket.keeper.inherited(),
        [*marker],
        "the emptied epoch is not judged"
    );
}

#[test]
fn a_later_process_numbers_its_epochs_above_every_earlier_one() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (_old, back) = restarted(&store, true);
    let earlier = back._bucket.keeper.inherited()[0].epoch;
    let pass = upkeep(&back._bucket, Some(hybrid()), true);
    pass.tick(Instant::now());
    back._bucket.keeper.renew(&back._bucket.committer).unwrap();
    pass.tick(Instant::now());
    // The second process wrote nothing: its lease names only the emptied
    // epoch, and the third numbers above it.
    let third = member_as(&store, "member-1", "process-3");
    assert!(i64::try_from(third._bucket.first_epoch).unwrap() > earlier);
    let pass = upkeep(&third._bucket, Some(hybrid()), true);
    pass.tick(Instant::now());
    let named = third._bucket.keeper.inherited();
    assert_eq!(named.len(), 1, "{named:?}");
    assert_eq!(named[0].epoch, earlier, "judged once, still the highest");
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
    let left = bucket.keeper.inherited();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].trim, left[0].landed, "only the emptied epoch");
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
