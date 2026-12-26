//! Tests of which copies a stock member's engine refuses to open, by name.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_stock_cluster_state::SettingValue;

use super::super::super::super::catalog::marker::Storage;
use super::super::super::engine::Engine;
use super::super::super::support::{INDEX, test_state};
use super::{copy, hybrid, member};

#[test]
fn a_copy_of_an_index_the_state_does_not_mark_fails_by_name() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let plain = test_state(20, "rust-1", &[]);
    let one = member(&store, "member-1");
    let refused = one.writers.open(&plain, &copy(&plain, true)).unwrap_err();
    assert!(refused.contains("not a hybrid or ebs index"), "{refused}");
}

#[test]
fn an_ebs_copy_with_rust_nodes_in_fewer_than_three_zones_fails_saying_so() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut state = hybrid();
    let mut index = state.metadata.indices.remove(INDEX).unwrap();
    index.settings.0.remove(Storage::Hybrid.marker());
    index.settings.0.insert(
        Storage::Ebs.marker().to_owned(),
        SettingValue::String("true".into()),
    );
    state.metadata.indices.insert(INDEX.to_owned(), index);
    let one = member(&store, "member-1");
    let requests = store.meter().total();
    let refused = one.writers.open(&state, &copy(&state, true)).unwrap_err();
    assert!(refused.contains("at least 3 zones"), "{refused}");
    for refused in [
        one.writers.open(&state, &copy(&state, false)),
        one.writers.promote(&state, &copy(&state, true)),
    ] {
        assert!(refused.unwrap_err().contains("at least 3 zones"));
    }
    assert_eq!(
        store.meter().total(),
        requests,
        "refused before any request"
    );
}
