use std::sync::{Arc, Mutex};

use oss_stock_allocation::{FetchAnswer, FetchKind, Lcg, SequenceIds};
use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_cluster_state::wire::settings::SettingValue;
use oss_stock_cluster_state::{ClusterState, Settings, WireCtx};
use oss_stock_leader::{Allocator, FailedCopy, ShardCopy, TaskFailure};
use oss_stock_wire::exception::WireException;
use oss_stock_wire::gateway::NodeGatewayStartedShardsBatch;
use oss_transport::exception::RemoteException;
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

use super::*;

/// The wall clock the rounds read, in the recorded states' era.
const WALL_MS: i64 = 1_798_585_088_834;
/// The host's clock when the leadership began.
const START_MS: u64 = 1_000_000;

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// The `before` state of the recorded allocation case `name`.
pub(in super::super) fn recorded(name: &str) -> ClusterState {
    let text = [
        include_str!("../../../../stock-allocation/tests/fixtures/balancer.txt"),
        include_str!("../../../../stock-allocation/tests/fixtures/allocation.txt"),
    ];
    let customs = oss_stock_cluster_state::customs::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &customs).unwrap();
    let mut lines = text.iter().flat_map(|t| t.lines());
    lines
        .by_ref()
        .find(|l| l.strip_prefix("case ") == Some(name))
        .unwrap_or_else(|| panic!("no case {name}"));
    let before = lines
        .find_map(|l| l.strip_prefix("before "))
        .expect("a before state");
    ClusterState::from_bytes(&hex(before), &ctx).unwrap()
}

/// `new_index_r0` with shard 0's primary recovering from its store: the
/// gateway must ask every data node for it.
fn stored() -> ClusterState {
    let mut state = recorded("new_index_r0");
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

fn allocation(fetches: usize) -> (Shared, Arc<Mutex<Allocation>>) {
    let sources = Sources {
        ids: Box::new(SequenceIds::new("new-")),
        batch_ids: Box::new(SequenceIds::new("batch-")),
        random: Box::new(Lcg::new(42)),
        wall_ms: Box::new(|| WALL_MS),
    };
    let bounds = Bounds {
        answer_bytes: 1 << 20,
        fetches,
    };
    let shared = Arc::new(Mutex::new(Allocation::new(
        Settings::default(),
        bounds,
        sources,
        START_MS,
    )));
    (Shared(Arc::clone(&shared)), shared)
}

/// Every copy of `state` in `wanted` state, as the leader names copies.
fn copies(state: &ClusterState, wanted: u8) -> Vec<ShardCopy> {
    let mut found = Vec::new();
    for (_, table) in state.routing_table.indices.iter() {
        for (_, shard) in table.shards.iter() {
            for copy in shard.shards.iter().filter(|c| c.state == wanted) {
                found.push(ShardCopy {
                    index: table.index.clone(),
                    shard: shard.shard_id,
                    allocation_id: copy.allocation_id.as_ref().unwrap().id.clone(),
                });
            }
        }
    }
    found
}

#[test]
fn a_new_index_is_routed_then_its_copies_started_and_failed() {
    let (mut leader, _) = allocation(4);
    let state = recorded("new_index_r0");
    let routed = leader
        .reroute(&state, "test", START_MS)
        .unwrap()
        .expect("routed");
    let initializing = copies(&routed, state::INITIALIZING);
    assert!(!initializing.is_empty());
    let started = leader
        .apply_started_shards(&routed, &initializing, START_MS)
        .unwrap()
        .expect("started");
    let up = copies(&started, state::STARTED);
    assert_eq!(up.len(), initializing.len());
    let failure = FailedCopy {
        copy: up[0].clone(),
        message: "disk broke".into(),
        failure: Some(WireException::new(RemoteException::rejected("broke"))),
        mark_as_stale: false,
        node: "n1".into(),
    };
    let failed = leader
        .apply_failed_shards(&started, &[failure], &[], START_MS)
        .unwrap()
        .expect("failed");
    assert_eq!(
        copies(&failed, state::STARTED).len(),
        up.len().saturating_sub(1)
    );
    // An in-sync id with no copy goes stale.
    let mut in_sync = failed.clone();
    let meta = in_sync.metadata.indices.make_mut("i").unwrap();
    let ids = meta
        .in_sync_allocation_ids
        .get(&0)
        .cloned()
        .unwrap_or_default();
    let mut ids = ids.as_slice().to_vec();
    ids.push("gone".into());
    meta.in_sync_allocation_ids.insert(0, Set::from_vec(ids));
    let gone = ShardCopy {
        allocation_id: "gone".into(),
        ..up[0].clone()
    };
    let stale = leader
        .apply_failed_shards(&in_sync, &[], &[gone], START_MS)
        .unwrap()
        .expect("stale id dropped");
    let kept = stale.metadata.indices.get("i").unwrap();
    let kept = kept.in_sync_allocation_ids.get(&0).unwrap();
    assert!(!kept.contains(&"gone".to_owned()));
    // Replica counts left as they are change nothing.
    assert!(
        leader
            .adapt_auto_expand_replicas(&stale, START_MS)
            .unwrap()
            .is_none()
    );
    // A copy the routing table does not have is refused by name.
    let stranger = ShardCopy {
        allocation_id: "nobody".into(),
        ..up[0].clone()
    };
    let refused = leader.apply_started_shards(&failed, &[stranger], START_MS);
    assert!(
        matches!(refused, Err(TaskFailure::Refused(_))),
        "{refused:?}"
    );
}

#[test]
fn fetches_go_out_at_most_the_bound_at_once() {
    let (mut leader, shared) = allocation(2);
    let state = stored();
    let next = leader
        .reroute(&state, "test", START_MS)
        .unwrap()
        .expect("fetching");
    let mut this = shared.lock().unwrap();
    let first = this.sendable();
    assert_eq!(first.len(), 2, "three data nodes, two at once");
    assert!(this.sendable().is_empty());
    assert_eq!(this.gateway_load().0, 2);
    // A failure the node is asked again for frees its slot.
    assert!(this.answered(&first[0], FetchAnswer::Failed { retryable: true }));
    let last = this.sendable();
    assert_eq!(last.len(), 1);
    assert_ne!(last[0].node, first[0].node);
    assert!(!this.take_reroute());
    drop(this);
    // The next round asks the failed node again.
    leader.reroute(&next, "test", START_MS).unwrap();
    let mut this = shared.lock().unwrap();
    assert!(this.sendable().is_empty(), "two out already");
    assert!(this.answered(&first[1], FetchAnswer::Failed { retryable: false }));
    let again = this.sendable();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].node, first[0].node);
}

