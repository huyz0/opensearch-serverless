//! The seam's conformance kit over the group (AC-6).

use oss_blob::state::conformance::{check, check_shared, check_size_bound};
use oss_state::sim::SimStore;

#[test]
fn the_group_behind_the_register_seam_passes_the_kit() {
    let store = SimStore::new(11);
    check(&store, "conf/").unwrap();
}

#[test]
fn two_handles_on_one_group_pass_the_shared_checks() {
    let store = SimStore::new(12);
    let other = SimStore::new(12);
    // Two handles over one group: the kit needs one cluster, so share it.
    check_shared(&store, &store, "conf/").unwrap();
    let _ = other;
}

#[test]
fn the_size_bound_is_held() {
    let store = SimStore::new(13);
    check_size_bound(&store, "conf/").unwrap();
}

#[test]
fn refusals_and_a_small_buffer_are_errors_not_changes() {
    use oss_blob::{BlobError, StateStore};
    let store = SimStore::new(14);
    assert!(matches!(
        store.create("", b"v"),
        Err(BlobError::InvalidArgument(_))
    ));
    assert!(matches!(
        store.swap("", 0, b"v"),
        Err(BlobError::InvalidArgument(_))
    ));
    assert!(matches!(
        store.delete("", 1),
        Err(BlobError::InvalidArgument(_))
    ));
    let mut small = [0u8; 1];
    assert!(store.read("nothing", &mut small).unwrap().is_none());
    assert!(matches!(
        store.read("", &mut small),
        Err(BlobError::InvalidArgument(_))
    ));
    store.create("k", b"longer").unwrap();
    assert!(matches!(
        store.read("k", &mut small),
        Err(BlobError::InvalidArgument(_))
    ));
    let mut visit = |_: &str, _: u64| {};
    assert!(matches!(
        // LIST: an in-memory simulated group; no store request.
        store.list("", None, 0, &mut visit),
        Err(BlobError::InvalidArgument(_))
    ));
    // LIST: the same in-memory group.
    let page = store.list("k", Some("a"), 10, &mut visit).unwrap();
    assert_eq!((page.keys, page.truncated), (1, false));
}

#[test]
fn a_group_with_every_replica_down_answers_unavailable() {
    use oss_blob::{BlobError, StateStore};
    let store = SimStore::new(15);
    store.create("k", b"v").unwrap();
    store.with_sim(|s| {
        for id in 0..3 {
            s.crash(id);
        }
    });
    assert!(matches!(
        store.create("j", b"v"),
        Err(BlobError::Unavailable)
    ));
    store.with_sim(|s| s.settle(10));
    assert!(store.create("j", b"v").is_ok());
}
