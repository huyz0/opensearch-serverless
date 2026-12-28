//! A joiner that has read nothing takes its first view from a peer or seed
//! (docs/specs/membership-seeds AC-1).

use std::sync::Mutex;

use oss_cluster::lease::Origin;

use crate::leases::peer_view::{Fixed, MAX_AGE, cfg, fleet_of};
use crate::leases::{Fleet, lease};

#[test]
fn a_joiner_that_never_read_the_fleet_takes_a_seeds_view_then_writes_the_digest_from_the_store() {
    let f = Fleet::new();
    let (_, nodes) = fleet_of(3, &f);
    let view = nodes[1].export_view().unwrap();
    // The lowest id: once it knows the fleet it is the digest writer, but
    // a node that has read nothing cannot know that yet.
    let joiner = f.node_with(cfg(1024));
    joiner.renew(&lease("a0000")).unwrap();
    let before = f.total();
    let (refreshed, origin) = joiner
        .refresh_from_peer(&Fixed(Mutex::new(Some(view.clone()))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Peer);
    assert_eq!(f.total(), before, "no request");
    assert_eq!(refreshed.live.len(), 4, "the seed's three and itself");
    let (_, origin) = joiner
        .refresh_from_peer(&Fixed(Mutex::new(Some(view))), MAX_AGE, MAX_AGE)
        .unwrap();
    assert_eq!(origin, Origin::Store, "now it knows it writes the digest");
}
