//! Cluster states and diffs recorded from a stock OpenSearch 3.10.0 node
//! (`tests/fixtures/README.md`): each decodes, writes back byte for byte,
//! and each diff applied to its state N gives state N+1.

mod support;

use std::sync::Arc;

use oss_stock_cluster_state::{ClusterState, ClusterStateDiff, StateError, WireCtx};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

fn state_of(set: &str, version: i64, ctx: &WireCtx<'_>) -> ClusterState {
    let bytes = support::read(set, &format!("state-{version}"));
    ClusterState::from_bytes(&bytes, ctx).unwrap()
}

fn state(version: i64, ctx: &WireCtx<'_>) -> ClusterState {
    let bytes = support::read("single-node", &format!("state-{version}"));
    ClusterState::from_bytes(&bytes, ctx).unwrap()
}

#[test]
fn every_recorded_state_writes_back_byte_for_byte() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let states = support::recorded_all("state-");
    assert!(states.len() >= 60, "fixtures missing");
    for (name, bytes) in states {
        let state =
            ClusterState::from_bytes(&bytes, &ctx).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut again = Vec::new();
        state
            .write(&mut Output::new(&mut again, 1 << 24), &ctx)
            .unwrap();
        assert_eq!(again, bytes, "{name}");
    }
}

#[test]
fn every_recorded_diff_writes_back_and_makes_the_next_state() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let mut applied = 0;
    for set in support::SETS {
        let diffs = support::recorded(set, "diff-");
        assert!(diffs.len() >= 3, "{set}: fixtures missing");
        for (name, bytes) in diffs {
            let diff = ClusterStateDiff::from_bytes(&bytes, &ctx)
                .unwrap_or_else(|e| panic!("{set}/{name}: {e}"));
            let mut again = Vec::new();
            diff.write(&mut Output::new(&mut again, 1 << 24), &ctx)
                .unwrap();
            assert_eq!(again, bytes, "{set}/{name}");
            let mut parts = name.trim_start_matches("diff-").split('-');
            let from: i64 = parts.next().unwrap().parse().unwrap();
            let to: i64 = parts.next().unwrap().parse().unwrap();
            if from == 0 {
                continue;
            }
            let after = diff
                .apply(&state_of(set, from, &ctx), &ctx)
                .unwrap_or_else(|e| panic!("{set}/{name}: {e}"));
            assert_eq!(after, state_of(set, to, &ctx), "{set}/{name}");
            applied += 1;
        }
    }
    assert!(applied >= 60);
}

/// A diff shares every index it leaves alone with the state before, so a
/// follower applying it and a leader building the next state copy only
/// the indices that changed.
#[test]
fn a_diff_shares_the_indices_it_leaves_alone() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let (mut shared, mut copied) = (0, 0);
    let (mut routes_shared, mut routes_replaced) = (0, 0);
    for set in support::SETS {
        for (name, bytes) in support::recorded(set, "diff-") {
            let diff = ClusterStateDiff::from_bytes(&bytes, &ctx).unwrap();
            let mut parts = name.trim_start_matches("diff-").split('-');
            let from: i64 = parts.next().unwrap().parse().unwrap();
            if from == 0 {
                continue;
            }
            let before = state_of(set, from, &ctx);
            let after = diff.apply(&before, &ctx).unwrap();
            let meta = &diff.metadata.indices;
            for (key, index) in after.metadata.indices.iter() {
                let touched = meta.diffs.iter().any(|(k, _)| k == key)
                    || meta.upserts.iter().any(|(k, _)| k == key);
                let same = before
                    .metadata
                    .indices
                    .get(key)
                    .is_some_and(|b| Arc::ptr_eq(b, index));
                assert_eq!(same, !touched, "{set}/{name}: metadata of {key}");
                if same {
                    shared += 1;
                } else {
                    copied += 1;
                }
            }
            let routing = &diff.routing_table.indices;
            for (key, table) in after.routing_table.indices.iter() {
                let replaced = routing.upserts.iter().any(|(k, _)| k == key)
                    || routing.diffs.iter().any(|(k, d)| k == key && d.0.is_some());
                let same = before
                    .routing_table
                    .indices
                    .get(key)
                    .is_some_and(|b| Arc::ptr_eq(b, table));
                assert_eq!(same, !replaced, "{set}/{name}: routing of {key}");
                if same {
                    routes_shared += 1;
                } else {
                    routes_replaced += 1;
                }
            }
        }
    }
    assert!(shared > 0 && copied > 0, "shared {shared}, copied {copied}");
    assert!(
        routes_shared > 0 && routes_replaced > 0,
        "routing shared {routes_shared}, replaced {routes_replaced}"
    );
}

