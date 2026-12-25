use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::Held;

#[test]
fn bodies_are_held_up_to_their_bound_and_released_when_fed() {
    let queued = Arc::new(AtomicUsize::new(0));
    let first = Held::take(&queued, 60, 100).expect("room");
    assert!(Held::take(&queued, 41, 100).is_none(), "past the bound");
    assert_eq!(
        queued.load(Ordering::Acquire),
        60,
        "a refusal holds nothing"
    );
    let second = Held::take(&queued, 40, 100).expect("up to the bound");
    drop(first);
    assert_eq!(queued.load(Ordering::Acquire), 40);
    drop(second);
    assert_eq!(queued.load(Ordering::Acquire), 0);
}
