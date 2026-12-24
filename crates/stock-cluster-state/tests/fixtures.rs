//! Cluster states and diffs recorded from a stock OpenSearch 3.10.0 node
//! (`tests/fixtures/README.md`): each decodes, writes back byte for byte,
//! and each diff applied to its state N gives state N+1.

mod support;

use oss_stock_cluster_state::{ClusterState, ClusterStateDiff, StateError, WireCtx};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

fn state(version: i64, ctx: &WireCtx<'_>) -> ClusterState {
    let bytes = support::read(&format!("state-{version}"));
    ClusterState::from_bytes(&bytes, ctx).unwrap()
}

#[test]
fn every_recorded_state_writes_back_byte_for_byte() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let states = support::recorded("state-");
    assert!(states.len() >= 3, "fixtures missing");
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
    let diffs = support::recorded("diff-");
    assert!(diffs.len() >= 3, "fixtures missing");
    let mut applied = 0;
    for (name, bytes) in diffs {
        let diff =
            ClusterStateDiff::from_bytes(&bytes, &ctx).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut again = Vec::new();
        diff.write(&mut Output::new(&mut again, 1 << 24), &ctx)
            .unwrap();
        assert_eq!(again, bytes, "{name}");
        let mut parts = name.trim_start_matches("diff-").split('-');
        let from: i64 = parts.next().unwrap().parse().unwrap();
        let to: i64 = parts.next().unwrap().parse().unwrap();
        if from == 0 {
            continue;
        }
        let after = diff
            .apply(&state(from, &ctx), &ctx)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(after, state(to, &ctx), "{name}");
        applied += 1;
    }
    assert!(applied >= 3);
}

#[test]
fn a_diff_applies_only_to_the_state_it_was_made_from() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let bytes = support::read("diff-2-3");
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
