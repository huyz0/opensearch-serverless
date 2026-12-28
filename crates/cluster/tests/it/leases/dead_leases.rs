//! docs/specs/ebs-repair AC-2: every listed dead lease not yet pruned, from
//! the reads a refresh makes anyway.

use oss_blob::S3Op;
use oss_cluster::lease::DeadLease;
use oss_format::NodeLogEpoch;

use crate::leases::{Fleet, TTL, lease};

fn ids(dead: &[DeadLease]) -> Vec<&str> {
    let mut ids: Vec<&str> = dead.iter().map(|d| d.node_id.as_str()).collect();
    ids.sort_unstable();
    ids
}

// docs/specs/ebs-repair AC-2
#[test]
fn a_refresh_names_every_dead_lease_until_it_is_pruned_with_no_extra_read() {
    let fleet = Fleet::new();
    let watcher = fleet.node();
    watcher.renew(&lease("n0")).unwrap();
    fleet.node().renew(&lease("n1")).unwrap();
    let mut logged = lease("n2");
    logged.node_log = vec![NodeLogEpoch {
        epoch: 7,
        trim: 0,
        landed: 0,
    }];
    fleet.node().renew(&logged).unwrap();
    watcher.refresh().unwrap();
    assert!(watcher.dead_leases().is_empty(), "all live");
    fleet.clock.advance(TTL + 1);
    watcher.renew(&lease("n0")).unwrap();
    let before = fleet.count(S3Op::Get);
    watcher.refresh().unwrap();
    let reads = fleet.count(S3Op::Get) - before;
    let dead = watcher.dead_leases();
    assert_eq!(ids(&dead), ["n1", "n2"], "with and without epochs");
    let n1 = dead.iter().find(|d| d.node_id == "n1").unwrap();
    assert_eq!(n1.ephemeral_id, lease("n1").ephemeral_id);
    assert_eq!(n1.expires_at_millis, crate::leases::T0 + TTL, "as stamped");
    // A later refresh reads what it reads anyway: the index and the two
    // dead leases, which no held copy stands in for.
    let again = fleet.count(S3Op::Get);
    watcher.refresh().unwrap();
    let later = fleet.count(S3Op::Get) - again;
    assert_eq!(later, 3, "{reads} then {later}");
    // Ten lifetimes on, the one naming no epoch is pruned and no longer named.
    fleet.clock.advance(10 * TTL);
    watcher.renew(&lease("n0")).unwrap();
    watcher.refresh().unwrap();
    assert_eq!(ids(&watcher.dead_leases()), ["n2"]);
    // A restart under the same id is live again, and not named.
    fleet.node().renew(&lease("n2")).unwrap();
    watcher.refresh().unwrap();
    assert!(watcher.dead_leases().is_empty());
}
