//! A verdict whose witness is the lease itself
//! (docs/specs/zone-loss-takeover/SPEC.md, AC-2): nothing is revoked until
//! the lease has missed a renewal, and the slot is asked for only then.

use std::cell::Cell;

use oss_blob::S3Op;
use oss_cluster::lease::DeadOutcome;

use crate::{Fleet, TTL, lease};

/// When a lease renewed at the fleet's start has missed its renewal on a
/// watcher of the fleet: a third of its stamp plus the skew margin.
fn due(fleet: &Fleet, stamp: i64) -> i64 {
    stamp / 3 + fleet.node().skew_margin_millis()
}

// docs/specs/zone-loss-takeover AC-2
#[test]
fn a_lease_that_has_not_missed_a_renewal_is_refused_and_no_slot_is_asked() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    fleet.clock.advance(due(&fleet, TTL));
    let asked = Cell::new(0);
    let puts = fleet.count(S3Op::Put);
    let outcome = watcher.revoke_missed("n1", "en1", &mut || {
        asked.set(asked.get() + 1);
        true
    });
    assert_eq!(outcome, DeadOutcome::NotMissed);
    assert_eq!(asked.get(), 0, "a one-sided cut spends no slot");
    assert_eq!(fleet.count(S3Op::Put), puts, "nothing written");
    assert!(!fleet.lease("n1").unwrap().revoked);
    assert_eq!(fleet.index(), vec!["n1".to_owned()]);
}

// docs/specs/zone-loss-takeover AC-2
#[test]
fn a_lease_past_its_renewal_is_revoked_once_admitted_and_left_when_not() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    fleet.clock.advance(due(&fleet, TTL) + 1);
    let puts = fleet.count(S3Op::Put);
    assert_eq!(
        watcher.revoke_missed("n1", "en1", &mut || false),
        DeadOutcome::Withheld
    );
    assert_eq!(fleet.count(S3Op::Put), puts, "nothing written");
    let asked = Cell::new(0);
    let outcome = watcher.revoke_missed("n1", "en1", &mut || {
        asked.set(asked.get() + 1);
        true
    });
    assert_eq!(outcome, DeadOutcome::Revoked);
    assert_eq!(asked.get(), 1);
    assert!(fleet.lease("n1").unwrap().revoked);
    assert!(fleet.index().is_empty());
}

// docs/specs/zone-loss-takeover AC-2, AC-6: a lease stamped long renews by a
// third of its own stamp, so it is not missed at a third of the watcher's.
#[test]
fn the_renewal_due_is_read_from_the_leases_own_stamp() {
    let fleet = Fleet::new();
    let peer = fleet.node();
    peer.set_stamp_lifetime(Some(TTL * 4));
    peer.renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    fleet.clock.advance(due(&fleet, TTL) + 1);
    assert_eq!(
        watcher.revoke_missed("n1", "en1", &mut || true),
        DeadOutcome::NotMissed
    );
    fleet.clock.advance(due(&fleet, TTL * 4) - due(&fleet, TTL));
    assert_eq!(
        watcher.revoke_missed("n1", "en1", &mut || true),
        DeadOutcome::Revoked
    );
}

// docs/specs/zone-loss-takeover AC-2
#[test]
fn a_renewal_before_the_swap_still_wins() {
    let fleet = Fleet::new();
    let peer = fleet.node();
    peer.renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    fleet.clock.advance(due(&fleet, TTL) + 1);
    let outcome = watcher.revoke_missed("n1", "en1", &mut || {
        // The slot is taken between the read and the swap: the peer renews.
        peer.renew(&lease("n1")).unwrap();
        true
    });
    assert_eq!(outcome, DeadOutcome::Renewed);
    assert!(!fleet.lease("n1").unwrap().revoked);
}
