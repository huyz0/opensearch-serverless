//! The recovering copy's peer-recovery lease, kept by a Rust primary as
//! Java's recovery source keeps it.

use std::sync::{Arc, Mutex};

use oss_stock_engine::seqno::{
    PEER_RECOVERY_RETENTION_LEASE_SOURCE, RetentionLease, RetentionLeases,
    peer_recovery_retention_lease_id,
};
use oss_stock_wire::recovery::actions::{CLEAN_FILES, FILE_CHUNK, PREPARE_TRANSLOG};
use oss_testkit::TempDir;

use super::super::data_plane::{Engine, Prepared};
use super::lease_state;
use super::primary_group::Group;
use super::primary_source_tests::{
    PRIMARY_NODE, Pair, REPLICA_NODE, ToReplica, cluster, pair, write,
};
use super::recovery_support::{assigned, settle, shard};
use super::shards::{StockShards, lock};

/// The primary's lease for the replica's node at each step it was sent.
type Seen = Arc<Mutex<Vec<(&'static str, Option<RetentionLease>)>>>;

fn on_primary<T>(pair: &Pair, f: impl FnOnce(&mut Group) -> T) -> T {
    let slot = pair.primary.slot(&shard()).unwrap();
    lock(&slot).with_primary(|_, group| f(group)).unwrap()
}

fn primary_leases(pair: &Pair) -> RetentionLeases {
    on_primary(pair, |group| group.leases().clone())
}

fn lease<'a>(leases: &'a RetentionLeases, node: &str) -> Option<&'a RetentionLease> {
    leases.get(&peer_recovery_retention_lease_id(node))
}

/// Recovers `r1` on the replica member, then opens it; whether it ran,
/// and whether it sent no file at all.
fn recover(pair: &Pair) -> (bool, bool) {
    let (state, copy) = (cluster(2, true), assigned("r1"));
    if !matches!(settle(&pair.replica, &state, &copy), Prepared::Ready) {
        return (false, false);
    }
    pair.replica.open(&state, &copy).unwrap();
    let answers = pair.starts.answers.lock().unwrap();
    let last = answers.last().unwrap().as_ref().unwrap();
    let no_files = last.phase1_file_names.is_empty() && last.phase1_existing_file_names.is_empty();
    (true, no_files)
}

/// Looks at the primary's lease for the replica's node as each of `steps`
/// is sent, in order.
fn watch(pair: &Pair, steps: &[&'static str]) -> Seen {
    let seen = Seen::default();
    arm(
        (Arc::clone(&pair.to_replica), Arc::clone(&pair.primary)),
        steps.to_vec(),
        Arc::clone(&seen),
    );
    seen
}

fn arm(
    (to, primary): (Arc<ToReplica>, Arc<StockShards>),
    mut steps: Vec<&'static str>,
    seen: Seen,
) {
    if steps.is_empty() {
        return;
    }
    let step = steps.remove(0);
    let next = (Arc::clone(&to), Arc::clone(&primary));
    *to.before.lock().unwrap() = Some((
        step,
        Box::new(move || {
            let slot = primary.slot(&shard()).unwrap();
            let leases = lock(&slot)
                .with_primary(|_, group| group.leases().clone())
                .unwrap();
            let held = lease(&leases, REPLICA_NODE).cloned();
            seen.lock().unwrap().push((step, held));
            arm(next, steps, seen);
        }),
    ));
}

fn flush(pair: &Pair) {
    let slot = pair.primary.slot(&shard()).unwrap();
    lock(&slot).with(|s| s.flush(true).unwrap()).unwrap();
}

#[test]
fn a_file_based_recovery_drops_the_copys_old_lease_and_clones_the_primarys_before_clean_files() {
    let root = TempDir::new("stock-source-leases-files");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a", "b"]);
    flush(&pair);
    on_primary(&pair, |group| {
        let id = peer_recovery_retention_lease_id(REPLICA_NODE);
        let tracker = group.tracker_mut();
        tracker
            .add_retention_lease(&id, 100, PEER_RECOVERY_RETENTION_LEASE_SOURCE, 1)
            .unwrap();
    });
    let seen = watch(&pair, &[FILE_CHUNK, CLEAN_FILES]);
    assert_eq!(recover(&pair), (true, false));
    let leases = primary_leases(&pair);
    let own = lease(&leases, PRIMARY_NODE).unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0], (FILE_CHUNK, None), "dropped before the files");
    let (step, made) = &seen[1];
    let made = made.as_ref().unwrap();
    assert_eq!(*step, CLEAN_FILES);
    assert_eq!(made.retaining_seq_no(), own.retaining_seq_no(), "cloned");
    assert!(made.timestamp() > 1);
    // Persisted on the primary, and the copy holds them.
    let on_disk = lease_state::read(&pair.primary.dir(&shard())).unwrap();
    assert_eq!(on_disk.as_ref(), Some(&leases));
    let replica = pair.replica.slot(&shard()).unwrap();
    assert_eq!(lock(&replica).leases.current(), &leases);
}

