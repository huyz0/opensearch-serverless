//! The retention leases a stock replica held here takes from its
//! recovery and its primary's syncs, persists, lists and carries into its
//! promotion.

use std::sync::Arc;

use oss_stock_wire::bulk::RefreshPolicy;
use oss_stock_wire::gateway::RetentionLease;
use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RESYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
    RETENTION_LEASE_SYNC_REPLICA,
};
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest,
    RetentionLeases,
};
use oss_testkit::TempDir;
use oss_transport::server::Handlers;

use super::super::data_plane::Prepared;
use super::super::data_plane::{Engine, OnDisk};
use super::lease_state;
use super::promotion_tests::{Resynced, promoted_state, recovered};
use super::recovery_support::{
    LOCAL, Primary, assigned, call, encode, member, settle, shard, state_with,
};
use super::replica_support::{Network, Replica, To, concrete, full};

/// The leases a test primary's operation batches carry: its own node's
/// peer-recovery lease and the copy's.
pub(super) fn recovery_leases() -> RetentionLeases {
    let lease = |node: &str| oss_stock_wire::gateway::RetentionLease {
        id: format!("peer_recovery/{node}"),
        retaining_sequence_number: 0,
        timestamp: 1,
        source: "peer recovery".to_owned(),
    };
    RetentionLeases {
        primary_term: 1,
        version: 2,
        leases: vec![lease("primary-node"), lease(LOCAL)],
    }
}

/// A checkpoint or lease sync's replica phase for the copy `to` (its
/// allocation id, primary term and global checkpoint), a lease sync
/// carrying `leases`.
pub(super) fn lease_sync_body(
    action: &str,
    (allocation_id, primary_term, global_checkpoint): (&str, i64, i64),
    leases: RetentionLeases,
) -> Vec<u8> {
    let to = To {
        allocation_id,
        primary_term,
        global_checkpoint,
    };
    if action == GLOBAL_CHECKPOINT_SYNC_REPLICA {
        let c = concrete(to, GlobalCheckpointSyncRequest { header: full() });
        encode(|o| c.write(o, |r, o| r.write(o)))
    } else if action == RETENTION_LEASE_SYNC_REPLICA {
        let c = concrete(
            to,
            RetentionLeaseSyncRequest {
                header: full(),
                refresh: RefreshPolicy::None,
                leases,
            },
        );
        encode(|o| c.write(o, |r, o| r.write(o)))
    } else {
        let c = concrete(
            to,
            RetentionLeaseBackgroundSyncRequest {
                header: full(),
                leases,
            },
        );
        encode(|o| c.write(o, |r, o| r.write(o)))
    }
}

fn lease(id: &str, seq_no: i64, source: &str) -> RetentionLease {
    RetentionLease {
        id: id.to_owned(),
        retaining_sequence_number: seq_no,
        timestamp: 5,
        source: source.to_owned(),
    }
}

fn synced(version: i64) -> RetentionLeases {
    RetentionLeases {
        primary_term: 1,
        version,
        leases: vec![
            lease("peer_recovery/primary-node", 2, "peer recovery"),
            lease(&format!("peer_recovery/{LOCAL}"), 2, "peer recovery"),
            lease("a-follower", 1, "ccr"),
        ],
    }
}

fn persisted(stock: &super::StockShards) -> RetentionLeases {
    let leases = lease_state::read(&stock.dir(&shard())).unwrap().unwrap();
    lease_state::set_to_wire(&leases)
}

fn listed_ids(stock: &super::StockShards) -> Vec<String> {
    let mut ids: Vec<_> = stock
        .listing(&shard())
        .unwrap()
        .leases
        .into_iter()
        .map(|l| l.id)
        .collect();
    ids.sort();
    ids
}