/// A diff made from two recorded states is, byte for byte, the diff the
/// Java manager wrote between them. One allowance: Java compares cluster
/// blocks by identity (`ClusterBlocks` has no `equals`), so it can send
/// unchanged blocks whole; there the blocks are taken from Java's diff
/// before comparing, and must equal the state's.
#[test]
fn a_diff_made_from_two_states_is_the_one_java_wrote() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let mut made = 0;
    let mut differ = Vec::new();
    for set in support::SETS {
        for (name, bytes) in support::recorded(set, "diff-") {
            let mut parts = name.trim_start_matches("diff-").split('-');
            let from: i64 = parts.next().unwrap().parse().unwrap();
            let to: i64 = parts.next().unwrap().parse().unwrap();
            if from == 0 {
                continue;
            }
            let (before, after) = (state_of(set, from, &ctx), state_of(set, to, &ctx));
            let mut diff = ClusterStateDiff::between(&before, &after, &ctx).unwrap();
            let java = ClusterStateDiff::from_bytes(&bytes, &ctx).unwrap();
            if diff.blocks.0.is_none() && java.blocks.0.is_some() {
                assert_eq!(java.blocks.0.as_ref(), Some(&after.blocks), "{set}/{name}");
                diff.blocks = java.blocks.clone();
            }
            let mut written = Vec::new();
            diff.write(&mut Output::new(&mut written, 1 << 24), &ctx)
                .unwrap();
            if written != bytes {
                differ.push(format!("{set}/{name}"));
            }
            assert_eq!(diff.apply(&before, &ctx).unwrap(), after, "{set}/{name}");
            made += 1;
        }
    }
    assert!(made >= 60);
    assert!(differ.is_empty(), "differ from Java's bytes: {differ:?}");
}

#[test]
fn a_diff_applies_only_to_the_state_it_was_made_from() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let bytes = support::read("single-node", "diff-2-3");
    let diff = ClusterStateDiff::from_bytes(&bytes, &ctx).unwrap();
    assert!(matches!(
        diff.apply(&state(4, &ctx), &ctx),
        Err(StateError::DiffMismatch { .. })
    ));
    // Applied to the state it makes, it changes nothing.
    assert_eq!(diff.apply(&state(3, &ctx), &ctx).unwrap(), state(3, &ctx));
}

