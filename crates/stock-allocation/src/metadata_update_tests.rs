use oss_stock_cluster_state::wire::settings::SettingValue;

use super::*;
use crate::DelayClock;
use crate::ids::SequenceIds;
use crate::nodes::RoutingNodes;
use crate::testkit::{before, shard};

fn ids_of(metadata: &Metadata, name: &str, shard: i32) -> Vec<String> {
    let mut ids = in_sync(metadata.indices.get(name).unwrap(), shard);
    ids.sort();
    ids
}

/// Initializes the unassigned primary of `case` under `existing` with
/// `source`, then applies the changes.
fn forced(case: &str, existing: &str, source: RecoverySource) -> Metadata {
    let state = before(case);
    let mut nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let mut changes = Changes::default();
    let s = shard(&state, "i", 0);
    let slot = nodes.by_allocation_id(&s, "p0").unwrap();
    let info = crate::unassigned::plain(
        crate::unassigned::reason::NODE_LEFT,
        "gone".into(),
        1,
        false,
    );
    nodes.fail_shard(slot, &info, 0, &mut changes).unwrap();
    let position = nodes.unassigned().iter().position(|c| c.primary()).unwrap();
    let mut copy = nodes.unassigned()[position].clone();
    copy.routing.recovery_source = Some(source);
    nodes.unassigned_mut()[position] = copy;
    nodes
        .initialize_unassigned(
            position,
            "n1",
            Some(existing),
            0,
            &mut changes,
            &mut SequenceIds::new("x"),
        )
        .unwrap();
    let table = crate::service::table_for_tests(&state, &nodes);
    apply_changes(&state.metadata, &table, &changes)
        .unwrap()
        .unwrap()
}

#[test]
fn a_forced_primary_resets_the_in_sync_set() {
    // p0 started on n1, in sync {p0, old}: it fails, then a new copy is forced.
    let empty = forced("stale_ids_only", "fresh", RecoverySource::EmptyStore);
    assert!(ids_of(&empty, "i", 0).is_empty());
    let stale = forced(
        "stale_ids_only",
        "fresh",
        RecoverySource::ExistingStore {
            bootstrap_new_history_uuid: true,
        },
    );
    assert_eq!(
        ids_of(&stale, "i", 0),
        vec![FORCED_ALLOCATION_ID.to_owned()]
    );
    let snapshot = forced("stale_ids_only", "fresh", RecoverySource::LocalShards);
    assert_eq!(ids_of(&snapshot, "i", 0), vec!["fresh".to_owned()]);
    let terms = |m: &Metadata| m.indices.get("i").unwrap().primary_terms.get(&0).copied();
    assert_eq!(terms(&empty), Some(2));
}

#[test]
fn stale_ids_never_empty_a_set_and_need_a_known_index() {
    let state = before("stale_ids_only");
    let s = shard(&state, "i", 0);
    let all = |ids: &[&str]| -> Vec<StaleShard> {
        ids.iter()
            .map(|id| StaleShard {
                shard: s.clone(),
                allocation_id: (*id).to_owned(),
            })
            .collect()
    };
    assert!(
        remove_stale_ids(&state.metadata, &all(&["p0", "old"]))
            .unwrap()
            .is_none()
    );
    let pruned = remove_stale_ids(&state.metadata, &all(&["old", "old"]))
        .unwrap()
        .unwrap();
    assert_eq!(ids_of(&pruned, "i", 0), vec!["p0".to_owned()]);
    let old_version = state.metadata.indices.get("i").unwrap().version;
    assert_eq!(pruned.indices.get("i").unwrap().version, old_version + 1);
    let mut elsewhere = s.clone();
    elsewhere.index.uuid = "other".into();
    let refused = remove_stale_ids(
        &state.metadata,
        &[StaleShard {
            shard: elsewhere,
            allocation_id: "old".into(),
        }],
    );
    assert!(matches!(
        refused,
        Err(AllocationError::IndexNotFound { .. })
    ));
}

#[test]
fn an_index_without_a_replica_count_is_refused() {
    let mut state = before("start_replica");
    let mut index = state.metadata.indices.get("i").unwrap().as_ref().clone();
    index
        .settings
        .0
        .insert(NUMBER_OF_REPLICAS.into(), SettingValue::Null);
    state
        .metadata
        .indices
        .insert("i".into(), std::sync::Arc::new(index));
    let mut nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let mut changes = Changes::default();
    let s = shard(&state, "i", 0);
    let slot = nodes.by_allocation_id(&s, "r0").unwrap();
    nodes
        .start_shard(slot, &mut changes, &mut SequenceIds::new("x"))
        .unwrap();
    let table = crate::service::table_for_tests(&state, &nodes);
    let refused = apply_changes(&state.metadata, &table, &changes);
    assert!(matches!(refused, Err(AllocationError::Inconsistent { .. })));
    let mut no_shard = table.clone();
    no_shard.indices = Default::default();
    assert!(apply_changes(&state.metadata, &no_shard, &changes).is_err());
}
