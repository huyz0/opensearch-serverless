//! A lease that may hold quorum log epochs (`quorum_log`): listed dead and
//! never pruned until a reaper collected the node's log ensemble register
//! (docs/specs/ebs-quorum-upkeep U3).

use crate::leases::{Fleet, TTL, ids, lease};

#[test]
fn a_marked_dead_lease_is_listed_and_kept_until_its_marker_is_forgotten() {
    for deletes in [false, true] {
        let fleet = Fleet::new();
        let watcher = fleet.node_with(fleet.config(deletes));
        watcher.renew(&lease("n0")).unwrap();
        let mut marked = lease("n2");
        marked.quorum_log = true;
        fleet.node().renew(&marked).unwrap();
        fleet.clock.advance(TTL + 10 * TTL);
        watcher.renew(&lease("n0")).unwrap();
        let seen = watcher.refresh().unwrap();
        assert_eq!(ids(&seen.dead_with_epochs), ["n2"]);
        assert_eq!(fleet.index(), ["n0", "n2"], "kept past ten lifetimes");
        // Only the dead process's lease loses the marker.
        assert!(!watcher.forget_quorum_log("n2", "eother").unwrap());
        assert!(watcher.forget_quorum_log("n2", "en2").unwrap());
        assert!(!fleet.lease("n2").unwrap().quorum_log);
        assert!(watcher.forget_quorum_log("n2", "en2").unwrap(), "none left");
        assert!(watcher.forget_quorum_log("absent", "e").unwrap());
        watcher.renew(&lease("n0")).unwrap();
        let seen = watcher.refresh().unwrap();
        assert!(seen.dead_with_epochs.is_empty());
        assert_eq!(fleet.index(), ["n0"], "pruned like any other");
    }
}

#[test]
fn a_live_marked_lease_keeps_its_marker() {
    let fleet = Fleet::new();
    let mut marked = lease("n2");
    marked.quorum_log = true;
    fleet.node().renew(&marked).unwrap();
    assert!(
        !fleet.node().forget_quorum_log("n2", "en2").unwrap(),
        "live"
    );
    assert!(fleet.lease("n2").unwrap().quorum_log);
}

#[test]
fn a_clean_leave_never_deletes_a_marked_lease() {
    let fleet = Fleet::new();
    let node = fleet.node_with(fleet.config(true));
    let mut marked = lease("n2");
    marked.quorum_log = true;
    node.renew(&marked).unwrap();
    node.release("n2").unwrap();
    // Not deleted, as one naming S3 epochs; off the index as that one is
    // too (the node's next process finds its own register).
    let kept = fleet.lease("n2").expect("kept");
    assert!(kept.quorum_log);
    assert!(!fleet.index().iter().any(|id| id == "n2"));
}
