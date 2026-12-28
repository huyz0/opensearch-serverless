//! The digest writer election (docs/specs/lease-heartbeat AC-5).

use crate::leases::{Fleet, TTL, lease};
use oss_cluster::Membership;

/// Three nodes, each renewed once.
fn three(fleet: &Fleet) -> Vec<Membership> {
    ["n1", "n2", "n3"]
        .iter()
        .map(|id| {
            let node = fleet.node();
            node.renew(&lease(id)).unwrap();
            node
        })
        .collect()
}

// docs/specs/lease-heartbeat AC-5: the election skips a member the index no
// longer names.
#[test]
fn the_next_lowest_id_writes_the_digest_in_the_refresh_that_sees_a_verdict() {
    let fleet = Fleet::new();
    let nodes = three(&fleet);
    for node in &nodes {
        node.refresh().unwrap();
    }
    // n2 has seen n1, which has the lowest id, so n2 does not write.
    let digest = || fleet.read("cluster/members/members-digest").unwrap().0;
    // A verdict revokes n1 and takes it off the index.
    let verdict = nodes[2].revoke_dead("n1", "en1");
    assert_eq!(verdict, oss_cluster::lease::DeadOutcome::Revoked);
    fleet.clock.advance(TTL / 3 + 1);
    nodes[1].renew(&lease("n2")).unwrap();
    nodes[2].renew(&lease("n3")).unwrap();
    let before = digest();
    nodes[1].refresh().unwrap();
    assert_ne!(digest(), before, "n2 is the lowest id the index names");
}

#[test]
fn a_member_the_index_still_names_keeps_the_digest_writing_to_it() {
    let fleet = Fleet::new();
    let nodes = three(&fleet);
    for node in &nodes {
        node.refresh().unwrap();
    }
    let digest = || fleet.read("cluster/members/members-digest").unwrap().0;
    fleet.clock.advance(TTL / 3 + 1);
    for (node, id) in nodes.iter().zip(["n1", "n2", "n3"]) {
        node.renew(&lease(id)).unwrap();
    }
    let before = digest();
    nodes[1].refresh().unwrap();
    assert_eq!(digest(), before, "n1 is listed and lower, so n2 leaves it");
}
