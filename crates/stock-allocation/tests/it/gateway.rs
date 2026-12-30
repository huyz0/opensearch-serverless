//! The gateway allocators' fetch round trip: a primary recovering from
//! its store waits for every data node's answer, then goes where an
//! in-sync copy is.

use oss_stock_allocation::gateway::retryable;
use oss_stock_allocation::{
    AllocationError, AllocationService, Clock, DelayClock, FetchAnswer, FetchKind, GatewayCache,
    Host, Lcg, SequenceIds,
};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::recovery::{IndexId, RecoverySource, SnapshotSource};
use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};
use oss_stock_wire::gateway::{GatewayStartedShard, NodeGatewayStartedShardsBatch};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::version::WireVersion;

use crate::balancer::before;

const CLOCK: Clock = Clock {
    nanos: 1_000_000_000_000,
    millis: 1_700_000_000_000,
};

/// `new_index`'s first state with shard 0's primary recovering from its
/// store, its in-sync copy `a0`.
pub fn stored() -> ClusterState {
    let mut state = before("new_index_r0");
    let meta = state.metadata.indices.make_mut("i").unwrap();
    meta.in_sync_allocation_ids
        .insert(0, Set::from_vec(vec!["a0".to_owned()]));
    let table = state.routing_table.indices.make_mut("i").unwrap();
    let mut shard = table.shards.remove(&0).unwrap();
    let copy = shard.shards.iter_mut().find(|c| c.primary).unwrap();
    copy.recovery_source = Some(RecoverySource::ExistingStore {
        bootstrap_new_history_uuid: false,
    });
    table.shards.insert(0, shard);
    state
}

#[test]
fn a_stored_primary_waits_for_every_node_then_goes_to_its_copy() {
    let state = stored();
    let service = AllocationService::new(Settings::default());
    let delays = DelayClock::new();
    let mut ids = SequenceIds::new("new-");
    let mut random = Lcg::new(42);
    let mut cache = GatewayCache::new(1 << 20, Box::new(SequenceIds::new("batch-")));
    let mut round = |state: &ClusterState, cache: &mut GatewayCache| {
        let mut host = Host {
            delays: &delays,
            clock: &CLOCK,
            ids: &mut ids,
            random: &mut random,
            gateway: cache,
            cluster_info: oss_stock_allocation::ClusterInfo::empty(),
        };
        service.reroute(state, &mut host).unwrap()
    };
    let first = round(&state, &mut cache);
    // Every data node is asked once, for the one batch.
    let data = state
        .nodes
        .nodes
        .iter()
        .filter(|(_, n)| n.roles.iter().any(|r| r.can_contain_data));
    assert_eq!(first.fetches.len(), data.count());
    assert!(
        first
            .fetches
            .iter()
            .all(|f| f.kind == FetchKind::Started && f.batch == "batch-0")
    );
    assert_eq!(cache.in_flight(), first.fetches.len());
    let next = first.state.expect("the other shards are placed");
    let unassigned = |s: &ClusterState| {
        s.routing_table
            .indices
            .get("i")
            .unwrap()
            .shards
            .get(&0)
            .unwrap()
            .shards[..]
            .iter()
            .find(|c| c.primary)
            .unwrap()
            .clone()
    };
    assert!(unassigned(&next).current_node_id.is_none());
    // A second round before any answer asks nobody again.
    assert!(round(&next, &mut cache).fetches.is_empty());
    for fetch in &first.fetches {
        let node = state.nodes.nodes.get(&fetch.node).unwrap().clone();
        let shards = fetch
            .shards
            .iter()
            .map(|(s, _)| {
                let held = (fetch.node == "n2" && s.id == 0).then(|| GatewayStartedShard {
                    allocation_id: Some("a0".into()),
                    primary: true,
                    store_exception: None,
                    checkpoint: None,
                });
                (s.clone(), held)
            })
            .collect();
        let answer = FetchAnswer::Started(NodeGatewayStartedShardsBatch { node, shards });
        assert!(cache.answer(fetch, answer));
    }
    assert_eq!(cache.in_flight(), 0);
    let placed = round(&next, &mut cache);
    let primary = unassigned(placed.state.as_ref().unwrap());
    assert_eq!(primary.current_node_id.as_deref(), Some("n2"));
    assert_eq!(primary.allocation_id.unwrap().id, "a0");
}

/// One reroute of `state` by a service on node settings `node`, with a
/// fresh cache of `budget` bytes.
fn once(
    state: &ClusterState,
    node: &[(&str, &str)],
    budget: usize,
) -> Result<oss_stock_allocation::Outcome, AllocationError> {
    let mut settings = Settings::default();
    for (k, v) in node {
        settings
            .0
            .insert((*k).into(), SettingValue::String((*v).into()));
    }
    let delays = DelayClock::new();
    let mut cache = GatewayCache::new(budget, Box::new(SequenceIds::new("batch-")));
    let mut host = Host {
        delays: &delays,
        clock: &CLOCK,
        ids: &mut SequenceIds::new("new-"),
        random: &mut Lcg::new(42),
        gateway: &mut cache,
        cluster_info: oss_stock_allocation::ClusterInfo::empty(),
    };
    AllocationService::new(settings).reroute(state, &mut host)
}

