//! A shard whose overlay the build cannot take: a record left out, and a
//! pool with no room for the overlay unless a search makes it.

use oss_transport::actions::tail::{FetchResponse, NEW};

use oss_reader::overlay::OverlaySource;

use super::{fixture, index, stage};

#[test]
fn a_record_that_cannot_be_applied_marks_the_shard_skipped_so_it_holds_no_grant() {
    let fx = fixture(1_000);
    fx.push(&[index("d", 8, 100)]);
    let answer = FetchResponse {
        records: Vec::new(),
        subscription: 3,
        complete: true,
        claimed_through: 100,
    };
    fx.held.answered("u1", 0, "w", NEW, 1_000, &answer);
    assert!(fx.held.granted("u1", 0, "w", 1_000));
    // The pool has no room for the overlay, and none is made: the record is
    // left out, and the refusal is answered.
    let asked = std::cell::Cell::new(0);
    let refused = fx
        .builder
        .apply_pending("u1", 0, &stage(1), &fx.commit, &|e| {
            assert_eq!(e.pool, oss_mem::Pool::OpenIndexes);
            asked.set(asked.get() + 1);
            false
        });
    assert!(refused.is_err(), "the pool's refusal is answered");
    assert_eq!(asked.get(), 1, "room is asked for once");
    assert_eq!(fx.builder.builds(), 0);
    assert!(!fx.held.granted("u1", 0, "w", 1_000), "no grant without it");
}

#[test]
fn a_search_that_makes_room_gets_the_overlay_built_and_keeps_its_grant() {
    let fx = fixture(16 << 20);
    // Another index holds all but a few bytes of the pool.
    let blocker = std::cell::RefCell::new(Some(
        fx.budget
            .try_reserve(oss_mem::Pool::OpenIndexes, (16 << 20) - 1_000)
            .expect("fits"),
    ));
    fx.push(&[index("d", 8, 100)]);
    let answer = FetchResponse {
        records: Vec::new(),
        subscription: 3,
        complete: true,
        claimed_through: 100,
    };
    fx.held.answered("u1", 0, "w", NEW, 1_000, &answer);
    // Closing that index (as a search's open would) makes the room.
    let made = fx
        .builder
        .apply_pending("u1", 0, &stage(1), &fx.commit, &|_| {
            blocker.borrow_mut().take().is_some()
        });
    assert!(made.is_ok(), "the overlay fit once room was made");
    assert_eq!(fx.builder.builds(), 1);
    assert!(fx.held.granted("u1", 0, "w", 1_000), "the grant is kept");
    assert_eq!(fx.ready().expect("covers").overlay().ids(), ["d"]);
}
