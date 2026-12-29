//! The refresh schedule of ip2geo datasources: found with no LIST, and one
//! winner of each slot across nodes.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test sizes are small and fixed.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_node::ip2geo::Schedule;

const DAY: u64 = 86_400_000;

fn store() -> (Arc<Emulator>, Arc<dyn BlobStore>) {
    let emulator = Arc::new(Emulator::new(64 << 20, 1));
    let store: Arc<dyn BlobStore> = emulator.clone();
    (emulator, store)
}

// docs/specs/geospatial slice 10
#[test]
fn registered_names_are_found_without_a_list() {
    let (emulator, store) = store();
    let schedule = Schedule::new(&store, "b/").expect("schedule");
    assert!(schedule.names().expect("names").is_empty());
    for name in ["geo", "other", "third"] {
        schedule.register(name).expect("register");
    }
    let mut names = schedule.names().expect("names");
    names.sort();
    assert_eq!(names, ["geo", "other", "third"]);
    assert_eq!(emulator.meter().count(S3Op::List), 0);
    schedule.unregister("other").expect("unregister");
    assert_eq!(schedule.names().expect("names").len(), 2);
}

// docs/specs/geospatial slice 10
#[test]
fn one_node_wins_each_slot_and_a_node_that_saw_it_asks_no_more() {
    let (emulator, store) = store();
    let a = Schedule::new(&store, "b/").expect("a");
    let b = Schedule::new(&store, "b/").expect("b");
    a.register("geo").expect("register");
    let day = 5 * DAY + 123;
    assert!(
        a.due("geo", 3, day).expect("a"),
        "the first claim of a slot wins"
    );
    assert!(
        !b.due("geo", 3, day + 1_000).expect("b"),
        "the second does not"
    );
    let reads = emulator.meter().count(S3Op::Get);
    assert!(!a.due("geo", 3, day + 2_000).expect("a again"));
    assert_eq!(
        emulator.meter().count(S3Op::Get),
        reads,
        "a slot already seen costs nothing"
    );
    // The next slot of a 3-day interval is won again, by whichever asks first.
    assert!(b.due("geo", 3, day + 3 * DAY).expect("b next"));
    assert!(!a.due("geo", 3, day + 3 * DAY).expect("a next"));
}

// docs/specs/geospatial slice 10
#[test]
fn each_name_has_its_own_slot() {
    let (_, store) = store();
    let a = Schedule::new(&store, "b/").expect("a");
    assert!(a.due("one", 1, 10 * DAY).expect("one"));
    assert!(a.due("two", 1, 10 * DAY).expect("two"));
}
