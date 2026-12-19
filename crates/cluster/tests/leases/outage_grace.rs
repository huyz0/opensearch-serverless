//! docs/specs/metadata-on-state/SPEC.md AC-31: back from an outage of the
//! lease store, a node with the grace on revokes no other node's lease for
//! one lifetime after its own renewal lands again, so the others renew
//! first; with the grace off (the default) it revokes at once, as before.

use oss_cluster::lease::DeadOutcome;

use crate::{Fleet, TTL, lease};

/// Two nodes join, then the store answers no one for two lifetimes, and
/// `n1` renews first when it comes back. What `n1` may do to `n2`'s lease.
fn back_from_an_outage(grace: bool) -> (bool, DeadOutcome, bool) {
    let fleet = Fleet::new();
    let (n1, n2) = (fleet.node(), fleet.node());
    n1.set_outage_grace(grace);
    n1.renew(&lease("n1")).unwrap();
    n2.renew(&lease("n2")).unwrap();
    // ARITH: test times.
    fleet.clock.advance(2 * TTL);
    n1.renew(&lease("n1")).unwrap();
    let taken = n1.revoke("n2", None);
    let judged = n1.revoke_dead("n2", "en2");
    // One lifetime after its return, a node still silent is taken.
    fleet.clock.advance(TTL);
    let later = n1.revoke("n2", None);
    (taken, judged, later)
}

#[test]
fn back_from_an_outage_a_node_gives_the_others_a_lifetime_to_renew() {
    assert_eq!(
        back_from_an_outage(true),
        (false, DeadOutcome::Withheld, true)
    );
    let (taken, _, _) = back_from_an_outage(false);
    assert!(
        taken,
        "with the grace off the expired lease is taken at once"
    );
}

#[test]
fn a_node_that_renews_in_time_waits_only_after_its_first_renewal() {
    let fleet = Fleet::new();
    let (n1, n2) = (fleet.node(), fleet.node());
    n1.set_outage_grace(true);
    n2.renew(&lease("n2")).unwrap();
    n1.renew(&lease("n1")).unwrap();
    // n1 renews every third of a lifetime; n2 falls silent.
    for _ in 0..4 {
        // ARITH: test times.
        fleet.clock.advance(TTL / 3);
        n1.renew(&lease("n1")).unwrap();
    }
    assert!(!n1.in_outage_grace(fleet.clock.now()));
    assert!(n1.revoke("n2", None), "an expired lease is taken");
}