#[test]
fn one_shard_at_a_time_is_refused_and_settings_read_as_javas() {
    let state = stored();
    let mode = "cluster.allocator.existing_shards_allocator.batch_enabled";
    assert!(once(&state, &[(mode, "true")], 1 << 20).is_ok());
    let off = once(&state, &[(mode, "false")], 1 << 20).unwrap_err();
    assert!(matches!(off, AllocationError::Unsupported { .. }), "{off}");
    // With no copy the gateway would take, one shard at a time is a no-op.
    let fresh = crate::balancer::before("new_index_r0");
    let placed = once(&fresh, &[(mode, "false")], 1 << 20).unwrap();
    assert!(placed.state.is_some() && placed.fetches.is_empty());
    // A replica recovering after its node left would be checked for a
    // better match one shard at a time: refused. One of a new index is not.
    let left = crate::balancer::before("after_node_left_r0");
    let delays = DelayClock::new();
    let mut cache = GatewayCache::new(1, Box::new(SequenceIds::new("b-")));
    let mut host = Host {
        delays: &delays,
        clock: &CLOCK,
        ids: &mut SequenceIds::new("new-"),
        random: &mut Lcg::new(42),
        gateway: &mut cache,
        cluster_info: oss_stock_allocation::ClusterInfo::empty(),
    };
    let recovering = AllocationService::without_gateway(Settings::default())
        .reroute(&left, &mut host)
        .unwrap()
        .state
        .unwrap();
    let err = once(&recovering, &[(mode, "false")], 1 << 20).unwrap_err();
    assert!(matches!(err, AllocationError::Unsupported { .. }), "{err}");
    let created = placed.state.unwrap();
    assert!(once(&created, &[(mode, "false")], 1 << 20).is_ok());
    // Relocations under way beside started replicas: nothing to check.
    let moving = crate::balancer::before("move_excluded_s0");
    assert!(once(&moving, &[(mode, "false")], 1 << 20).is_ok());
    // Replicas of a new index recovering: nothing to check either.
    let new_replicas = crate::balancer::before("new_index_s1");
    assert!(once(&new_replicas, &[(mode, "false")], 1 << 20).is_ok());
    let bad = once(&state, &[(mode, "yes")], 1 << 20).unwrap_err();
    assert!(bad.to_string().contains("only [true] or [false]"), "{bad}");
    // A node before 2.14 turns batch mode off in Java.
    let mut old = state.clone();
    let mut node = old.nodes.nodes.remove("n1").unwrap();
    node.version = WireVersion::from_id(2_130_099);
    old.nodes.nodes.insert("n1".into(), node);
    assert!(matches!(
        once(&old, &[], 1 << 20),
        Err(AllocationError::Unsupported { .. })
    ));
    let size = "cluster.allocator.gateway.batch_size";
    for (value, words) in [
        ("x", "]"),
        ("0", "must be >= 1"),
        ("10001", "must be <= 10000"),
    ] {
        let err = once(&state, &[(size, value)], 1 << 20).unwrap_err();
        assert!(
            err.to_string().contains(&format!(
                "Failed to parse value [{value}] for setting [{size}]"
            )) && err.to_string().contains(words),
            "{err}"
        );
    }
    assert_eq!(
        once(&state, &[(size, "1")], 1 << 20).unwrap().fetches.len(),
        3
    );
    assert!(once(&state, &[(size, "10000")], 1 << 20).is_ok());
}

/// `state` with shard `shard` of `i` restoring its primary from a snapshot.
pub fn restoring(mut state: ClusterState, shard: i32) -> ClusterState {
    let table = state.routing_table.indices.make_mut("i").unwrap();
    let mut entry = table.shards.remove(&shard).unwrap();
    let copy = entry.shards.iter_mut().find(|c| c.primary).unwrap();
    copy.recovery_source = Some(RecoverySource::Snapshot(Box::new(SnapshotSource {
        restore_uuid: "r".into(),
        repository: "repo".into(),
        snapshot_name: "s".into(),
        snapshot_uuid: "s-uuid".into(),
        version: 0,
        index: IndexId {
            name: "i".into(),
            id: "i-id".into(),
            shard_path_type: 0,
        },
        searchable: false,
        remote_store_shallow_copy: false,
        source_remote_store_repository: None,
        source_remote_translog_repository: None,
        pinned_timestamp: 0,
    })));
    table.shards.insert(shard, entry);
    state
}

#[test]
fn a_primary_restoring_a_snapshot_is_refused() {
    let err = once(&restoring(stored(), 0), &[], 1 << 20).unwrap_err();
    assert!(
        err.to_string().contains("restores from a snapshot"),
        "{err}"
    );
}

#[test]
fn rejections_and_timeouts_are_retried_under_wrapper_exceptions_only() {
    let of = |kind| RemoteException {
        kind: Some(kind),
        ..RemoteException::default()
    };
    let wrap = |outer: i32, inner: RemoteException| RemoteException {
        cause: Some(Box::new(inner)),
        ..of(ExceptionKind::OpenSearch(outer))
    };
    for kind in [
        ExceptionKind::OpenSearch(83),
        ExceptionKind::OpenSearch(118),
        ExceptionKind::Jdk(18),
    ] {
        assert!(retryable(&of(kind.clone())));
        // A remote transport exception around a send request exception.
        assert!(retryable(&wrap(103, wrap(58, of(kind.clone())))));
        // Not a wrapper: Java's unwrapCause stops there.
        assert!(!retryable(&wrap(1, of(kind.clone()))));
        // Java gives up after ten wrappers.
        let mut deep = of(kind);
        for _ in 0..11 {
            deep = wrap(103, deep);
        }
        assert!(!retryable(&deep));
    }
    assert!(!retryable(&of(ExceptionKind::Jdk(14))));
    assert!(!retryable(&wrap(103, RemoteException::default())));
    assert!(!retryable(&RemoteException::default()));
}
