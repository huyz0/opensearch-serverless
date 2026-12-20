//! docs/specs/ebs-scrub AC-8: a pinned file found missing or short is
//! copied again, as a bad one is; and a run that is exactly one pinned
//! file is held good again after its repair.

// ARITH: test sizes and offsets are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use oss_blob::copy::local_key;
use oss_blob::{BlobStore, FsStore};

use super::super::extents_dir;
use super::super::scrub::{Counted, rig};
use super::{Repair, Step};
use crate::local_copy::Found;

/// Each pinned file of the rig is clean on the next walk.
fn clean(steps: &[Step], lens: [u64; 2]) -> bool {
    steps
        == [
            Step::Clean { bytes: lens[0] },
            Step::Clean { bytes: lens[1] },
            Step::Clean { bytes: 0 },
            Step::Ended,
        ]
}

#[test]
fn a_run_file_cut_inside_its_first_file_has_both_copied_again() {
    let r = rig();
    let bytes = r.local_bytes();
    // The run's file starts at the first pinned file: cut 10 bytes into
    // it, and the second is past the end.
    r.overwrite(&bytes[..10]);
    let step = r.walk(&Counted::default()).remove(0);
    assert!(
        matches!(step, Step::Bad { found: Found::Missing, file, .. } if file.0 == r.at),
        "{step:?}"
    );
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 2, "both files fetched: nothing to split");
    assert!(r.run_gone());
    assert!(r.held_alone(r.at, r.lens[0]) && r.held_alone(r.at + r.lens[0], r.lens[1]));
    assert!(clean(&r.walk(&Counted::default()), r.lens));
}

#[test]
fn a_run_let_go_with_its_file_before_the_repair_is_skipped_with_no_get() {
    let r = rig();
    FsStore::new(extents_dir(&r.dir))
        .unwrap()
        .delete(&local_key("pack/q", r.at, r.total()))
        .unwrap();
    let step = r.walk(&Counted::default()).remove(0);
    assert!(matches!(step, Step::Bad { .. }), "{step:?}");
    // Let go after the walk: released, then its file deleted.
    r.copies.extents.release("pack/q", r.at, r.total());
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Skipped);
    assert_eq!(r.gets(), gets);
    assert_eq!(r.copies.scrub_stats().unrepaired.load(Relaxed), 0);
}

#[test]
fn a_short_run_file_is_copied_again_and_the_next_walk_is_clean() {
    let r = rig();
    let bytes = r.local_bytes();
    r.overwrite(&bytes[..bytes.len() - 100]);
    let step = r.walk(&Counted::default()).remove(0);
    assert!(
        matches!(
            step,
            Step::Bad {
                found: Found::Missing,
                ..
            }
        ),
        "{step:?}"
    );
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 1, "only the short file fetched");
    assert!(r.run_gone());
    assert!(r.held_alone(r.at, r.lens[0]) && r.held_alone(r.at + r.lens[0], r.lens[1]));
    assert!(clean(&r.walk(&Counted::default()), r.lens));
}

#[test]
fn an_absent_run_file_has_every_pinned_file_copied_again() {
    let r = rig();
    FsStore::new(extents_dir(&r.dir))
        .unwrap()
        .delete(&local_key("pack/q", r.at, r.total()))
        .unwrap();
    let step = r.walk(&Counted::default()).remove(0);
    assert!(
        matches!(
            step,
            Step::Bad {
                found: Found::Missing,
                ..
            }
        ),
        "{step:?}"
    );
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 2, "both files fetched: nothing to split");
    assert!(r.run_gone());
    assert!(r.held_alone(r.at, r.lens[0]) && r.held_alone(r.at + r.lens[0], r.lens[1]));
    assert!(clean(&r.walk(&Counted::default()), r.lens));
    assert_eq!(r.confirm(), Ok(()));
}

