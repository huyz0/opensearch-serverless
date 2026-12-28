//! docs/specs/lease-heartbeat AC-6, AC-7: the lifetime a node stamps on its
//! own lease, longer under the anchor and back to the lease time at once.

use crate::leases::{Fleet, TTL, lease};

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

#[test]
fn the_stamped_lifetime_is_the_one_the_last_renewal_wrote_not_the_one_set_since() {
    let fleet = Fleet::new();
    let node = fleet.node();
    assert_eq!(
        node.stamped_lifetime_millis(),
        TTL,
        "before a first renewal"
    );
    node.renew(&lease("n1")).unwrap();
    node.set_stamp_lifetime(Some(5 * TTL));
    assert_eq!(
        node.stamped_lifetime_millis(),
        TTL,
        "set but not yet written"
    );
    node.renew(&lease("n1")).unwrap();
    assert_eq!(node.stamped_lifetime_millis(), 5 * TTL);
}

#[test]
fn a_longer_value_is_taken_only_above_the_lease_time_and_a_change_between_longer_values_asks_nothing()
 {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.set_stamp_lifetime(Some(TTL));
    assert_eq!(node.stamp_lifetime_millis(), TTL);
    node.set_stamp_lifetime(Some(TTL + 1));
    assert_eq!(
        node.stamp_lifetime_millis(),
        TTL + 1,
        "one past the lease time is longer"
    );
    node.set_stamp_lifetime(Some(5 * TTL));
    node.set_stamp_lifetime(Some(6 * TTL));
    assert!(
        !node.take_renewal_request(),
        "longer to longer asks nothing"
    );
    node.set_stamp_lifetime(Some(5 * TTL));
    assert!(
        node.take_renewal_request(),
        "longer to less long is cut back"
    );
}

#[test]
fn a_rollback_that_lands_while_a_long_renewal_runs_is_not_lost() {
    let fleet = Fleet::new();
    let racing = crate::leases::Racing::new(fleet.store.clone());
    let node = std::sync::Arc::new(fleet.node_on(racing.clone()));
    node.renew(&lease("n1")).unwrap();
    node.set_stamp_lifetime(Some(5 * TTL));
    let rolling = std::sync::Arc::clone(&node);
    // The lifetime is read first; the store call that follows is when the rollback lands.
    racing.set(move |_| rolling.set_stamp_lifetime(None));
    node.renew(&lease("n1")).unwrap();
    assert_eq!(
        node.stamped_lifetime_millis(),
        5 * TTL,
        "this write kept the long stamp"
    );
    assert!(
        node.take_renewal_request(),
        "so the rollback's request stands"
    );
}

#[test]
fn a_node_that_advertises_the_handler_puts_the_role_on_its_lease_once_and_takes_it_off_again() {
    use oss_cluster::lease::heartbeat::HEARTBEAT_ROLE;
    let fleet = Fleet::new();
    let node = fleet.node();
    let mut mine = lease("n1");
    mine.set_roles(vec!["search".to_owned()]);
    node.renew(&mine).unwrap();
    assert_eq!(
        fleet.lease("n1").unwrap().roles(),
        ["search"],
        "not by default"
    );
    assert!(!node.take_renewal_request());
    node.set_heartbeat_advertised(true);
    assert!(
        node.take_renewal_request(),
        "peers should see it at the next tick"
    );
    node.renew(&mine).unwrap();
    node.renew(&mine).unwrap();
    assert_eq!(
        fleet.lease("n1").unwrap().roles(),
        [HEARTBEAT_ROLE, "search"],
        "other roles kept, the handler added once"
    );
    node.set_heartbeat_advertised(true);
    assert!(
        !node.take_renewal_request(),
        "nothing changed, nothing asked"
    );
    node.set_heartbeat_advertised(false);
    assert!(node.take_renewal_request());
    node.renew(&mine).unwrap();
    assert_eq!(fleet.lease("n1").unwrap().roles(), ["search"]);
}