#[test]
fn an_operation_based_recovery_keeps_a_lease_that_retains_its_start() {
    let root = TempDir::new("stock-source-leases-ops");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a"]);
    assert_eq!(recover(&pair), (true, false));
    write(&pair, &["b"]);
    let before = primary_leases(&pair);
    assert!(lease(&before, REPLICA_NODE).is_some());
    // The copy goes, keeping its files, and recovers again from them.
    pair.replica.close(&shard());
    assert_eq!(recover(&pair), (true, true), "operations only");
    assert_eq!(primary_leases(&pair).version(), before.version(), "kept");
}

#[test]
fn a_copy_with_no_lease_recovers_from_files_unless_the_primary_uses_no_leases() {
    let root = TempDir::new("stock-source-leases-missing");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a"]);
    assert_eq!(recover(&pair), (true, false));
    let drop_lease = |pair: &Pair| {
        on_primary(pair, |group| {
            let tracker = group.tracker_mut();
            tracker
                .remove_peer_recovery_retention_lease(REPLICA_NODE)
                .unwrap();
        });
    };
    // Every copy had its lease: one without recovers from files.
    pair.replica.close(&shard());
    drop_lease(&pair);
    assert_eq!(recover(&pair), (true, false), "the files listed");
    assert!(lease(&primary_leases(&pair), REPLICA_NODE).is_some());
    // While some copy lacks one, the operations go, the lease made first.
    pair.replica.close(&shard());
    drop_lease(&pair);
    on_primary(&pair, |group| {
        group
            .tracker_mut()
            .reset_has_all_peer_recovery_retention_leases();
    });
    let seen = watch(&pair, &[PREPARE_TRANSLOG]);
    assert_eq!(recover(&pair), (true, true), "operations only");
    let seen = seen.lock().unwrap();
    assert!(seen[0].1.is_some(), "made before the operations");
    let on_disk = lease_state::read(&pair.primary.dir(&shard()))
        .unwrap()
        .unwrap();
    assert!(lease(&on_disk, REPLICA_NODE).is_some());
}

#[test]
fn a_primary_with_no_lease_of_its_own_adds_one_from_the_recoverys_start() {
    let root = TempDir::new("stock-source-leases-add");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a", "b"]);
    flush(&pair);
    on_primary(&pair, |group| {
        let id = peer_recovery_retention_lease_id(PRIMARY_NODE);
        group.tracker_mut().remove_retention_lease(&id).unwrap();
    });
    assert_eq!(recover(&pair), (true, false));
    let leases = primary_leases(&pair);
    assert!(lease(&leases, PRIMARY_NODE).is_none());
    // The flushed commit holds both operations: the operations from 2 on.
    assert_eq!(lease(&leases, REPLICA_NODE).unwrap().retaining_seq_no(), 2);
}

#[test]
fn a_lease_change_not_persisted_fails_the_recovery_which_may_run_again() {
    let root = TempDir::new("stock-source-leases-fails");
    let pair = pair(&root, &cluster(2, true));
    write(&pair, &["a"]);
    let state_dir = pair.primary.dir(&shard()).join("_state");
    let kept = state_dir.with_extension("kept");
    std::fs::rename(&state_dir, &kept).unwrap();
    std::fs::write(&state_dir, b"in the way").unwrap();
    assert_eq!(recover(&pair), (false, false));
    let answers = pair.starts.answers.lock().unwrap().clone();
    let refused = answers.last().unwrap().as_ref().unwrap_err();
    let message = refused.message.as_deref().unwrap_or("");
    assert!(
        message.contains("retention leases did not change"),
        "{message}"
    );
    std::fs::remove_file(&state_dir).unwrap();
    std::fs::rename(&kept, &state_dir).unwrap();
    let fresh = on_primary(&pair, |group| {
        let fresh = group.begin_source("r1");
        group.end_source("r1");
        fresh
    });
    assert!(fresh, "the failed recovery is no longer registered");
}
