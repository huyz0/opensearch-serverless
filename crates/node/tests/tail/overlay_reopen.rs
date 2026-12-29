//! docs/specs/node-overlay-builder: an engine opened on a newer commit than
//! the records it was pushed.

#![cfg(feature = "reader")]

#[path = "../overlay_rig/mod.rs"]
mod overlay_rig;

use std::sync::Arc;

use oss_node::overlay_builder::OverlayBuilder;
use oss_node::tail_held::TailHeld;
use oss_reader::overlay::OverlaySource;
use oss_transport::actions::tail::NEW;
use overlay_rig::{budget, commit, index, stage};

// A reader that reopens on a commit holding every record it was pushed holds
// nothing above it: the commit alone is the whole tail, which is not a record
// left out. Marking it skipped would have every search only ask how far the
// writer's writes went, and refuse until the reader opened a newer commit.
#[test]
fn a_commit_that_holds_every_pushed_record_leaves_nothing_skipped() {
    let held = Arc::new(TailHeld::new());
    let builder = OverlayBuilder::new(Arc::clone(&held), budget(16 << 20));
    let older = commit(&["a", "b", "c"]);
    assert!(builder.ready("u1", 0, &stage(1), &older, 1_000).is_none());
    assert!(builder.settle(), "a build never finished");
    let pushed = [index("d", 3, 3), index("e", 4, 4)];
    assert!(held.take("u1", 0, &pushed, 1_000).is_some(), "tracked");
    let newer = commit(&["a", "b", "c", "d", "e"]);
    assert!(builder.ready("u1", 0, &stage(2), &newer, 1_000).is_none());
    assert!(builder.settle(), "a build never finished");
    let _ = builder.apply_pending("u1", 0, &stage(2), &newer, &|_| false);
    assert_eq!(held.subscription_to_ask("u1", 0, "w1"), NEW);
}
