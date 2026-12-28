//! A refresh whose read of a member fails keeps the copy it holds while
//! that copy is live (docs/specs/zone-loss-takeover Z30): a store that does
//! not answer is no proof that a node left.

use crate::leases::{Fleet, Racing, TTL, lease};

fn ids(node: &oss_cluster::Membership) -> Vec<String> {
    let mut ids: Vec<String> = node.current().iter().map(|l| l.node_id.clone()).collect();
    ids.sort();
    ids
}

#[test]
fn a_failed_read_of_a_run_down_copy_keeps_it_until_it_expires() {
    let f = Fleet::new();
    let racing = Racing::new(f.store.clone());
    let watcher = f.node_on(racing.clone());
    for id in ["n0", "n2"] {
        f.node().renew(&lease(id)).unwrap();
    }
    watcher.renew(&lease("n1")).unwrap();
    watcher.refresh().unwrap();
    assert_eq!(ids(&watcher), ["n0", "n1", "n2"]);
    // Past half a lifetime, the copies of n0 and n2 run down and are read
    // again; the store fails those reads.
    f.clock.advance(TTL / 2 + 1_000);
    watcher.renew(&lease("n1")).unwrap();
    *racing.failing.lock().unwrap() = vec!["lease-n0".to_owned(), "lease-n2".to_owned()];
    watcher.refresh().unwrap();
    assert_eq!(
        ids(&watcher),
        ["n0", "n1", "n2"],
        "live copies stay while their reads fail"
    );
    // Past their expiry, a failed read no longer keeps them.
    f.clock.advance(TTL / 2);
    watcher.renew(&lease("n1")).unwrap();
    watcher.refresh().unwrap();
    assert_eq!(ids(&watcher), ["n1"], "an expired copy is not kept");
    // Read again once the store answers: their leases ran out meanwhile.
    racing.failing.lock().unwrap().clear();
    watcher.refresh().unwrap();
    assert_eq!(ids(&watcher), ["n1"]);
}
