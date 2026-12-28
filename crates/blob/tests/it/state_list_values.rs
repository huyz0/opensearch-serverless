//! The state store's listing with values (docs/specs/metadata-on-state
//! AC-33): an object store does not serve it and makes no request for it,
//! so a caller reads register by register there; a metered store passes it
//! on and counts it as one call of its own kind.

use std::sync::Arc;

use oss_blob::state::{MeteredState, StateCounts, StateOp};
use oss_blob::{BlobState, BlobStore, Emulator, MemState, StateStore};

#[test]
fn an_object_store_does_not_serve_a_listing_with_values_and_asks_nothing() {
    let store = Arc::new(Emulator::new(1 << 20, 1));
    store.create_register("p/a", b"1").unwrap();
    let state = BlobState::new(store.clone());
    let before = store.meter().total();
    let mut seen = 0;
    // LIST: the call under test; it must not reach the store.
    let page = state
        .list_values("p/", None, 1 << 20, &mut |_, _, _| seen += 1)
        .unwrap();
    assert_eq!((page, seen), (None, 0));
    assert_eq!(store.meter().total(), before);
}

#[test]
fn a_metered_store_counts_a_listing_with_values_once() {
    let inner = Arc::new(MemState::new(1 << 20));
    inner.create("p/a", b"1").unwrap();
    inner.create("p/b", b"2").unwrap();
    let counts = Arc::new(StateCounts::new("memory"));
    let metered = MeteredState::new(inner, Arc::clone(&counts));
    let mut seen = Vec::new();
    // LIST: one page of two test registers.
    let page = metered
        .list_values("p/", None, 1 << 20, &mut |k, _, v| {
            seen.push((k.to_owned(), v.to_vec()))
        })
        .unwrap()
        .expect("served");
    assert_eq!(page.keys, 2);
    assert_eq!(
        seen,
        [
            ("p/a".to_owned(), b"1".to_vec()),
            ("p/b".to_owned(), b"2".to_vec())
        ]
    );
    assert_eq!(counts.count(StateOp::ListValues), 1);
    assert_eq!(counts.total(), 1);
}
