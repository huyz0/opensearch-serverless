//! A copy that fails while open is let go and recorded once.

use oss_testkit::TempDir;

use super::super::super::data_plane::Engine;
use super::super::shards::lock;
use super::super::tests::{assigned, shards, state};

#[test]
fn a_lost_copy_is_let_go_and_taken_once() {
    let root = TempDir::new("stock-lost");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    assert!(engine.lost().is_empty());
    let slot = engine.slot(&copy.shard).unwrap();
    engine.lose((&copy.shard, &slot), lock(&slot), "the disk failed");
    assert!(engine.slot(&copy.shard).is_none(), "forgotten");
    assert!(!lock(&slot).is_open(), "shut");
    // The same copy lost twice before the data plane looks is one report.
    engine.lose((&copy.shard, &slot), lock(&slot), "the disk failed");
    let lost = engine.lost();
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].shard, copy.shard);
    assert_eq!(lost[0].allocation_id, "a0");
    assert_eq!(lost[0].reason, "the disk failed");
    assert!(engine.lost().is_empty(), "taken");
}

#[test]
fn losing_a_stale_slot_keeps_the_copy_opened_since() {
    let root = TempDir::new("stock-lost-stale");
    let engine = shards(&root);
    let copy = assigned(true, "new shard recovery", "a0");
    engine.open(&state(), &copy).unwrap();
    let old = engine.slot(&copy.shard).unwrap();
    engine.close(&copy.shard);
    engine.open(&state(), &copy).unwrap();
    let now = engine.slot(&copy.shard).unwrap();
    engine.lose((&copy.shard, &old), lock(&old), "the disk failed");
    let kept = engine.slot(&copy.shard).unwrap();
    assert!(std::sync::Arc::ptr_eq(&kept, &now), "the newer copy stays");
    assert!(lock(&now).is_open());
}