// AC-1, AC-2, AC-4
#[test]
fn a_replica_keeps_its_recoverys_and_syncs_leases_and_lists_them() {
    let root = TempDir::new("stock-leases-replica");
    let network = Network::new(Replica::Takes(Handlers::new()), false);
    let (stock, _, handlers) = recovered(&root, &network);
    // The recovery's operations carried the primary's leases, persisted at
    // its end.
    assert_eq!(persisted(&stock), recovery_leases());

    for (action, version) in [
        (RETENTION_LEASE_SYNC_REPLICA, 3),
        (RETENTION_LEASE_BACKGROUND_SYNC_REPLICA, 4),
    ] {
        let body = lease_sync_body(action, ("r1", 1, -1), synced(version));
        call(&handlers, action, &body).unwrap();
        assert_eq!(persisted(&stock), synced(version), "{action}");
    }
    // An older set is answered and not taken.
    let body = lease_sync_body(
        RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
        ("r1", 1, -1),
        synced(2),
    );
    call(&handlers, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA, &body).unwrap();
    assert_eq!(persisted(&stock), synced(4));
    assert_eq!(
        listed_ids(&stock),
        vec![
            "peer_recovery/primary-node".to_owned(),
            format!("peer_recovery/{LOCAL}")
        ],
        "only the peer-recovery leases are listed"
    );
    // A set Java would refuse fails the replica phase.
    let mut twice = synced(5);
    twice.leases.push(lease("a-follower", 3, "ccr"));
    let body = lease_sync_body(RETENTION_LEASE_SYNC_REPLICA, ("r1", 1, -1), twice);
    let refused = call(&handlers, RETENTION_LEASE_SYNC_REPLICA, &body).unwrap_err();
    assert!(
        refused
            .root()
            .message
            .as_deref()
            .unwrap()
            .contains("duplicate"),
        "{refused:?}"
    );
    assert_eq!(persisted(&stock), synced(4));
}

// AC-3
#[test]
fn a_promoted_replica_leads_with_the_leases_it_took() {
    let root = TempDir::new("stock-leases-promoted");
    let mut peer = Handlers::new();
    peer.insert(RESYNC_REPLICA.to_owned(), Arc::new(Resynced(0)));
    let network = Network::new(Replica::Takes(peer), false);
    let (stock, committed, handlers) = recovered(&root, &network);
    let body = lease_sync_body(RETENTION_LEASE_SYNC_REPLICA, ("r1", 1, -1), synced(3));
    call(&handlers, RETENTION_LEASE_SYNC_REPLICA, &body).unwrap();
    let (state, copy) = promoted_state(&committed);
    stock.promote(&state, &copy).unwrap();
    let slot = stock.slot(&shard()).unwrap();
    let leases = super::shards::lock(&slot)
        .group
        .as_ref()
        .map(|g| lease_state::set_to_wire(g.leases()))
        .unwrap();
    assert_eq!(leases, synced(3), "the tracker starts from the replica's");
    assert!(listed_ids(&stock).contains(&"peer_recovery/primary-node".to_owned()));
}

/// A copy `r0` recovered from `primary` and closed, then assigned again as
/// `r1` over the same directory after `between` changed it.
fn recovered_again(
    root: &TempDir,
    primary: &Arc<Primary>,
    between: impl FnOnce(&std::path::Path),
) -> Arc<super::StockShards> {
    let state = state_with(Some("r0"));
    let (stock, _, _) = member(root, primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    stock.close(&copy.shard);
    between(&stock.dir(&shard()));
    let again = state_with(Some("r1"));
    let (stock, _, _) = member(root, primary, again.clone());
    let copy = assigned("r1");
    assert!(matches!(settle(&stock, &again, &copy), Prepared::Ready));
    stock.open(&again, &copy).unwrap();
    stock
}

// AC-3
#[test]
fn an_operation_based_recovery_starts_from_the_leases_its_directory_persisted() {
    let root = TempDir::new("stock-leases-ops-recovery");
    let primary = Primary::new(6, false);
    let newer = || {
        oss_stock_engine::seqno::RetentionLeases::new(
            1,
            9,
            vec![oss_stock_engine::seqno::RetentionLease::new("kept", 1, 1, "ccr").unwrap()],
        )
        .unwrap()
    };
    let stock = recovered_again(&root, &primary, |dir| {
        primary.write_flushing("b", 3, false);
        lease_state::write(dir, &newer()).unwrap();
    });
    let (_, seq_no_based) = primary.starts.lock().unwrap().last().cloned().unwrap();
    assert!(seq_no_based);
    // Loaded as the engine opened; the batches' older set is not taken.
    assert_eq!(
        lease_state::read(&stock.dir(&shard())).unwrap(),
        Some(newer())
    );
}

// AC-2
#[test]
fn a_file_based_recovery_writes_a_new_set_over_a_lease_file_that_does_not_read() {
    let root = TempDir::new("stock-leases-file-recovery");
    let primary = Primary::new(6, false);
    let stock = recovered_again(&root, &primary, |dir| {
        // The primary's history trimmed, so files are sent again.
        primary.write_flushing("b", 3, true);
        std::fs::write(dir.join("_state").join("retention-leases-7.st"), b"bad").unwrap();
    });
    let (_, seq_no_based) = primary.starts.lock().unwrap().last().cloned().unwrap();
    assert!(!seq_no_based, "files sent");
    assert_eq!(persisted(&stock), recovery_leases());
    let names: Vec<_> = std::fs::read_dir(stock.dir(&shard()).join("_state"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("retention-leases-"))
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
}
