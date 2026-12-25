use std::path::Path;

use oss_stock_coordination::Applier;
use oss_stock_coordination::wire::{Publication, RejectionKind};

use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

use super::StateApplier;

/// A recorded 3.10.0 state or diff of the three-node set
/// (`crates/stock-cluster-state/tests/fixtures/README.md`).
#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn recorded(stem: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/three-nodes")
        .join(format!("{stem}.bin"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn decoded(bytes: &[u8]) -> ClusterState {
    let customs = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

fn encoded(state: &ClusterState) -> Vec<u8> {
    let customs = oss_stock_cluster_state::customs::registry();
    let mut buf = Vec::new();
    state
        .write(
            &mut Output::new(&mut buf, 1 << 26),
            &WireCtx::new(WireVersion::SHELL, &customs).unwrap(),
        )
        .unwrap();
    buf
}

fn applier() -> StateApplier {
    StateApplier::new(oss_stock_cluster_state::customs::registry())
}

#[test]
fn a_full_state_then_each_diff_reads_as_the_recorded_state() {
    let mut applier = applier();
    let first = applier
        .read(&Publication::full(&recorded("state-2")))
        .unwrap();
    assert_eq!(first.version, 2);
    applier.accept();
    for version in 3..=12 {
        let diff = recorded(&format!("diff-{}-{version}", version - 1));
        let summary = applier.read(&Publication::diff(&diff)).unwrap();
        let whole = applier
            .validate(&recorded(&format!("state-{version}")))
            .unwrap();
        assert_eq!(summary, whole, "version {version}");
        applier.accept();
        applier.commit(summary.term, summary.version);
        let committed = applier.committed().expect("committed");
        assert_eq!(
            committed,
            &decoded(&recorded(&format!("state-{version}"))),
            "version {version}"
        );
    }
}

#[test]
fn the_summary_names_the_manager_and_the_eligible_nodes() {
    let summary = applier().validate(&recorded("state-20")).unwrap();
    let manager = summary.cluster_manager.expect("a manager");
    assert!(
        summary
            .cluster_manager_nodes
            .iter()
            .any(|n| n.ephemeral_id == manager.ephemeral_id)
    );
    assert_eq!(
        summary.cluster_manager_nodes.len(),
        3,
        "three eligible nodes"
    );
    assert!(summary.cluster_uuid_committed);
}

#[test]
fn a_diff_with_no_state_before_it_asks_for_the_full_state() {
    let refused = applier()
        .read(&Publication::diff(&recorded("diff-2-3")))
        .unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IncompatibleVersion);
}

#[test]
fn a_diff_on_another_state_asks_for_the_full_state() {
    let mut applier = applier();
    applier
        .read(&Publication::full(&recorded("state-2")))
        .unwrap();
    applier.accept();
    let refused = applier
        .read(&Publication::diff(&recorded("diff-5-6")))
        .unwrap_err();
    assert_eq!(
        refused.kind,
        RejectionKind::IncompatibleVersion,
        "{refused:?}"
    );
}

#[test]
fn bytes_that_are_no_state_are_an_illegal_argument() {
    let refused = applier().read(&Publication::full(&[0xff; 16])).unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalArgument);
    let refused = applier().validate(&[]).unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalArgument);
}

#[test]
fn only_the_accepted_state_of_that_term_and_version_is_committed() {
    let mut applier = applier();
    let summary = applier
        .read(&Publication::full(&recorded("state-2")))
        .unwrap();
    applier.commit(summary.term, summary.version);
    assert!(applier.committed().is_none(), "read but not accepted");
    applier.accept();
    applier.commit(summary.term, summary.version + 1);
    applier.commit(summary.term + 1, summary.version);
    assert!(applier.committed().is_none(), "another term or version");
    applier.commit(summary.term, summary.version);
    assert_eq!(applier.committed().map(|s| s.version), Some(2));
}

#[test]
fn a_discarded_state_is_never_accepted() {
    let mut applier = applier();
    applier
        .read(&Publication::full(&recorded("state-2")))
        .unwrap();
    applier.accept();
    let next = applier
        .read(&Publication::full(&recorded("state-3")))
        .unwrap();
    applier.discard();
    applier.accept();
    applier.commit(next.term, next.version);
    assert!(applier.committed().is_none(), "state 3 was dropped");
    // The diff still applies on state 2, the one accepted.
    applier
        .read(&Publication::diff(&recorded("diff-2-3")))
        .unwrap();
}

#[test]
fn a_state_with_a_custom_no_codec_reads_is_refused_naming_it() {
    let refused = StateApplier::new(CustomRegistry::empty())
        .validate(&recorded("state-20"))
        .unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalArgument);
    assert!(refused.message.contains("custom ["), "{}", refused.message);
}

#[test]
fn a_cluster_publishing_through_a_repository_is_refused_at_join() {
    let mut state = decoded(&recorded("state-20"));
    let ids: Vec<String> = state.nodes.nodes.keys().cloned().collect();
    let (last, all_but) = ids.split_last().unwrap();
    for (n, id) in all_but.iter().chain([last]).enumerate() {
        let mut node = state.nodes.nodes.get(id).unwrap().clone();
        node.attributes
            .push(("remote_store.state.repository".into(), "state".into()));
        // The last node names its routing table under the other prefix.
        let prefix = if n == ids.len() - 1 {
            "remote_publication"
        } else {
            "remote_store"
        };
        node.attributes.push((
            format!("{prefix}.routing_table.repository"),
            "routing".into(),
        ));
        state.nodes.nodes.insert(id.clone(), node);
    }
    let refused = applier().validate(&encoded(&state)).unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalArgument);
    assert!(
        refused.message.contains("remote cluster-state publication"),
        "{}",
        refused.message
    );

    // One node without them, and the manager publishes over the transport.
    let mut node = state.nodes.nodes.get(last).unwrap().clone();
    node.attributes
        .retain(|(key, _)| !key.ends_with(".routing_table.repository"));
    state.nodes.nodes.insert(last.clone(), node);
    applier()
        .validate(&encoded(&state))
        .expect("a cluster publishing over the transport");
}

#[test]
fn a_committed_state_that_could_place_a_stock_shard_here_is_noted() {
    let placement = super::super::placement::Placement::parse("hybrid", "").unwrap();
    let mut applier = applier().with_placement(placement);
    let state = decoded(&recorded("state-20"));
    applier.read(&Publication::full(&encoded(&state))).unwrap();
    applier.accept();
    applier.commit(state.metadata.coordination.term, state.version);
    let why = applier
        .placement_problem
        .clone()
        .expect("no awareness: unguarded");
    assert!(why.contains("shard_indexing_pressure_enabled"), "{why}");
}
