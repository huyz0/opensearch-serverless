//! The member's cluster, as its committed state shows it, and its gate.

use std::sync::Arc;

use oss_writer::mapping::Mapping;

use super::super::committed::Committed;
use super::super::data_plane::test_state;
use super::cluster_growth::{InState, gate};
use super::mapping_put::Cluster;

fn committed() -> (Arc<Committed>, String) {
    let state = test_state(20, "rust-1", &[]);
    let uuid = state
        .metadata
        .indices
        .get("logs")
        .unwrap()
        .settings
        .get("index.uuid")
        .unwrap()
        .to_string();
    let committed = Arc::new(Committed::default());
    committed.applied(Arc::new(state));
    (committed, uuid)
}

fn mapping(json: &str) -> Mapping {
    Mapping::parse(json.as_bytes()).unwrap()
}

// Spec: docs/specs/stock-shard-actions/SPEC.md AC-18
#[test]
fn the_committed_state_gives_the_manager_and_the_mapping_of_the_index_named_with_its_uuid() {
    let (committed, uuid) = committed();
    let cluster = InState::new(Arc::clone(&committed));
    let state = committed.get().unwrap();
    let manager = cluster.manager().expect("elected");
    assert_eq!(Some(manager.id), state.nodes.cluster_manager.clone());
    let held = cluster.mapping("logs", &uuid).expect("held");
    assert_eq!(held.to_json(), mapping(LOGS).to_json());
    let again = cluster.mapping("logs", &uuid).expect("held");
    assert!(Arc::ptr_eq(&held, &again), "read once a state version");
    let mut newer = (*state).clone();
    newer.version += 1;
    committed.applied(Arc::new(newer));
    assert!(
        !Arc::ptr_eq(&held, &cluster.mapping("logs", &uuid).unwrap()),
        "read again"
    );
    assert!(
        cluster.mapping("logs", "another-uuid").is_none(),
        "a re-created index"
    );
    assert!(cluster.mapping("other", &uuid).is_none());
    assert!(
        InState::new(Arc::new(Committed::default()))
            .manager()
            .is_none()
    );
}

// Spec: docs/specs/stock-shard-actions/SPEC.md AC-18
#[test]
fn the_gate_gives_the_cluster_s_mapping_once_it_names_every_new_field_and_object() {
    let (committed, uuid) = committed();
    let gate = gate(&committed);
    let held = |json: &str| {
        gate.held("logs", &uuid, &mapping(json))
            .map(|m| m.to_json())
    };
    assert_eq!(
        held(r#"{"properties":{"msg":{"type":"keyword"}}}"#),
        Some(mapping(LOGS).to_json()),
        "named under another type: the shard takes the cluster's"
    );
    assert!(held(LOGS).is_some());
    assert!(held(r#"{"properties":{"msg":{"type":"text"},"new":{"type":"long"}}}"#).is_none());
    assert!(
        held(r#"{"properties":{"obj":{"properties":{}}}}"#).is_none(),
        "a new object"
    );
    assert!(gate.held("logs", "another-uuid", &mapping(LOGS)).is_none());
}

/// The recorded index's mapping.
const LOGS: &str = r#"{"properties":{"level":{"type":"keyword"},"msg":{"type":"text"}}}"#;
