use oss_stock_cluster_state::nodes::DiscoveryNodes;
use oss_stock_leader::{LagDetector, Lagging};
use oss_transport::node::DiscoveryNode;

use crate::rounds::{manager, node, with_nodes};

fn nodes(list: &[&DiscoveryNode]) -> DiscoveryNodes {
    let list: Vec<DiscoveryNode> = list.iter().map(|n| (*n).clone()).collect();
    with_nodes(1, &list).nodes
}

fn lagging(node: &DiscoveryNode, applied: i64, version: i64) -> Lagging {
    Lagging {
        node: node.clone(),
        applied,
        version,
    }
}

#[test]
fn a_node_behind_a_completed_publication_a_time_out_later_is_lagging() {
    let mut lag = LagDetector::new(90_000, 8);
    let (a, b, c) = (manager("a"), manager("b"), node("c", "c-eph", false));
    lag.set_tracked(&nodes(&[&a, &b, &c]), "a");
    assert_eq!(lag.tracked(), vec![&b, &c]);
    lag.applied(&b, 7);
    lag.start(7, 1_000);
    // Only c is behind.
    assert_eq!(lag.next_wake_ms(), Some(91_000));
    assert!(lag.wake(90_999).is_empty());
    assert_eq!(lag.wake(91_000), vec![lagging(&c, 0, 7)]);
    assert_eq!(lag.next_wake_ms(), None);
}

#[test]
fn a_node_that_applies_in_time_is_not_lagging() {
    let mut lag = LagDetector::new(1_000, 8);
    let b = manager("b");
    lag.set_tracked(&nodes(&[&b]), "a");
    lag.start(5, 0);
    lag.start(6, 10);
    lag.applied(&b, 5);
    // An older version reported later does not lower it.
    lag.applied(&b, 3);
    assert_eq!(lag.wake(2_000), vec![lagging(&b, 5, 6)]);
    lag.applied(&b, 6);
    lag.start(6, 3_000);
    assert_eq!(lag.next_wake_ms(), None);
    // An untracked node's report changes nothing.
    lag.applied(&manager("x"), 9);
    assert_eq!(lag.tracked(), vec![&b]);
}

#[test]
fn a_node_that_leaves_drops_its_checks_and_starts_afresh_when_back() {
    let mut lag = LagDetector::new(1_000, 8);
    let b = manager("b");
    lag.set_tracked(&nodes(&[&b]), "a");
    lag.applied(&b, 4);
    lag.start(5, 0);
    lag.set_tracked(&nodes(&[]), "a");
    assert!(lag.tracked().is_empty());
    lag.set_tracked(&nodes(&[&b]), "a");
    assert!(lag.wake(5_000).is_empty());
    lag.start(5, 5_000);
    // Back at version 0.
    assert_eq!(lag.wake(6_000), vec![lagging(&b, 0, 5)]);
    // A tracked node stays as it is when tracked again.
    lag.applied(&b, 5);
    lag.set_tracked(&nodes(&[&b]), "a");
    lag.start(5, 7_000);
    assert_eq!(lag.next_wake_ms(), None);
    lag.start(6, 7_000);
    lag.clear();
    assert!(lag.tracked().is_empty() && lag.next_wake_ms().is_none());
}

#[test]
fn past_the_bound_the_newest_check_replaces_the_last_and_the_time_out_is_dynamic() {
    let mut lag = LagDetector::new(1_000, 2);
    let b = manager("b");
    lag.set_tracked(&nodes(&[&b]), "a");
    lag.start(1, 0);
    lag.set_timeout(500);
    lag.start(2, 0);
    lag.start(3, 100);
    assert_eq!(lag.next_wake_ms(), Some(600));
    // Caught up to the replaced version, still behind the newest.
    lag.applied(&b, 2);
    assert_eq!(lag.wake(1_000), vec![lagging(&b, 2, 3)]);
    assert!(lag.wake(5_000).is_empty());
    // A bound under two is two, a zero time-out is 1 ms.
    let mut lag = LagDetector::new(0, 0);
    lag.set_tracked(&nodes(&[&b]), "a");
    lag.start(1, 0);
    lag.start(2, 0);
    lag.start(3, 0);
    assert_eq!(lag.next_wake_ms(), Some(1));
    assert_eq!(lag.wake(1).len(), 2);
    lag.set_timeout(0);
    lag.start(4, 10);
    assert_eq!(lag.next_wake_ms(), Some(11));
}

#[test]
fn a_new_process_with_the_same_id_is_another_node() {
    let mut lag = LagDetector::new(1_000, 8);
    let (b1, b2) = (node("b", "b-1", true), node("b", "b-2", true));
    lag.set_tracked(&nodes(&[&b1]), "a");
    lag.applied(&b1, 5);
    lag.start(6, 0);
    lag.set_tracked(&nodes(&[&b2]), "a");
    assert!(lag.wake(5_000).is_empty());
    lag.applied(&b1, 9);
    lag.start(6, 5_000);
    assert_eq!(lag.wake(6_000), vec![lagging(&b2, 0, 6)]);
}
