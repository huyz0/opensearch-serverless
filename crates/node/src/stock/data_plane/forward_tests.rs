//! The engines that wrap another leave it every call they do not answer
//! themselves: a restore for a copy with no snapshot, a close for a copy
//! of an open index, and the placement guard past an open.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, SourceRoots};
use oss_meta::SnapshotRestorer;

use super::super::committed::Committed;
use super::super::placement::Placement;
use super::super::placement::guard::{Guard, Guarded};
use super::closed::Closing;
use super::delta_head::tests::Heads;
use super::echo::{ALL, Echo, assert_forwards, state_and_copy};
use super::engine::Engine;
use super::report::Reporter;
use super::restore::{Restoring, Sources};
use super::support::Recorder;

#[test]
fn a_copy_restored_from_no_snapshot_is_the_wrapped_engine_s_in_every_call() {
    let echo = Arc::new(Echo::default());
    let bucket: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 3));
    let engine = Restoring::new(
        Arc::clone(&echo) as Arc<dyn Engine>,
        SnapshotRestorer::new(Arc::clone(&bucket), ""),
        Sources {
            roots: SourceRoots::parse(&std::env::temp_dir().display().to_string(), ""),
            s3: None,
        },
        (Arc::new(|_: &str| true), Arc::new(Heads::default())),
    );
    let (state, assigned) = state_and_copy();
    assert_forwards(&engine, &echo, (&state, &assigned), &ALL);
}

#[test]
fn a_copy_of_an_open_index_is_the_wrapped_engine_s_in_every_call_but_a_close() {
    let echo = Arc::new(Echo::default());
    let engine = Closing::new(
        Arc::clone(&echo) as Arc<dyn Engine>,
        Arc::new(|| None),
        Arc::new(|_: &str, _: u32| Ok(())),
    );
    let (state, assigned) = state_and_copy();
    let calls: Vec<&'static str> = ALL.into_iter().filter(|&c| c != "verify_close").collect();
    assert_forwards(&engine, &echo, (&state, &assigned), &calls);
}

#[test]
fn the_guarded_engine_leaves_every_call_but_an_open_to_its_engine() {
    let reporter: Arc<dyn Reporter> = Arc::new(Recorder::default());
    let guard = Guard::new(
        Placement::parse("hybrid", "").unwrap(),
        Arc::new(Committed::default()),
        reporter,
    );
    let echo = Arc::new(Echo::default());
    let engine = Guarded {
        guard,
        inner: Arc::clone(&echo) as Arc<dyn Engine>,
    };
    let (state, assigned) = state_and_copy();
    let calls: Vec<&'static str> = ALL
        .into_iter()
        .filter(|&c| c != "open" && c != "prepare")
        .collect();
    assert_forwards(&engine, &echo, (&state, &assigned), &calls);
}
