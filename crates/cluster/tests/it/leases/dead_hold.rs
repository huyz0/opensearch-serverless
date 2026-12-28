//! docs/specs/dead-lease-read-backoff: a node that cannot reap a dead node
//! reads its lease less often than every refresh.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::S3Op;
use oss_cluster::{DeadReadPolicy, Membership};
use oss_format::{NodeLease, NodeLogEpoch};

use crate::leases::{Fleet, TTL, ids, lease};

fn logged(id: &str) -> NodeLease {
    let mut l = lease(id);
    l.node_log = vec![NodeLogEpoch {
        epoch: 7,
        trim: 0,
        landed: 0,
    }];
    l
}

/// Four nodes, the last dead for 20 s with its epochs named, and the
/// others renewed; `policy` set on the second.
fn rig(policy: Option<DeadReadPolicy>) -> (Fleet, Vec<Membership>) {
    let fleet = Fleet::new();
    let nodes: Vec<Membership> = ["n1", "n2", "n3", "n4"]
        .iter()
        .map(|id| {
            let node = fleet.node();
            let l = if *id == "n4" { logged(id) } else { lease(id) };
            node.renew(&l).unwrap();
            node
        })
        .collect();
    fleet.clock.advance(TTL + 20_000);
    for (node, id) in nodes.iter().zip(["n1", "n2", "n3"]) {
        node.renew(&lease(id)).unwrap();
    }
    // A first refresh reads the live leases, so later ones differ only by the dead one.
    nodes[1].refresh().unwrap();
    nodes[1].set_dead_read_policy(policy);
    (fleet, nodes)
}

/// The GETs of `n2`'s next refresh, and what it reported dead.
fn refresh(fleet: &Fleet, node: &Membership) -> (u64, Vec<String>) {
    let before = fleet.count(S3Op::Get);
    let seen = node.refresh().unwrap();
    (
        fleet.count(S3Op::Get) - before,
        seen.dead_with_epochs
            .iter()
            .map(|l| l.node_id.clone())
            .collect(),
    )
}

fn policy(may_reap: &Arc<AtomicBool>) -> DeadReadPolicy {
    let flag = Arc::clone(may_reap);
    Arc::new(move |_, _| flag.load(Ordering::Relaxed))
}

// AC-1
#[test]
fn without_a_policy_a_dead_lease_is_read_on_every_refresh() {
    let (fleet, nodes) = rig(None);
    let (first, dead) = refresh(&fleet, &nodes[1]);
    let (second, _) = refresh(&fleet, &nodes[1]);
    assert_eq!(dead, ["n4"]);
    assert_eq!(first, second);
    assert!(second >= 1);
}

// AC-2 and AC-5
#[test]
fn a_node_that_cannot_reap_reads_a_dead_lease_once_per_interval_and_still_reports_it() {
    let (fleet, nodes) = rig(Some(policy(&Arc::new(AtomicBool::new(false)))));
    let (first, dead) = refresh(&fleet, &nodes[1]);
    assert_eq!(dead, ["n4"]);
    fleet.clock.advance(1_000);
    let (second, dead) = refresh(&fleet, &nodes[1]);
    assert_eq!(dead, ["n4"], "the held copy is still reported");
    assert_eq!(second + 1, first, "the dead lease is the one read saved");
    // Past the interval it is read again.
    fleet.clock.advance(TTL);
    for (node, id) in nodes.iter().zip(["n1", "n2", "n3"]) {
        node.renew(&lease(id)).unwrap();
    }
    let (third, dead) = refresh(&fleet, &nodes[1]);
    assert_eq!(dead, ["n4"]);
    assert!(third > second, "{third} reads against {second}");
}

// AC-3 and AC-4
#[test]
fn a_node_that_may_reap_reads_fresh_including_when_it_becomes_one_mid_interval() {
    let may = Arc::new(AtomicBool::new(false));
    let (fleet, nodes) = rig(Some(policy(&may)));
    let (first, _) = refresh(&fleet, &nodes[1]);
    fleet.clock.advance(1_000);
    let (held, _) = refresh(&fleet, &nodes[1]);
    assert_eq!(held + 1, first);
    may.store(true, Ordering::Relaxed);
    let (fresh, dead) = refresh(&fleet, &nodes[1]);
    assert_eq!(dead, ["n4"]);
    assert_eq!(fresh, held + 1, "the held lease is read in that refresh");
}

// AC-6: a node that comes back is seen live once its interval has run out.
#[test]
fn a_dead_node_that_renews_is_seen_live_after_its_interval() {
    let (fleet, nodes) = rig(Some(policy(&Arc::new(AtomicBool::new(false)))));
    refresh(&fleet, &nodes[1]);
    nodes[3].renew(&lease("n4")).unwrap();
    fleet.clock.advance(TTL);
    for (node, id) in nodes.iter().zip(["n1", "n2", "n3"]) {
        node.renew(&lease(id)).unwrap();
    }
    nodes[3].renew(&lease("n4")).unwrap();
    let seen = nodes[1].refresh().unwrap();
    assert!(ids(&seen.live).contains(&"n4"));
    assert!(seen.dead_with_epochs.is_empty());
}

// AC-9
#[test]
fn a_snapshot_made_from_a_held_copy_carries_the_copys_age() {
    let (fleet, nodes) = rig(Some(policy(&Arc::new(AtomicBool::new(false)))));
    refresh(&fleet, &nodes[1]);
    fleet.clock.advance(1_000);
    refresh(&fleet, &nodes[1]);
    let view = nodes[1].export_view().unwrap();
    assert!(view.age_millis >= 1_000, "{}", view.age_millis);
}

// AC-7: a lease read after its log was forgotten drops out with its held copy.
#[test]
fn a_held_lease_whose_log_was_forgotten_is_dropped_when_next_read() {
    let (fleet, nodes) = rig(Some(policy(&Arc::new(AtomicBool::new(false)))));
    let (_, dead) = refresh(&fleet, &nodes[1]);
    assert_eq!(dead, ["n4"]);
    let seen = nodes[0].refresh().unwrap();
    assert!(
        nodes[0]
            .forget_node_log("n4", &seen.dead_with_epochs[0].node_log)
            .unwrap()
    );
    fleet.clock.advance(TTL);
    for (node, id) in nodes.iter().zip(["n1", "n2", "n3"]) {
        node.renew(&lease(id)).unwrap();
    }
    let (_, dead) = refresh(&fleet, &nodes[1]);
    assert!(dead.is_empty(), "{dead:?}");
}
