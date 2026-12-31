use oss_stock_coordination::wire::node_text;
use oss_stock_leader::Priority;

use crate::leader_routing::{applied, failed_tasks, in_flight, refused, routed, taken};
use crate::leader_sim::{Setup, peer, settle};

#[test]
fn a_reroute_joins_a_pending_one_at_the_same_priority() {
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![peer("d0", false)],
            ..Setup::default()
        },
        &[],
    );
    in_flight(&mut l);
    let _ = taken(&calls);
    l.wake(30_000);
    let _ = settle(&mut l, 30_000, &["d0"]);
    // The post-join reroute is in flight now; these queue behind it.
    l.reroute("first", Priority::Normal, 30_000);
    l.reroute("same", Priority::Normal, 30_000);
    l.reroute("later", Priority::Low, 30_000);
    let pending: Vec<String> = l
        .pending_tasks(30_000)
        .iter()
        .map(|t| t.source.clone())
        .filter(|s| !s.contains("post-join"))
        .collect();
    assert_eq!(pending, ["cluster_reroute(first)"]);
    l.wake(60_000);
    let seen = settle(&mut l, 60_000, &[]);
    let made = taken(&calls);
    assert_eq!(
        made.last().map(String::as_str),
        Some("reroute first at 60000")
    );
    assert!(
        !made
            .iter()
            .any(|c| c.contains("same") || c.contains("later"))
    );
    assert!(!applied(&seen).is_empty());
}

#[test]
fn a_more_urgent_reroute_promotes_the_pending_one() {
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![peer("d0", false)],
            ..Setup::default()
        },
        &[],
    );
    in_flight(&mut l);
    assert!(!l.is_idle(), "a publication is in flight");
    // The post-join reroute (HIGH) is pending.
    l.reroute("urgent", Priority::Urgent, 0);
    let _ = taken(&calls);
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    assert_eq!(taken(&calls), ["reroute urgent at 30000"]);
    assert_eq!(applied(&seen).len(), 2, "the join, then one reroute");
    assert!(l.is_idle(), "the reroute ran and nothing is queued");
}

#[test]
fn a_failed_reroute_publishes_nothing_is_logged_and_the_next_request_runs() {
    let (mut l, calls) = routed(Setup::default(), &["reroute"]);
    assert!(l.is_idle());
    l.reroute("first", Priority::Normal, 0);
    let seen = settle(&mut l, 0, &[]);
    assert!(l.is_idle(), "a failed reroute leaves nothing queued");
    assert!(applied(&seen).is_empty());
    assert_eq!(
        failed_tasks(&seen),
        [(
            "cluster_reroute(first)".to_owned(),
            refused("reroute failed")
        )]
    );
    l.reroute("second", Priority::Normal, 0);
    assert_eq!(taken(&calls), ["reroute first at 0", "reroute second at 0"]);
}

#[test]
fn a_full_queue_holds_removals_and_the_most_urgent_reroute_for_later() {
    let d0 = peer("d0", false);
    let d2 = peer("d2", false);
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![d0.clone(), d2.clone()],
            limit: 1,
            ..Setup::default()
        },
        &[],
    );
    // The post-join reroute fills the queue.
    in_flight(&mut l);
    l.remove_node(d2.clone(), "lagging", 0);
    l.remove_node(d2.clone(), "again", 0);
    l.reroute("normal", Priority::Normal, 0);
    l.reroute("urgent", Priority::Urgent, 0);
    l.reroute("low", Priority::Low, 0);
    let _ = taken(&calls);
    for now in [30_000, 60_000, 90_000, 120_000] {
        l.wake(now);
        let _ = settle(&mut l, now, &[]);
    }
    assert!(!l.state().nodes.nodes.contains_key("d2"));
    assert_eq!(
        taken(&calls),
        [
            "reroute post-join reroute at 30000".to_owned(),
            format!(
                "disassociate d0,d1,rust [{} reason: lagging]",
                node_text(&d2)
            ),
            "reroute urgent at 30000".to_owned(),
        ]
    );
}

#[test]
fn with_a_full_queue_the_first_of_the_most_urgent_reroutes_is_held() {
    let d0 = peer("d0", false);
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![d0.clone(), peer("d2", false), peer("d3", false)],
            limit: 1,
            ..Setup::default()
        },
        &[],
    );
    // A removal in flight, d2 silent, and another filling the queue.
    l.remove_node(d0, "lagging", 0);
    let _ = settle(&mut l, 0, &["d2"]);
    l.remove_node(peer("d3", false), "lagging", 0);
    l.reroute("a", Priority::Normal, 0);
    l.reroute("b", Priority::Normal, 0);
    l.reroute("d", Priority::Low, 0);
    let _ = taken(&calls);
    for now in [30_000, 60_000] {
        l.wake(now);
        let _ = settle(&mut l, now, &[]);
    }
    let made = taken(&calls);
    assert_eq!(
        made.iter()
            .filter(|c| c.starts_with("reroute"))
            .collect::<Vec<_>>(),
        ["reroute a at 30000"]
    );
}
