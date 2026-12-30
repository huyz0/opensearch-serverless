//! A stock primary's replica phase tried again as Java's
//! `ReplicationOperation` tries it: which failures, how long, and that a
//! copy refusing for load is reached once it takes the phase.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::SettingValue;
use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::{BulkShardResponse, ShardInfo};
use oss_testkit::TempDir;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};

use super::super::data_plane::{Engine, INDEX};
use super::super::shard_actions::replicate::Replicate;
use super::primary_group::Target;
use super::primary_writes_tests::{bulk, leader, replica, reported, with_replica};
use super::recovery_support::{opensearch, remote, shard};
use super::replica_retry::{Retry, Standing, delay, next_bound, retry_of, retryable};
use super::replica_support::{Network, Replica, shard_bulk};

fn rejected() -> RemoteException {
    remote(18, "rejected execution of replica phase")
}

fn remote_transport(cause: RemoteException) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(
            oss_transport::exception::ids::REMOTE_TRANSPORT,
        )),
        cause: Some(Box::new(cause)),
        complete: true,
        ..RemoteException::default()
    }
}

fn with_cluster(mut state: ClusterState, pairs: &[(&str, &str, bool)]) -> ClusterState {
    for (key, value, transient) in pairs {
        let settings = if *transient {
            &mut state.metadata.transient_settings
        } else {
            &mut state.metadata.persistent_settings
        };
        settings
            .0
            .insert((*key).to_owned(), SettingValue::String((*value).to_owned()));
    }
    state
}

#[test]
fn load_and_connect_failures_are_tried_again_and_nothing_else_is() {
    for e in [
        CallError::Refused,
        CallError::Unreached,
        CallError::Io(std::io::ErrorKind::ConnectionReset),
        CallError::Io(std::io::ErrorKind::UnexpectedEof),
        CallError::WrongPeer("another node"),
        CallError::Busy,
        CallError::Remote(rejected()),
        CallError::Remote(opensearch(133)),
        CallError::Remote(remote_transport(opensearch(84))),
        CallError::Remote(opensearch(12)),
    ] {
        assert!(retryable(&e), "{e:?}");
    }
    for e in [
        CallError::Timeout,
        CallError::TooLarge,
        CallError::Io(std::io::ErrorKind::InvalidData),
        CallError::Remote(remote_transport(remote(14, "illegal state"))),
        CallError::Remote(remote(14, "illegal state")),
        CallError::Remote(opensearch(11)),
        CallError::Remote(RemoteException::default()),
    ] {
        assert!(!retryable(&e), "{e:?}");
    }
}

#[test]
fn the_cluster_s_retry_settings_are_read_a_transient_one_first() {
    let defaults = Retry {
        timeout: Duration::from_secs(60),
        initial_bound: Duration::from_millis(50),
    };
    assert_eq!(retry_of(None), defaults);
    let set = with_cluster(
        with_replica(),
        &[
            ("indices.replication.retry_timeout", "5s", false),
            ("indices.replication.retry_timeout", "2s", true),
            (
                "indices.replication.initial_retry_backoff_bound",
                "0",
                false,
            ),
        ],
    );
    let read = retry_of(Some(&set));
    assert_eq!(read.timeout, Duration::from_secs(2));
    assert_eq!(
        read.initial_bound,
        Duration::from_millis(10),
        "at least 10ms"
    );
    let unreadable = with_cluster(
        with_replica(),
        &[("indices.replication.retry_timeout", "soon", true)],
    );
    assert_eq!(retry_of(Some(&unreadable)), defaults);
}

#[test]
fn a_delay_is_random_up_to_its_bound() {
    for attempt in 0..50 {
        let d = delay(Duration::from_millis(50), attempt);
        assert!(
            d >= Duration::from_millis(1) && d <= Duration::from_millis(50),
            "{d:?}"
        );
    }
    assert_eq!(delay(Duration::ZERO, 0), Duration::from_millis(1));
}

#[test]
fn a_replica_refusing_for_load_takes_the_bulk_once_it_can() {
    let root = TempDir::new("stock-retry-takes");
    let (copy, replica_handlers) = replica(&root);
    let network = Network::new(
        Replica::FailsThen(Mutex::new(2), rejected(), replica_handlers),
        false,
    );
    let (_primary, handlers) = leader(&root, with_replica(), &network);
    bulk(&handlers, &["d0"]).unwrap();
    assert_eq!(
        network.sent(BULK_SHARD_REPLICA).len(),
        3,
        "two refusals, then taken"
    );
    assert!(reported(&network).is_empty(), "no copy failed");
    let slot = copy.slot(&shard()).unwrap();
    let max = super::shards::lock(&slot).with(|s| s.seq_no_stats().max_seq_no);
    assert_eq!(max, Some(0), "the replica took the write");
}