#[test]
fn a_round_after_failed_nodes_asks_another_reroute() {
    let (mut leader, shared) = allocation(8);
    let state = stored();
    let next = leader.reroute(&state, "test", START_MS).unwrap().unwrap();
    let sent = shared.lock().unwrap().sendable();
    assert_eq!(sent.len(), 3);
    for fetch in &sent {
        let answer = FetchAnswer::Failed { retryable: false };
        assert!(shared.lock().unwrap().answered(fetch, answer));
    }
    leader.reroute(&next, "test", START_MS).unwrap();
    let mut this = shared.lock().unwrap();
    assert!(this.take_reroute());
    assert!(!this.take_reroute(), "taken once");
}

#[test]
fn a_dead_node_delays_its_replica_until_the_timeout_after_apply() {
    let (mut leader, shared) = allocation(4);
    let state = recorded("dead_node_promotes_and_delays");
    let now = START_MS + 5_000;
    let next = leader
        .disassociate_dead_nodes(&state, "node-left", now)
        .unwrap()
        .expect("the dead node's copies moved");
    let mut this = shared.lock().unwrap();
    assert!(this.staged.is_some() && this.delays.is_empty());
    // A minute (`index.unassigned.node_left.delayed_timeout`) from the round.
    assert_eq!(this.applied(&next, now), Some(now + 60_000));
    assert!(this.staged.is_none() && !this.delays.is_empty());
    // Half a minute on, half a minute is left.
    assert_eq!(this.applied(&next, now + 30_000), Some(now + 60_000));
}

#[test]
fn a_dead_node_round_with_nothing_to_move_makes_no_state() {
    let (mut leader, shared) = allocation(4);
    let state = recorded("dead_none");
    let next = leader
        .disassociate_dead_nodes(&state, "node-left", START_MS)
        .unwrap();
    assert!(next.is_none());
    assert!(shared.lock().unwrap().staged.is_none());
}

