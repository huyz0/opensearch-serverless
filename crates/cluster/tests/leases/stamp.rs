//! docs/specs/lease-heartbeat AC-6, AC-7: the lifetime a node stamps on its
//! own lease, longer under the anchor and back to the lease time at once.

use crate::{Fleet, TTL, lease};

#[test]
fn a_lease_is_stamped_for_the_lease_time_unless_a_longer_one_is_set() {
    let fleet = Fleet::new();
    let node = fleet.node();
    assert_eq!(node.stamp_lifetime_millis(), TTL);
    let now = fleet.clock.now();
    node.renew(&lease("n1")).unwrap();
    assert_eq!(fleet.lease("n1").unwrap().expires_at_millis, now + TTL);
    node.set_stamp_lifetime(Some(5 * TTL));
    assert_eq!(node.stamp_lifetime_millis(), 5 * TTL);
    node.renew(&lease("n1")).unwrap();
    assert_eq!(fleet.lease("n1").unwrap().expires_at_millis, now + 5 * TTL);
}

#[test]
fn going_back_to_the_lease_time_asks_for_a_renewal_at_once_and_going_longer_does_not() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.set_stamp_lifetime(Some(5 * TTL));
    assert!(
        !node.take_renewal_request(),
        "longer waits for the next renewal"
    );
    node.set_stamp_lifetime(Some(5 * TTL));
    node.set_stamp_lifetime(None);
    assert_eq!(node.stamp_lifetime_millis(), TTL);
    assert!(
        node.take_renewal_request(),
        "a long stamp is cut back at the next tick"
    );
    node.set_stamp_lifetime(None);
    assert!(
        !node.take_renewal_request(),
        "nothing changed, nothing asked"
    );
}

#[test]
fn a_lifetime_shorter_than_the_lease_time_is_not_taken() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.set_stamp_lifetime(Some(TTL - 1));
    node.set_stamp_lifetime(Some(0));
    assert_eq!(node.stamp_lifetime_millis(), TTL);
}
