//! A stock primary's lease syncs: renewed, expired, persisted and sent to
//! its copies, a write when a lease went, a background sync otherwise.

use oss_stock_engine::seqno::{RetentionLeases, TrackerSettings};
use oss_stock_wire::replication::actions::{
    RETENTION_LEASE_BACKGROUND_SYNC_REPLICA, RETENTION_LEASE_SYNC_REPLICA,
};
use oss_testkit::TempDir;

use super::super::shard_actions::refuse;
use super::StockShards;
use super::lease_state;
use super::lease_sync::tracker_settings;
use super::primary_writes_tests::{leader, replica, reported, with_replica};
use super::recovery_support::shard;
use super::replica_support::{Network, Replica};
use super::shards::lock;
use super::upkeep_tests::{open_primary, with_settings};

const HOUR: i64 = 60 * 60 * 1000;

fn primary_leases(stock: &StockShards) -> RetentionLeases {
    let slot = stock.slot(&shard()).unwrap();
    lock(&slot)
        .with_primary(|_, group| group.leases().clone())
        .unwrap()
}

/// Adds a lease `id` renewed at `at` on the primary.
fn add(stock: &StockShards, id: &str, at: i64) {
    let slot = stock.slot(&shard()).unwrap();
    lock(&slot)
        .with_primary(|_, group| {
            group
                .tracker_mut()
                .add_retention_lease(id, 0, "ccr", at)
                .unwrap();
        })
        .unwrap();
}

#[test]
fn an_index_s_lease_settings_are_read_and_defaults_fill_the_rest() {
    let defaults = TrackerSettings::default();
    assert_eq!(tracker_settings(&with_settings(&[]), &shard()), defaults);
    let set = with_settings(&[
        ("index.soft_deletes.retention_lease.period", "1h"),
        ("index.recovery.file_based_threshold", "0.5"),
    ]);
    let read = tracker_settings(&set, &shard());
    assert_eq!(read.retention_lease_millis, HOUR);
    assert!((read.file_based_recovery_threshold - 0.5).abs() < f64::EPSILON);
    let bad = with_settings(&[
        ("index.soft_deletes.retention_lease.period", "soon"),
        ("index.recovery.file_based_threshold", "-1"),
    ]);
    assert_eq!(tracker_settings(&bad, &shard()), defaults);
}

#[test]
fn a_primary_persists_its_leases_and_background_syncs_them_to_its_copies() {
    let root = TempDir::new("stock-lease-sync-background");
    let (copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, _) = leader(&root, with_replica(), &network);
    // Past the version the copy took from its own recovery.
    for id in ["a-follower", "b-follower", "c-follower"] {
        add(&primary, id, 1_000);
    }
    assert!(primary.sync_retention_leases(&shard(), 2_000));
    let leases = primary_leases(&primary);
    assert!(leases.contains("a-follower"));
    assert_eq!(
        network.sent(RETENTION_LEASE_BACKGROUND_SYNC_REPLICA).len(),
        1
    );
    assert!(network.sent(RETENTION_LEASE_SYNC_REPLICA).is_empty());
    let on_primary = lease_state::read(&primary.dir(&shard())).unwrap();
    assert_eq!(
        on_primary.as_ref(),
        Some(&leases),
        "persisted on the primary"
    );
    let on_replica = lease_state::read(&copy.dir(&shard())).unwrap();
    assert_eq!(on_replica.as_ref(), Some(&leases), "the copy took them");
}

#[test]
fn an_expired_lease_is_dropped_and_written_to_the_copies() {
    let root = TempDir::new("stock-lease-sync-expired");
    let (copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, _) = leader(&root, with_replica(), &network);
    add(&primary, "a-follower", 0);
    assert!(primary.sync_retention_leases(&shard(), 13 * HOUR));
    assert!(!primary_leases(&primary).contains("a-follower"));
    assert_eq!(network.sent(RETENTION_LEASE_SYNC_REPLICA).len(), 1);
    let on_replica = lease_state::read(&copy.dir(&shard())).unwrap().unwrap();
    assert!(!on_replica.contains("a-follower"));
    assert!(reported(&network).is_empty());
}

