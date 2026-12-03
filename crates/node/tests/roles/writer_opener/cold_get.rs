//! docs/specs/node-doc-read-routes: a get of a shard this node has no slot
//! for opens it here, or asks the live node that holds it, and the next get
//! makes no object-store request.

use super::*;

// AC-9
#[test]
fn a_get_of_an_unheld_shard_opens_it_once_and_the_next_get_reads_nothing() {
    let r = rig(true);
    create(&r, "logs", "u1");
    let index = info("logs", "u1");
    let before = r.store.meter().total();
    assert_eq!(r.role.get(&index, 0, "1", true), Ok(None));
    assert!(r.role.held("u1", 0), "opened here");
    assert!(r.store.meter().total() > before, "the open's requests");
    let opened = r.store.meter().total();
    assert_eq!(r.role.get(&index, 0, "1", true), Ok(None));
    assert_eq!(r.store.meter().total(), opened, "no request");
    assert_eq!(r.calls.load(Ordering::SeqCst), 1, "one open");
    assert!(r.forwards.gets.lock().expect("lock").is_empty());
}

// AC-9
#[test]
fn a_get_of_a_shard_a_live_node_holds_asks_it_and_the_next_get_reads_nothing() {
    let r = rig(true);
    create(&r, "logs", "u1");
    held_by_node_2(&r);
    let index = info("logs", "u1");
    assert_eq!(r.role.get(&index, 0, "1", true), Ok(None));
    assert_eq!(*r.forwards.gets.lock().expect("lock"), ["node-2"]);
    let head = r.heads.read("logs", 0).expect("read").expect("head");
    assert_eq!(head.owner_node_id.as_deref(), Some("node-2"), "not taken");
    assert!(!r.role.held("u1", 0));
    // The holder is remembered: the next get goes there without a request.
    let learned = r.store.meter().total();
    assert_eq!(r.role.get(&index, 0, "2", true), Ok(None));
    assert_eq!(r.store.meter().total(), learned, "no request");
    assert_eq!(*r.forwards.gets.lock().expect("lock"), ["node-2", "node-2"]);
}