/// The values the recording steps set (`tests/fixtures/README.md`), so a
/// pair of same-typed fields swapped in both reader and writer fails.
#[test]
fn recorded_states_hold_the_values_the_steps_set() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let states: Vec<ClusterState> = (1..=16).map(|v| state(v, &ctx)).collect();

    // The node votes for itself and is the cluster manager.
    let last = states.last().unwrap();
    let manager = last.nodes.cluster_manager.clone().unwrap();
    let coordination = &last.metadata.coordination;
    assert!(coordination.last_committed.contains(&manager));
    assert!(coordination.last_accepted.contains(&manager));
    assert!(last.nodes.nodes.contains_key(manager.as_str()));

    // Both indices, before `metrics` is deleted.
    let both = states
        .iter()
        .rev()
        .find(|s| {
            s.metadata.indices.contains_key("metrics")
                && s.routing_table.indices.contains_key("metrics")
        })
        .unwrap();
    let logs = both.routing_table.indices.get("logs").unwrap();
    assert_eq!(logs.shards.len(), 2);
    let metrics = both.routing_table.indices.get("metrics").unwrap();
    let copies = &metrics.shards.get(&0).unwrap().shards;
    assert_eq!(copies.iter().filter(|c| c.primary).count(), 1);
    assert_eq!(copies.iter().filter(|c| !c.primary).count(), 2);
    let replica = copies.iter().find(|c| !c.primary).unwrap();
    assert_eq!(
        replica.state,
        oss_stock_cluster_state::routing::shard::state::UNASSIGNED
    );
    assert!(replica.current_node_id.is_none());
    let alias = both
        .metadata
        .indices
        .get("metrics")
        .unwrap()
        .aliases
        .get("m")
        .unwrap();
    assert_eq!(alias.write_index, Some(true));
    assert!(alias.filter.is_some());
    assert!(alias.index_routing.is_some() && alias.search_routing.is_some());

    // The mapping update raised the mapping version and left the settings one.
    let first_logs = states
        .iter()
        .find_map(|s| s.metadata.indices.get("logs"))
        .unwrap();
    let last_logs = last.metadata.indices.get("logs").unwrap();
    assert!(last_logs.mapping_version > first_logs.mapping_version);
    assert!(
        last_logs.settings_version > first_logs.settings_version,
        "the write block is a settings change"
    );
    assert_eq!(
        last.metadata
            .templates
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["t1"]
    );

    // `index.blocks.write` on `logs`: INDEX_WRITE_BLOCK, id 8, write level.
    let block = last.blocks.indices.get("logs").unwrap().as_slice();
    assert_eq!(block.len(), 1);
    let block = &block[0];
    assert_eq!(
        (block.id, block.description.as_str(), block.status.as_str()),
        (8, "index write (api)", "FORBIDDEN")
    );
    assert_eq!(block.levels, [1]);
    assert!(!block.retryable && !block.disable_state_persistence && !block.allow_release_resources);
    assert!(!last.metadata.indices.contains_key("metrics"));
}

/// What the three-node recording steps produce: started replicas, a
/// relocation, a rollover with every condition met, a shard failed for
/// good, and a node that left.
#[test]
fn three_node_states_hold_what_the_steps_made() {
    use oss_stock_cluster_state::metadata::parts::Condition;
    use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
    use oss_transport::exception::ExceptionKind;

    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let states: Vec<ClusterState> = support::recorded("three-nodes", "state-")
        .iter()
        .map(|(_, bytes)| ClusterState::from_bytes(bytes, &ctx).unwrap())
        .collect();
    let copies = |s: &ClusterState| -> Vec<ShardRouting> {
        s.routing_table
            .indices
            .iter()
            .flat_map(|(_, index)| index.shards.iter().flat_map(|(_, t)| t.shards.clone()))
            .collect()
    };
    let all: Vec<ShardRouting> = states.iter().flat_map(copies).collect();

    assert!(all.iter().any(|c| !c.primary && c.state == state::STARTED));
    let relocating = all.iter().find(|c| c.state == state::RELOCATING).unwrap();
    assert!(relocating.relocating_node_id.is_some() && relocating.expected_shard_size.is_some());
    assert!(
        relocating
            .allocation_id
            .as_ref()
            .unwrap()
            .relocation_id
            .is_some()
    );

    let rolled = states
        .iter()
        .find_map(|s| {
            s.metadata
                .indices
                .get("ro-000001")?
                .rollover_infos
                .get("ro")
                .cloned()
        })
        .unwrap();
    assert_eq!(
        rolled.conditions,
        [
            Condition::MaxAge(1),
            Condition::MaxDocs(1),
            Condition::MaxSize(1)
        ]
    );

    // ALLOCATION_FAILED (7) after its retries, failed with a
    // RecoveryFailedException (44) whose chain the transport reads whole.
    let last = states.iter().max_by_key(|s| s.version).unwrap();
    let failed = copies(last)
        .into_iter()
        .filter_map(|c| c.unassigned_info)
        .find(|u| u.reason == 7)
        .unwrap();
    assert!(failed.failed_allocations >= 5);
    let failure = failed.failure.unwrap();
    assert_eq!(failure.summary.kind, Some(ExceptionKind::OpenSearch(44)));
    assert!(failure.summary.complete);
    // NODE_LEFT (8): replicas of the stopped node.
    assert!(
        copies(last)
            .iter()
            .any(|c| c.unassigned_info.as_ref().is_some_and(|u| u.reason == 8))
    );
    assert_eq!(last.nodes.nodes.len(), 2);
}
