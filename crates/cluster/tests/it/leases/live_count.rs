//! Dangling inventory and cached fleet-count fixtures.

use super::{Fleet, TTL, lease};

#[test]
fn live_count_uses_cached_leases_and_counts_the_local_lease_once() {
    let fleet = Fleet::new();
    let peer = fleet.node();
    peer.renew(&lease("peer")).unwrap();
    let local = fleet.node();
    local.refresh().unwrap();
    let read = || {
        let before = fleet.total();
        let count = local.live_count_at(fleet.clock.now());
        assert_eq!(fleet.total(), before);
        count
    };
    assert_eq!(read(), 1);
    local.renew(&lease("local")).unwrap();
    assert_eq!(read(), 2);
    local.refresh().unwrap();
    assert_eq!(read(), 2);
    fleet.clock.advance(TTL);
    assert_eq!(read(), 0);
    local.renew(&lease("local")).unwrap();
    assert_eq!(read(), 1);
}