#[test]
fn a_bad_run_that_is_one_pinned_file_is_held_good_after_its_repair() {
    let r = rig();
    // A first repair leaves each pinned file in a run of its own.
    let step = r.flip_second();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    let second = (r.at + r.lens[0], r.lens[1]);
    assert!(r.held_alone(second.0, second.1));
    // That run goes bad in turn.
    let store = FsStore::new(extents_dir(&r.dir)).unwrap();
    let key = local_key("pack/q", second.0, second.1);
    let mut bytes = super::super::read(&store, &key, 0, second.1);
    bytes[100] ^= 0x40;
    store
        .put(
            &key,
            &mut oss_blob::SliceSource::new(&bytes),
            &mut [0u8; 4096],
        )
        .unwrap();
    let step = r
        .walk(&Counted::default())
        .into_iter()
        .find(|s| matches!(s, Step::Bad { .. }))
        .expect("the flipped run is found");
    let repaired = r.copies.scrub_stats().repaired.load(Relaxed);
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.copies.scrub_stats().repaired.load(Relaxed), repaired + 1);
    assert_eq!(r.gets() - gets, 1, "the file fetched once");
    assert!(
        r.held_alone(second.0, second.1),
        "the repaired file is kept"
    );
    assert!(clean(&r.walk(&Counted::default()), r.lens));
    assert_eq!(r.confirm(), Ok(()));
}

// docs/specs/ebs-scrub AC-6: a confirmation of the same pins while the
// repair's copy of the bad file is in flight waits for it or copies, and
// never counts the run the repair removes.
#[test]
fn a_confirmation_racing_the_repair_counts_only_files_held_alone() {
    let r = rig();
    let step = r.flip_second();
    let hold = r.s3.hold_next(oss_blob::S3Op::GetRange, 1).remove(0);
    let gets = r.gets();
    std::thread::scope(|s| {
        let repair = s.spawn(|| {
            r.copies
                .scrub_repair(&step, Instant::now(), &mut [0u8; 4096])
        });
        assert!(hold.wait_arrived(std::time::Duration::from_secs(10)));
        // The good file is split out; the bad one's copy is held.
        assert!(r.held_alone(r.at, r.lens[0]));
        let confirm = s.spawn(|| r.confirm());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!confirm.is_finished(), "it waits on the file's claim");
        hold.release(oss_blob::emulator::hold::Release::Land);
        assert_eq!(repair.join().unwrap(), Repair::Repaired);
        assert_eq!(confirm.join().unwrap(), Ok(()));
    });
    assert_eq!(r.gets() - gets, 1, "the bad file fetched once");
    assert!(r.run_gone());
    assert!(r.held_alone(r.at, r.lens[0]) && r.held_alone(r.at + r.lens[0], r.lens[1]));
    assert!(clean(&r.walk(&Counted::default()), r.lens));
}

// docs/specs/ebs-scrub AC-7: the shard lets go while its repair copies:
// the split file, the run and the copied file all go, and nothing waits
// to be copied again.
#[test]
fn a_shard_let_go_during_its_repair_leaves_nothing_held() {
    let r = rig();
    let step = r.flip_second();
    let hold = r.s3.hold_next(oss_blob::S3Op::GetRange, 1).remove(0);
    let repair = std::thread::scope(|s| {
        let repair = s.spawn(|| {
            r.copies
                .scrub_repair(&step, Instant::now(), &mut [0u8; 4096])
        });
        assert!(hold.wait_arrived(std::time::Duration::from_secs(10)));
        assert!(r.held_alone(r.at, r.lens[0]), "the good file split out");
        r.copies.release_held("i/0");
        hold.release(oss_blob::emulator::hold::Release::Land);
        repair.join().unwrap()
    });
    assert_ne!(repair, Repair::Repaired, "{repair:?}");
    let store = FsStore::new(extents_dir(&r.dir)).unwrap();
    for (offset, len) in [
        (r.at, r.lens[0]),
        (r.at + r.lens[0], r.lens[1]),
        (r.at, r.total()),
    ] {
        assert!(!r.copies.extents.runs_of("pack/q").contains(&(offset, len)));
        assert!(
            store
                .head(&local_key("pack/q", offset, len))
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        r.copies.scrub_stats().unrepaired_now(),
        0,
        "nothing to copy again"
    );
}
