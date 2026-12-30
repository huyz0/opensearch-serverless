use super::*;
use crate::changes::Changes;
use crate::ids::SequenceIds;
use crate::testkit::{before, shard};
use crate::unassigned::{plain, reason};

fn round(case: &str) -> (ClusterState, RoutingNodes) {
    let state = before(case);
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    assert_eq!(nodes.recount(), Ok(()));
    (state, nodes)
}

#[test]
fn a_replica_initializes_relocates_and_starts_with_tallies_kept() {
    // p0 started on n1, the replica unassigned (a replica of a new index).
    let (state, mut nodes) = round("fail_lone_primary");
    let s = shard(&state, "i", 0);
    let (mut changes, mut ids) = (Changes::default(), SequenceIds::new("id"));
    assert_eq!(nodes.counts(), (0, 0, 0));
    let slot = nodes
        .initialize_unassigned(0, "n2", None, 7, &mut changes, &mut ids)
        .unwrap();
    assert!(nodes.unassigned().is_empty() && changes.changed());
    assert_eq!(nodes.at(slot).and_then(Copy::allocation_id), Some("id0"));
    assert_eq!(nodes.counts(), (0, 1, 0));
    assert_eq!(nodes.recount(), Ok(()));
    let r = nodes.recoveries();
    assert_eq!((r.initial_incoming("n2"), r.initial_outgoing("n1")), (1, 1));
    assert_eq!(
        (
            r.incoming("n2"),
            r.outgoing("n1"),
            r.initial_primaries_incoming("n1")
        ),
        (0, 0, 0)
    );
    nodes.start_shard(slot, &mut changes, &mut ids).unwrap();
    assert_eq!(nodes.counts(), (0, 0, 0));
    assert_eq!(nodes.recount(), Ok(()));
    let target = nodes
        .relocate_shard(slot, "n3", 9, &mut changes, &mut ids)
        .unwrap();
    assert_eq!(nodes.counts(), (0, 0, 1));
    assert_eq!(nodes.recount(), Ok(()));
    assert_eq!(nodes.recoveries().incoming("n3"), 1);
    assert_eq!(
        nodes
            .copy_by_allocation_id(&s, "id1")
            .map(Copy::is_relocation_target),
        Some(true)
    );
    nodes.start_shard(target, &mut changes, &mut ids).unwrap();
    assert_eq!(nodes.counts(), (0, 0, 0));
    assert_eq!(nodes.recount(), Ok(()));
    assert_eq!(nodes.node("n2").map(RoutingNode::is_empty), Some(true));
    assert_eq!(nodes.node("n3").map(RoutingNode::len), Some(1));
    assert_eq!(nodes.assigned_copies(&s).len(), 2);
    assert!(nodes.table_copies().iter().all(|c| c.started()));
    assert!(nodes.ignored().is_empty());
}

#[test]
fn a_peer_recovery_needs_a_primary() {
    let (state, mut nodes) = round("fail_lone_primary");
    let s = shard(&state, "i", 0);
    let (mut changes, mut ids) = (Changes::default(), SequenceIds::new("id"));
    let primary = nodes.by_allocation_id(&s, "p0").unwrap();
    let info = plain(reason::NODE_LEFT, "gone".into(), 1, false);
    nodes.fail_shard(primary, &info, 0, &mut changes).unwrap();
    let replica = nodes
        .unassigned()
        .iter()
        .position(|c| !c.primary())
        .unwrap();
    let refused = nodes.initialize_unassigned(replica, "n2", None, 1, &mut changes, &mut ids);
    assert!(
        matches!(refused, Err(AllocationError::Inconsistent { .. })),
        "{refused:?}"
    );
    let nowhere = nodes.initialize_unassigned(0, "n9", None, 1, &mut changes, &mut ids);
    assert!(nowhere.is_err());
    let past = nodes.initialize_unassigned(5, "n2", None, 1, &mut changes, &mut ids);
    assert!(past.is_err());
}

#[test]
fn two_copies_of_a_shard_on_one_node_are_refused() {
    let mut state = before("start_replica");
    let mut table = state
        .routing_table
        .indices
        .get("i")
        .unwrap()
        .as_ref()
        .clone();
    let mut copies = table.shards.get(&0).unwrap().clone();
    for copy in &mut copies.shards {
        copy.current_node_id = Some("n1".into());
    }
    table.shards.insert(0, copies);
    state
        .routing_table
        .indices
        .insert("i".into(), std::sync::Arc::new(table));
    let refused = RoutingNodes::new(&state, &DelayClock::new(), 0);
    assert!(matches!(refused, Err(AllocationError::Inconsistent { .. })));
}

#[test]
fn nodes_outside_the_cluster_still_hold_their_copies() {
    let (state, nodes) = round("dead_two_nodes");
    // n1 and n2 left the cluster but hold copies: they are in the round
    // without a node, and Java's map order lists every node.
    assert!(nodes.node("n1").is_some_and(|n| n.node.is_none()));
    assert!(nodes.node("n3").is_some_and(|n| n.node.is_some()));
    let mut order = nodes.node_ids_in_java_order();
    order.sort();
    assert_eq!(order, vec!["n1", "n2", "n3"]);
    let s = shard(&state, "i", 0);
    assert_eq!(nodes.slots_on("n9"), Vec::<Slot>::new());
    assert_eq!(nodes.slots_on("n1").len(), 1);
    assert!(nodes.slot_on("n1", &s).is_some() && nodes.slot_on("n9", &s).is_none());
}

#[test]
fn the_unassigned_list_sorts_stably_and_takes_copies_back_at_its_end() {
    let state = crate::testkit::decided("max_retry");
    let mut nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let key = |c: &Copy| (c.shard.index.name.clone(), c.shard.id, !c.primary());
    let before: Vec<_> = nodes.unassigned().iter().map(key).collect();
    nodes.sort_unassigned_by(|a, b| key(b).cmp(&key(a)));
    let mut sorted = before.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_ne!(before, sorted, "the fixture must start out of order");
    assert_eq!(
        nodes.unassigned().iter().map(key).collect::<Vec<_>>(),
        sorted
    );
    let drained = nodes.drain_unassigned();
    assert!(nodes.unassigned().is_empty());
    for copy in drained.into_iter().rev() {
        nodes.push_unassigned(copy);
    }
    sorted.reverse();
    assert_eq!(
        nodes.unassigned().iter().map(key).collect::<Vec<_>>(),
        sorted
    );
}