#[test]
fn a_copy_refusing_a_lease_write_is_failed_and_one_refusing_a_background_sync_is_not() {
    let root = TempDir::new("stock-lease-sync-refused");
    let refusal = refuse::illegal_state("no room for leases".to_owned());
    let network = Network::new(Replica::Fails(refusal), false);
    let (primary, _) = leader(&root, with_replica(), &network);
    assert!(primary.sync_retention_leases(&shard(), 2_000));
    assert!(
        reported(&network).is_empty(),
        "a background sync fails no copy"
    );
    add(&primary, "a-follower", 0);
    assert!(primary.sync_retention_leases(&shard(), 13 * HOUR));
    let failed = reported(&network);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].allocation_id, "r1");
    assert!(failed[0].mark_as_stale);
}

#[test]
fn a_primary_missing_a_copys_lease_creates_it_once_and_writes_it() {
    let root = TempDir::new("stock-lease-sync-missing");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, _) = leader(&root, with_replica(), &network);
    let slot = primary.slot(&shard()).unwrap();
    lock(&slot)
        .with_primary(|_, group| {
            group
                .tracker_mut()
                .reset_has_all_peer_recovery_retention_leases()
        })
        .unwrap();
    assert!(primary.sync_retention_leases(&shard(), 2_000));
    assert_eq!(network.sent(RETENTION_LEASE_SYNC_REPLICA).len(), 1);
    let leases = primary_leases(&primary);
    assert!(
        leases
            .leases()
            .iter()
            .any(|l| l.id().ends_with(super::primary_writes_tests::REPLICA_NODE)),
        "{leases:?}"
    );
    let created = lock(&slot)
        .with_primary(|_, group| group.tracker_mut().created_missing_retention_leases())
        .unwrap();
    assert!(created);
    // Once created, the next pass is a background sync.
    assert!(primary.sync_retention_leases(&shard(), 3_000));
    assert_eq!(network.sent(RETENTION_LEASE_SYNC_REPLICA).len(), 1);
    assert_eq!(
        network.sent(RETENTION_LEASE_BACKGROUND_SYNC_REPLICA).len(),
        1
    );
}

#[test]
fn a_primary_alone_persists_its_leases_and_sends_nothing() {
    let root = TempDir::new("stock-lease-sync-alone");
    let (stock, shard) = open_primary(&root);
    assert!(stock.sync_retention_leases(&shard, 2_000));
    let slot = stock.slot(&shard).unwrap();
    let leases = lock(&slot)
        .with_primary(|_, group| group.leases().clone())
        .unwrap();
    assert!(!leases.leases().is_empty(), "its own peer-recovery lease");
    assert_eq!(lease_state::read(&stock.dir(&shard)).unwrap(), Some(leases));
}

#[test]
fn a_primary_handing_off_syncs_nothing() {
    let root = TempDir::new("stock-lease-sync-handoff");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, _) = leader(&root, with_replica(), &network);
    let slot = primary.slot(&shard()).unwrap();
    let started = lock(&slot).group.as_mut().unwrap().start_handoff("r1");
    assert!(started.is_ok(), "{started:?}");
    assert!(!primary.sync_retention_leases(&shard(), 2_000));
    assert!(
        network
            .sent(RETENTION_LEASE_BACKGROUND_SYNC_REPLICA)
            .is_empty()
    );
}

#[test]
fn a_copy_not_leading_syncs_nothing() {
    let root = TempDir::new("stock-lease-sync-replica");
    let (copy, _) = replica(&root);
    assert!(!copy.sync_retention_leases(&shard(), 2_000));
    let nothing = StockShards::new(
        root.path().join("none"),
        "n".into(),
        std::sync::Arc::new(super::recovery_support::Open),
        std::sync::Arc::clone(&copy.recoveries),
    );
    assert!(!nothing.sync_retention_leases(&shard(), 2_000));
}