#[test]
fn a_replica_refusing_past_the_retry_timeout_is_failed() {
    let root = TempDir::new("stock-retry-gives-up");
    let network = Network::new(Replica::Fails(rejected()), false);
    let state = with_cluster(
        with_replica(),
        &[("indices.replication.retry_timeout", "300ms", true)],
    );
    let (_primary, handlers) = leader(&root, state, &network);
    let started = std::time::Instant::now();
    bulk(&handlers, &["d0"]).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(network.sent(BULK_SHARD_REPLICA).len() > 1, "tried again");
    let reports = reported(&network);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].allocation_id, "r1");
}

/// `with_replica()` with `r1` gone from the routing, at a newer version.
fn without_r1() -> ClusterState {
    let mut state = with_replica();
    state.version = state.version.saturating_add(1);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    table
        .shards
        .retain(|c| c.allocation_id.as_ref().is_none_or(|a| a.id != "r1"));
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

#[test]
fn where_a_copy_stands_for_its_primary() {
    let root = TempDir::new("stock-retry-standing");
    let network = Network::new(Replica::Fails(rejected()), false);
    let (primary, _handlers) = leader(&root, with_replica(), &network);
    let target = |id: &str| Target {
        allocation_id: id.into(),
        node_id: "unused".into(),
    };
    assert_eq!(primary.standing(&shard(), &target("r1")), Standing::Tracked);
    assert_eq!(
        primary.standing(&shard(), &target("x9")),
        Standing::Untracked
    );
    Engine::close(primary.as_ref(), &shard());
    assert_eq!(
        primary.standing(&shard(), &target("r1")),
        Standing::NoPrimary
    );
}

#[test]
fn a_copy_that_leaves_the_group_mid_retry_is_cut_short_and_not_counted() {
    let root = TempDir::new("stock-retry-left");
    let network = Network::new(Replica::Fails(rejected()), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);
    let leaving = Arc::clone(&primary);
    let mover = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        leaving.recoveries.committed.applied(Arc::new(without_r1()));
    });
    let started = Instant::now();
    let answer = bulk(&handlers, &["d0"]).unwrap();
    mover.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cut short, not the 60 s timeout"
    );
    assert!(
        answer.shard_info.failures.is_empty(),
        "a copy that left is no failure"
    );
    assert_eq!(answer.shard_info.successful, 1);
}

#[test]
fn a_primary_that_closes_mid_retry_fails_the_operation_and_no_copy() {
    let root = TempDir::new("stock-retry-closed");
    let network = Network::new(Replica::Fails(rejected()), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);
    let closing = Arc::clone(&primary);
    let tried = Arc::clone(&network);
    let closer = std::thread::spawn(move || {
        // Closed once the replica phase was refused and tried again, so
        // the close lands mid-retry however slowly the write got there.
        let until = Instant::now() + Duration::from_secs(10);
        while tried.sent(BULK_SHARD_REPLICA).len() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        Engine::close(closing.as_ref(), &shard());
    });
    let started = Instant::now();
    let refused = bulk(&handlers, &["d0"]).unwrap_err();
    closer.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        refused.root().kind,
        Some(ExceptionKind::OpenSearch(117)),
        "{refused:?}"
    );
    assert!(reported(&network).is_empty(), "the replica is not failed");
}

#[test]
fn a_delay_bound_doubles_up_to_its_cap() {
    let cap = Duration::from_millis(300);
    let mut bound = Duration::from_millis(50);
    let mut seen = Vec::new();
    for _ in 0..4 {
        bound = next_bound(bound, cap);
        seen.push(bound.as_millis());
    }
    assert_eq!(seen, [100, 200, 300, 300]);
    assert_eq!(
        next_bound(Duration::from_millis(50), Duration::from_millis(10)),
        Duration::from_millis(50),
        "never below the bound it starts from"
    );
}

#[test]
fn a_primary_that_closes_before_its_replica_phase_fails_the_write() {
    let root = TempDir::new("stock-retry-closed-early");
    let network = Network::new(Replica::Fails(rejected()), false);
    let (primary, _handlers) = leader(&root, with_replica(), &network);
    // As a close landing while the write held the copy: the primary phase
    // answered, the copy gone before the replica phase began.
    Engine::close(primary.as_ref(), &shard());
    let mut response = BulkShardResponse {
        shard_info: ShardInfo {
            total: 1,
            successful: 1,
            failures: Vec::new(),
        },
        shard: shard(),
        items: Vec::new(),
        service_time_ewma_nanos: 0,
        node_queue_size: 0,
    };
    let refused = Replicate::replicate(
        primary.as_ref(),
        &shard(),
        &shard_bulk(&["d0"]),
        &mut response,
    )
    .unwrap_err();
    assert_eq!(
        refused.root().kind,
        Some(ExceptionKind::OpenSearch(117)),
        "{refused:?}"
    );
    assert!(network.sent(BULK_SHARD_REPLICA).is_empty());
    assert!(reported(&network).is_empty(), "the replica is not failed");
}
