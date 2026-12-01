//! The reclaim drain runs on one node of the fleet: every other node's tick
//! asks the store for nothing.

#![cfg(feature = "writer")]

use std::sync::Arc;

use oss_format::NodeLease;
use oss_node::index_delete::DrainGate;
use oss_node::writer::LiveLeases;
use oss_testkit::budget;

fn lease(id: &str) -> NodeLease {
    let mut lease = NodeLease::new(id, "e", "a", 0);
    lease.set_roles(["ingest".to_owned()]);
    lease
}

fn fleet(n: usize) -> (Arc<LiveLeases>, Vec<String>) {
    let ids: Vec<String> = (0..n).map(|i| format!("node-{i}")).collect();
    let live = Arc::new(LiveLeases::default());
    live.set(ids.iter().map(|id| lease(id)).collect());
    (live, ids)
}

fn gate(live: &Arc<LiveLeases>, id: &str) -> DrainGate {
    let live = Arc::clone(live);
    let id = id.to_owned();
    DrainGate::new(move || live.designated("reclaim-drain", &id))
}

#[test]
fn one_node_of_the_fleet_drains_per_tick() {
    let (live, ids) = fleet(50);
    let open = ids.iter().filter(|id| gate(&live, id).is_open()).count();
    budget::check(
        "reclaim.drain.idle.listing_nodes",
        u64::try_from(open).unwrap(),
        "nodes of a 50-node fleet whose reclaim gate is open",
    );
}

#[test]
fn a_node_that_has_seen_no_members_does_not_drain() {
    let live = Arc::new(LiveLeases::default());
    assert!(!gate(&live, "node-0").is_open());
}

#[test]
fn the_role_moves_when_the_drainer_leaves() {
    let (live, ids) = fleet(5);
    let first = ids.iter().find(|id| gate(&live, id).is_open()).unwrap();
    live.set(
        ids.iter()
            .filter(|id| *id != first)
            .map(|id| lease(id))
            .collect(),
    );
    assert!(!gate(&live, first).is_open());
    assert_eq!(ids.iter().filter(|id| gate(&live, id).is_open()).count(), 1);
}
