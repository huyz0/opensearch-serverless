use oss_stock_cluster_state::nodes::DiscoveryNodes;
use oss_stock_coordination::settings::CheckSettings;
use oss_stock_leader::followers::{DISCONNECTED, HEALTH_CHECK_FAILED, RETRY_COUNT_EXCEEDED};
use oss_stock_leader::{CheckAnswer, CheckId, CheckStep, FollowersChecker};
use oss_transport::node::DiscoveryNode;

use crate::rounds::{manager, node, with_nodes};

const SETTINGS: CheckSettings = CheckSettings {
    interval: 1_000,
    timeout: 10_000,
    retry_count: 3,
};

fn nodes(list: &[DiscoveryNode]) -> DiscoveryNodes {
    with_nodes(1, list).nodes
}

/// The checks sent, as (id, node id).
fn sent(steps: &[CheckStep]) -> Vec<(CheckId, String)> {
    steps
        .iter()
        .map(|step| match step {
            CheckStep::Send { id, to } => (*id, to.id.clone()),
            other => panic!("not a send: {other:?}"),
        })
        .collect()
}

fn failed(steps: &[CheckStep]) -> (String, &'static str) {
    match steps {
        [CheckStep::Failed { node, reason }] => (node.id.clone(), *reason),
        other => panic!("not one failure: {other:?}"),
    }
}

fn ids(sent: &[(CheckId, String)]) -> Vec<&str> {
    sent.iter().map(|(_, id)| id.as_str()).collect()
}

#[test]
fn every_other_node_is_checked_at_once_managers_first() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let list = [node("d", "d-eph", false), manager("a"), manager("b")];
    let steps = sent(&checker.set_nodes(&nodes(&list), "a"));
    assert_eq!(ids(&steps), vec!["b", "d"]);
    // Nothing waits while every check is in flight; known nodes get no
    // second checker.
    assert_eq!(checker.next_wake_ms(), None);
    assert!(checker.set_nodes(&nodes(&list), "a").is_empty());
    assert_eq!(checker.known().len(), 2);
    assert_eq!(checker.timeout_ms(), 10_000);
}

#[test]
fn the_next_check_goes_out_an_interval_after_the_answer() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let first = sent(&checker.set_nodes(&nodes(&[manager("a"), manager("b")]), "a"));
    assert!(
        checker
            .answered(first[0].0, CheckAnswer::Ok, 500)
            .is_empty()
    );
    assert_eq!(checker.next_wake_ms(), Some(1_500));
    assert!(checker.wake(1_499).is_empty());
    let second = sent(&checker.wake(1_500));
    assert_eq!(ids(&second), vec!["b"]);
    assert_ne!(second[0].0, first[0].0);
    // An answer to the old check is ignored.
    assert!(
        checker
            .answered(first[0].0, CheckAnswer::Unreachable, 1_600)
            .is_empty()
    );
    // A dynamic interval applies to the next wait; the retry count stays.
    checker.set_settings(CheckSettings {
        interval: 200,
        timeout: 50,
        retry_count: 1,
    });
    assert_eq!(checker.timeout_ms(), 50);
    checker.answered(second[0].0, CheckAnswer::Failed, 2_000);
    assert_eq!(checker.next_wake_ms(), Some(2_200));
}

#[test]
fn a_node_fails_after_the_retry_count_of_failures_in_a_row() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let mut id = sent(&checker.set_nodes(&nodes(&[manager("a"), manager("b")]), "a"))[0].0;
    let mut now = 0;
    // Two failures, then an answer: the count starts again.
    for answer in [CheckAnswer::Failed, CheckAnswer::Failed, CheckAnswer::Ok] {
        assert!(checker.answered(id, answer, now).is_empty());
        now += 1_000;
        id = sent(&checker.wake(now))[0].0;
    }
    for _ in 0..2 {
        assert!(checker.answered(id, CheckAnswer::Failed, now).is_empty());
        now += 1_000;
        id = sent(&checker.wake(now))[0].0;
    }
    let steps = checker.answered(id, CheckAnswer::Failed, now);
    assert_eq!(failed(&steps), ("b".to_owned(), RETRY_COUNT_EXCEEDED));
    assert_eq!(checker.next_wake_ms(), None);
}

#[test]
fn an_unreachable_or_unhealthy_node_fails_at_once() {
    for (answer, reason) in [
        (CheckAnswer::Unreachable, DISCONNECTED),
        (CheckAnswer::Unhealthy, HEALTH_CHECK_FAILED),
    ] {
        let mut checker = FollowersChecker::new(SETTINGS);
        let id = sent(&checker.set_nodes(&nodes(&[manager("a"), manager("b")]), "a"))[0].0;
        assert_eq!(
            failed(&checker.answered(id, answer, 0)),
            ("b".to_owned(), reason)
        );
    }
}

#[test]
fn a_dropped_connection_fails_a_checked_node() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let b = manager("b");
    checker.set_nodes(&nodes(&[manager("a"), b.clone()]), "a");
    assert_eq!(
        failed(&checker.disconnected(&b)),
        ("b".to_owned(), DISCONNECTED)
    );
    // Failed already: nothing more.
    assert!(checker.disconnected(&b).is_empty());
    assert!(checker.disconnected(&manager("x")).is_empty());
}

#[test]
fn a_failed_node_gets_no_checker_until_it_leaves_and_rejoins() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let list = [manager("a"), manager("b")];
    let first = sent(&checker.set_nodes(&nodes(&list), "a"))[0].0;
    checker.answered(first, CheckAnswer::Unreachable, 0);
    assert_eq!(checker.faulty(), [manager("b")]);
    assert_eq!(checker.known(), vec![&manager("b")]);
    // Still in the state: not checked again.
    assert!(checker.set_nodes(&nodes(&list), "a").is_empty());
    // Removed, the failure is forgotten; back, it is checked again.
    assert!(checker.set_nodes(&nodes(&[manager("a")]), "a").is_empty());
    assert!(checker.faulty().is_empty());
    assert_eq!(
        ids(&sent(&checker.set_nodes(&nodes(&list), "a"))),
        vec!["b"]
    );
    // The same id with a new process is another node.
    let restarted = node("b", "b-eph-2", true);
    let steps = sent(&checker.set_nodes(&nodes(&[manager("a"), restarted]), "a"));
    assert_eq!(ids(&steps), vec!["b"]);
    assert_eq!(checker.known(), vec![&node("b", "b-eph-2", true)]);
}

#[test]
fn clearing_stops_every_checker() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let id = sent(&checker.set_nodes(&nodes(&[manager("a"), manager("b")]), "a"))[0].0;
    checker.clear();
    assert!(checker.known().is_empty());
    assert!(checker.answered(id, CheckAnswer::Unreachable, 0).is_empty());
}

#[test]
fn an_answer_to_a_check_of_a_node_removed_and_back_is_ignored() {
    let mut checker = FollowersChecker::new(SETTINGS);
    let list = [manager("a"), manager("b")];
    let old = sent(&checker.set_nodes(&nodes(&list), "a"))[0].0;
    checker.set_nodes(&nodes(&[manager("a")]), "a");
    let new = sent(&checker.set_nodes(&nodes(&list), "a"))[0].0;
    assert!(
        checker
            .answered(old, CheckAnswer::Unreachable, 0)
            .is_empty()
    );
    assert!(checker.faulty().is_empty());
    assert_eq!(
        failed(&checker.answered(new, CheckAnswer::Unreachable, 0)).1,
        DISCONNECTED
    );
}
