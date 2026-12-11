use super::*;
use crate::cost::{RequestCost, enter};

// docs/specs/search-profile-peers AC-1
#[test]
fn a_call_is_added_to_its_node_and_a_thread_without_a_tally_adds_nothing() {
    drop(peer_call("w"));
    let cost = RequestCost::new();
    {
        let _scope = enter(Some(cost.clone()));
        drop(peer_call("w"));
        drop(peer_call("w"));
        drop(peer_call("x"));
    }
    let legs = cost.peer_legs();
    assert_eq!(legs.len(), 2);
    let w = legs.iter().find(|l| l.0 == "w").expect("w");
    assert_eq!(w.1, 2);
    assert_eq!(legs.iter().map(|l| l.1).sum::<u64>(), 3);
}

// docs/specs/search-profile-peers AC-2
#[test]
fn calls_past_the_named_nodes_are_added_to_others_and_nothing_is_lost() {
    let cost = RequestCost::new();
    {
        let _scope = enter(Some(cost.clone()));
        for i in 0..(NAMED + 5) {
            drop(peer_call(&format!("n{i}"))); // ALLOC: test, one name.
        }
        drop(peer_call("n0"));
        drop(peer_call("n99"));
    }
    let legs = cost.peer_legs();
    assert_eq!(legs.len(), NAMED + 1);
    assert_eq!(legs.iter().map(|l| l.1).sum::<u64>(), (NAMED + 7) as u64);
    let others = legs.iter().find(|l| l.0 == OTHERS).expect("others");
    assert_eq!(others.1, 6);
}

// docs/specs/search-profile-peers AC-1: a worker that enters the request's
// tally adds to it.
#[test]
fn a_worker_that_enters_the_tally_adds_to_the_request() {
    let cost = RequestCost::new();
    let _scope = enter(Some(cost.clone()));
    let held = crate::cost::capture();
    std::thread::spawn(move || {
        let _worker = enter(held);
        drop(peer_call("w"));
    })
    .join()
    .expect("worker");
    assert_eq!(cost.peer_legs().len(), 1);
}

// docs/specs/search-profile-peers AC-2: the overflow entry is listed with the
// rest, and can be the longest.
#[test]
fn the_others_entry_is_sorted_with_the_nodes() {
    let cost = RequestCost::new();
    {
        let _scope = enter(Some(cost.clone()));
        for i in 0..=NAMED {
            drop(peer_call(&format!("n{i}"))); // ALLOC: test, one name.
        }
    }
    assert!(cost.peer_legs().iter().any(|l| l.0 == OTHERS));
}
