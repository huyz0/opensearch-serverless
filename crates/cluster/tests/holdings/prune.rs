//! docs/specs/ebs-node-gc AC-9: a running process takes the lines of
//! shards it no longer holds off its record, and a confirmation that adds
//! a line while the prune decides keeps it.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use super::counted::Counted;
use super::{claim, read, sorted};

// docs/specs/ebs-node-gc AC-9
#[test]
fn a_prune_removes_the_lines_of_shards_no_longer_held_and_writes_nothing_else() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    holdings.apply(&["a/0 logs", "b/0", "c/0"], &[]).unwrap();
    let held: BTreeSet<&str> = ["a/0", "c/0"].into();
    let swaps = state.calls().1;
    assert_eq!(holdings.prune(&|s| held.contains(s)).unwrap(), 1);
    assert_eq!(
        state.calls().1 - swaps,
        1,
        "one write: the chunk that changed"
    );
    assert_eq!(read(&state), sorted(&["a/0", "c/0"]));
    // Nothing left to remove: no write.
    let swaps = state.calls().1;
    assert_eq!(holdings.prune(&|s| held.contains(s)).unwrap(), 0);
    assert_eq!(state.calls().1, swaps);
}

// docs/specs/ebs-node-gc AC-9
#[test]
fn a_confirmation_added_while_the_prune_decides_keeps_its_line() {
    let state = Counted::new();
    let holdings = Arc::new(claim(&state, "e1"));
    holdings.add("x/0 logs").unwrap();
    // The prune finds `x/0` unpinned; while it decides, a confirmation
    // pins it and adds its line, which is already in the chunk.
    let pinned = Arc::new(AtomicBool::new(false));
    let started = Arc::new(Barrier::new(2));
    let confirm = {
        let (holdings, pinned, started) = (holdings.clone(), pinned.clone(), started.clone());
        std::thread::spawn(move || {
            started.wait();
            pinned.store(true, Ordering::SeqCst);
            holdings.add("x/0 logs").unwrap();
        })
    };
    let asked = Mutex::new(0);
    let removed = holdings
        .prune(&|_| {
            let seen = pinned.load(Ordering::SeqCst);
            *asked.lock().unwrap() += 1;
            started.wait();
            // Let the confirmation reach its add before the write.
            std::thread::sleep(Duration::from_millis(100));
            seen
        })
        .unwrap();
    confirm.join().unwrap();
    assert_eq!((removed, *asked.lock().unwrap()), (1, 1));
    assert_eq!(
        read(&state),
        ["x/0"],
        "the add after the prune wrote it again"
    );
}