#[test]
fn delayed_allocation_with_a_bad_timeout_is_not_timed() {
    let (mut leader, shared) = allocation(4);
    let state = recorded("dead_node_promotes_and_delays");
    let mut next = leader
        .disassociate_dead_nodes(&state, "node-left", START_MS)
        .unwrap()
        .unwrap();
    for (name, _) in state.metadata.indices.iter() {
        let meta = next.metadata.indices.make_mut(name).unwrap();
        meta.settings.0.insert(
            "index.unassigned.node_left.delayed_timeout".into(),
            SettingValue::String("soon".into()),
        );
    }
    assert_eq!(shared.lock().unwrap().applied(&next, START_MS), None);
}

#[test]
fn transient_settings_win_over_persistent_over_the_node() {
    let mut state = recorded("new_index_r0");
    let set = |s: &mut Settings, v: &str| {
        s.0.insert("k".into(), SettingValue::String(v.into()));
    };
    let mut node = Settings::default();
    set(&mut node, "node");
    assert_eq!(cluster_settings(&node, &state).get("k"), Some("node"));
    set(&mut state.metadata.persistent_settings, "persistent");
    assert_eq!(cluster_settings(&node, &state).get("k"), Some("persistent"));
    set(&mut state.metadata.transient_settings, "transient");
    assert_eq!(cluster_settings(&node, &state).get("k"), Some("transient"));
}

#[test]
fn refusals_carry_javas_exception_names() {
    let missing = failure(AllocationError::IndexNotFound { index: "i".into() });
    assert_eq!(
        missing,
        TaskFailure::Exception {
            exception: "IndexNotFoundException",
            message: "no such index [i]".into(),
        }
    );
    let setting = failure(AllocationError::Setting {
        key: "k".into(),
        message: "bad k".into(),
    });
    assert_eq!(
        setting,
        TaskFailure::Exception {
            exception: "IllegalArgumentException",
            message: "bad k".into(),
        }
    );
    let other = failure(AllocationError::Unsupported {
        what: "splits",
        detail: "[i][0]".into(),
    });
    assert!(matches!(other, TaskFailure::Refused(m) if m.contains("splits")));
}

#[test]
fn a_failure_is_kept_as_the_bytes_it_came_in() {
    let exception = RemoteException::rejected("full");
    let read = WireException {
        exception: exception.clone(),
        raw: vec![7, 8, 9],
    };
    let raw = raw_exception(&read).unwrap();
    assert_eq!(raw.bytes, [1, 7, 8, 9]);
    assert_eq!(raw.summary, exception);
    // One built here is written after the flag.
    let built = raw_exception(&WireException::new(exception.clone())).unwrap();
    let mut written = Vec::new();
    WireException::new(exception)
        .write(&mut Output::new(&mut written, usize::MAX))
        .unwrap();
    assert_eq!(built.bytes[0], 1);
    assert_eq!(built.bytes[1..], written[..]);
}

#[test]
fn a_fetch_is_asked_by_its_kind_and_its_answer_read_back() {
    let (mut leader, shared) = allocation(8);
    leader.reroute(&stored(), "test", START_MS).unwrap();
    let mut fetch = shared.lock().unwrap().sendable().remove(0);
    let (action, request) = fetch_request(&fetch);
    assert_eq!(action, actions::STARTED_SHARDS_BATCH);
    assert_eq!(request.shards[..], fetch.shards[..]);
    let node = stored().nodes.nodes.get(&fetch.node).unwrap().clone();
    let batch = NodeGatewayStartedShardsBatch {
        node,
        shards: Vec::new(),
    };
    let mut body = Vec::new();
    batch
        .write(&mut Output::new(&mut body, usize::MAX))
        .unwrap();
    let answer = answer_of(&fetch, Ok(&body));
    assert!(matches!(answer, FetchAnswer::Started(b) if b == batch));
    // A node's failure is asked again only for a rejection or a time-out.
    let rejected = RemoteException::rejected("busy");
    let answer = answer_of(&fetch, Err(&rejected));
    assert!(matches!(answer, FetchAnswer::Failed { retryable: true }));
    // Bytes that do not read are a failure not asked again.
    let answer = answer_of(&fetch, Ok(&[0xff]));
    assert!(matches!(answer, FetchAnswer::Failed { retryable: false }));
    fetch.kind = FetchKind::Store;
    assert_eq!(fetch_request(&fetch).0, actions::SHARD_STORE_BATCH);
    let answer = answer_of(&fetch, Ok(&[0xff]));
    assert!(matches!(answer, FetchAnswer::Failed { retryable: false }));
}
