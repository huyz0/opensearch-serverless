//! A stock primary held here sending a refresh or flush to its replicas:
//! what it sends, what its answer counts, and that a copy failing either is
//! counted but never reported.

use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::{ReplicationHeader, ShardInfo};
use oss_stock_wire::replication::read_concrete;
use oss_testkit::TempDir;
use oss_transport::server::Handlers;
use oss_transport::stream::Input;

use super::super::shard_actions::broadcast::{FLUSH_REPLICA, REFRESH_REPLICA};
use super::super::shard_actions::broadcast::{FLUSH_SHARD, REFRESH_SHARD};
use super::StockShards;
use super::primary_writes_tests::{bulk, leader, replica, reported, with_replica};
use super::recovery_support::{call, opensearch, remote, shard};
use super::replica_support::{Network, Replica, shard_flush_body, shard_refresh_body};
use super::shards::lock;

fn answered(handlers: &Handlers, action: &str, body: &[u8]) -> ShardInfo {
    let answer = call(handlers, action, body).unwrap();
    ShardInfo::read(&mut Input::new(&answer)).unwrap()
}

fn live_docs(stock: &StockShards) -> Option<u64> {
    let slot = stock.slot(&shard()).unwrap();
    lock(&slot).with(|s| s.shard().live_docs()).flatten()
}

// AC-9
#[test]
fn a_refresh_and_a_flush_reach_the_replica_and_count_it() {
    let root = TempDir::new("stock-primary-broadcast");
    let (copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);
    bulk(&handlers, &["d0", "d1"]).unwrap();
    assert_eq!(network.sent(BULK_SHARD_REPLICA).len(), 1);

    let refreshed = answered(&handlers, REFRESH_SHARD, &shard_refresh_body());
    assert_eq!((refreshed.total, refreshed.successful), (2, 2));
    let sent = network.sent(REFRESH_REPLICA);
    assert_eq!(sent.len(), 1);
    let phase = read_concrete(&mut Input::new(&sent[0].1), true, |i| {
        ReplicationHeader::read(i, false)
    })
    .unwrap();
    assert_eq!(phase.target_allocation_id, "r1");
    assert_eq!(phase.primary_term, 1);
    let checkpoints = phase.replica.unwrap();
    assert_eq!(checkpoints.global_checkpoint, 1);
    assert_eq!(checkpoints.max_seq_no_of_updates_or_deletes, 1);
    assert_eq!(live_docs(&copy), Some(2), "the replica searches both");

    let uncommitted = |stock: &StockShards| {
        let slot = stock.slot(&shard()).unwrap();
        lock(&slot)
            .with(|s| s.has_uncommitted_operations())
            .unwrap()
    };
    assert!(uncommitted(&primary));
    let flushed = answered(&handlers, FLUSH_SHARD, &shard_flush_body(false));
    assert_eq!((flushed.total, flushed.successful), (2, 2));
    assert_eq!(network.sent(FLUSH_REPLICA).len(), 1);
    assert!(
        !uncommitted(&primary),
        "the primary committed its operations"
    );
    assert!(!uncommitted(&copy), "and so did the replica");

    let generation = |stock: &StockShards| {
        let slot = stock.slot(&shard()).unwrap();
        lock(&slot).with(|s| s.shard().commit_generation()).unwrap()
    };
    let before = generation(&primary);
    let forced = answered(&handlers, FLUSH_SHARD, &shard_flush_body(true));
    assert_eq!(forced.successful, 2);
    assert!(
        generation(&primary) > before,
        "a force flush commits anyway"
    );
    let sent = network.sent(FLUSH_REPLICA);
    assert_eq!(sent.len(), 2);
}

// AC-10
#[test]
fn a_replica_failing_a_refresh_is_counted_and_not_reported() {
    let root = TempDir::new("stock-primary-broadcast-fails");
    let network = Network::new(Replica::Fails(remote(14, "the replica broke")), false);
    let (_, handlers) = leader(&root, with_replica(), &network);
    let refreshed = answered(&handlers, REFRESH_SHARD, &shard_refresh_body());
    assert_eq!((refreshed.total, refreshed.successful), (2, 1));
    assert_eq!(refreshed.failures.len(), 1);
    let flushed = answered(&handlers, FLUSH_SHARD, &shard_flush_body(false));
    assert_eq!(flushed.failures.len(), 1);
    assert!(
        reported(&network).is_empty(),
        "no copy failed for a refresh"
    );

    let root = TempDir::new("stock-primary-broadcast-gone");
    let network = Network::new(Replica::Fails(opensearch(11)), false);
    let (_, handlers) = leader(&root, with_replica(), &network);
    let refreshed = answered(&handlers, REFRESH_SHARD, &shard_refresh_body());
    assert_eq!((refreshed.total, refreshed.successful), (2, 1));
    assert!(
        refreshed.failures.is_empty(),
        "a shard not available is not listed"
    );
}

#[test]
fn a_primary_whose_flush_fails_its_engine_is_let_go() {
    let root = TempDir::new("stock-primary-flush-fails");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);
    bulk(&handlers, &["d0"]).unwrap();
    // A file where the primary's translog directory is: it cannot roll.
    let translog = primary.dir(&shard()).join("translog");
    std::fs::remove_dir_all(&translog).unwrap();
    std::fs::write(&translog, b"in the way").unwrap();
    call(&handlers, FLUSH_SHARD, &shard_flush_body(true)).unwrap_err();
    assert!(primary.slot(&shard()).is_none(), "let go");
    let lost = primary.take_lost();
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(
        network.sent(FLUSH_REPLICA).is_empty(),
        "the copies were not asked"
    );
}
