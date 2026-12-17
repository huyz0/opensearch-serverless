//! docs/specs/ebs-scrub AC-2 to AC-4 and AC-10: the scrub's repair of a
//! bad pinned file, copy first, then swap.

// ARITH: test sizes and offsets are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use oss_blob::copy::local_key;
use oss_blob::{BlobStore, FsStore, S3Op};
use oss_cluster::pins::Files;
use oss_transport::actions::copy_confirm::CopyFile;

use super::extents_dir;
use super::scrub::{Counted, KEY, Rig, rig, rig_with};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::{RETRY_FIRST, RETRY_MAX, Repair, Step};

mod missing;
mod peers;

impl Rig {
    /// Flips a byte in the second pinned file, and walks to it.
    fn flip_second(&self) -> Step {
        let mut bytes = self.local_bytes();
        let at = usize::try_from(self.lens[0]).unwrap() + 2_000;
        bytes[at] ^= 0x40;
        self.overwrite(&bytes);
        self.walk(&Counted::default()).remove(0)
    }

    fn held_alone(&self, offset: u64, len: u64) -> bool {
        self.copies
            .extents
            .runs_of(self.key)
            .contains(&(offset, len))
            && FsStore::new(extents_dir(&self.dir))
                .unwrap()
                .head(&local_key(self.key, offset, len))
                .unwrap()
                .is_some_and(|m| m.len == len)
    }

    fn run_gone(&self) -> bool {
        !self
            .copies
            .extents
            .runs_of(self.key)
            .contains(&(self.at, self.total()))
            && FsStore::new(extents_dir(&self.dir))
                .unwrap()
                .head(&local_key(self.key, self.at, self.total()))
                .unwrap()
                .is_none()
    }

    /// The holder's confirmation of the pinned set again.
    fn confirm(&self) -> Result<(), CopyFailure> {
        let files = [
            (self.at, self.lens[0]),
            (self.at + self.lens[0], self.lens[1]),
        ]
        .map(|(offset, len)| CopyFile {
            key: self.key.to_owned(),
            offset,
            len,
        });
        self.copies
            .copy(("i/0", Some("logs")), KEY, Files::Whole, &files)
    }

    fn gets(&self) -> u64 {
        self.s3.meter().count(S3Op::GetRange)
    }
}

// docs/specs/ebs-scrub AC-2 and AC-3
#[test]
fn a_bad_file_is_copied_alone_and_its_good_neighbour_split_out_with_no_get() {
    let r = rig();
    // A second shard pins the good file too.
    let good = [CopyFile {
        key: "pack/q".to_owned(),
        offset: r.at,
        len: r.lens[0],
    }];
    assert_eq!(
        r.copies
            .copy(("k/0", Some("other")), KEY, Files::Whole, &good),
        Ok(())
    );
    let step = r.flip_second();
    assert!(matches!(step, Step::Bad { .. }), "{step:?}");
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 1, "only the bad file fetched");
    assert!(r.held_alone(r.at, r.lens[0]), "the good file split out");
    assert!(
        r.held_alone(r.at + r.lens[0], r.lens[1]),
        "the bad one copied"
    );
    assert!(r.run_gone(), "the old run released and deleted");
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (stats.split.load(Relaxed), stats.repaired.load(Relaxed)),
        (1, 1)
    );
    // The pins are unchanged: confirmations count the node, no GET.
    let gets = r.gets();
    assert_eq!(r.confirm(), Ok(()));
    assert_eq!(
        r.copies
            .copy(("k/0", Some("other")), KEY, Files::Whole, &good),
        Ok(())
    );
    assert_eq!(r.gets(), gets);
    // The next walk finds both good, each its own run.
    let steps = r.walk(&Counted::default());
    assert_eq!(
        steps,
        [
            Step::Clean { bytes: r.lens[0] },
            Step::Clean { bytes: r.lens[1] },
            Step::Clean { bytes: 0 },
            Step::Ended
        ]
    );
}

// docs/specs/ebs-scrub AC-4
#[test]
fn a_failed_repair_still_removes_the_bad_run_and_retries_on_a_backoff() {
    let r = rig();
    let step = r.flip_second();
    r.s3.fail_next(S3Op::GetRange, 1_000);
    let start = Instant::now();
    let mut buf = [0u8; 4096];
    assert_eq!(
        r.copies.scrub_repair(&step, start, &mut buf),
        Repair::Unrepaired
    );
    assert!(r.run_gone(), "bad bytes no longer served");
    assert!(r.held_alone(r.at, r.lens[0]), "the good file kept");
    let bad = (r.at + r.lens[0], r.lens[1]);
    assert!(
        r.copies.extents.covering("pack/q", bad.0, bad.1).is_none(),
        "missing"
    );
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (stats.unrepaired.load(Relaxed), stats.unrepaired_now()),
        (1, 1)
    );
    assert!(
        r.copies.held_shards().iter().any(|(s, _)| s == "i/0"),
        "still named held"
    );
    // A confirmation cannot count it while it is missing.
    assert!(r.confirm().is_err());
    // Not due yet: no try.
    let gets = r.gets();
    assert_eq!(r.copies.scrub_retry(start, &mut buf), 0);
    assert_eq!(r.gets(), gets, "not tried before the backoff");
    // Due, still failing: the wait doubles.
    assert_eq!(r.copies.scrub_retry(start + RETRY_FIRST, &mut buf), 0);
    let gets = r.gets();
    assert_eq!(r.copies.scrub_retry(start + RETRY_FIRST * 2, &mut buf), 0);
    assert_eq!(r.gets(), gets, "the second wait is twice the first");
    // A long outage: the wait stops growing at its cap.
    let mut at = start + RETRY_FIRST * 3;
    for _ in 0..12 {
        r.copies.scrub_retry(at, &mut buf);
        at += RETRY_MAX;
    }
    let gets = r.gets();
    assert_eq!(r.copies.scrub_retry(at, &mut buf), 0);
    assert_eq!(r.gets(), gets + 1, "tried once a capped wait");
    r.s3.fail_next(S3Op::GetRange, 0);
    assert_eq!(r.copies.scrub_retry(at + RETRY_MAX, &mut buf), 1);
    assert!(r.held_alone(bad.0, bad.1));
    assert_eq!(r.copies.scrub_stats().unrepaired_now(), 0);
}

// docs/specs/ebs-scrub AC-10
#[test]
fn a_split_the_bound_refuses_falls_back_to_copying_every_pinned_file() {
    // Room for the run and the reader's file, not for a split file too.
    let probe = rig();
    let bound = probe.copies.extents.bytes() + 1;
    drop(probe);
    let r = rig_with(bound);
    let step = r.flip_second();
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 2, "both files from the object store");
    assert_eq!(r.copies.scrub_stats().split.load(Relaxed), 0);
    assert!(r.run_gone());
    assert!(r.held_alone(r.at, r.lens[0]));
    assert!(r.held_alone(r.at + r.lens[0], r.lens[1]));
}

// docs/specs/ebs-scrub AC-6: a bad file read good again under the run's
// claim was a racing write, and nothing is done.
#[test]
fn a_file_good_again_under_the_claim_is_a_race_and_nothing_moves() {
    let r = rig();
    let good = r.local_bytes();
    let step = r.flip_second();
    r.overwrite(&good);
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Raced);
    assert_eq!(r.gets(), gets);
    assert!(!r.run_gone());
    assert_eq!(r.copies.scrub_stats().split.load(Relaxed), 0);
}

// docs/specs/ebs-scrub AC-6: the swap refuses while a good pinned file of
// the run is not held under its own key, so no good file is lost.
#[test]
fn the_swap_waits_for_every_good_file_to_be_held_alone() {
    let r = rig();
    let run = ("pack/q".to_owned(), r.at, r.total());
    let bad = [(r.at + r.lens[0], r.lens[1])];
    assert!(
        !r.copies.swap_out(&run, Some(&bad)),
        "the good file is not split"
    );
    assert!(!r.run_gone());
    assert!(r.copies.swap_out(&run, None), "the fallback removes it");
    assert!(r.run_gone());
}

// docs/specs/ebs-scrub AC-3: a second bad file found while splitting is
// copied alone too; a split file left behind with another length is
// replaced, not trusted.
#[test]
fn a_second_bad_file_is_copied_alone_and_a_stale_split_file_replaced() {
    let r = rig();
    let mut bytes = r.local_bytes();
    bytes[10] ^= 0x40;
    let at = usize::try_from(r.lens[0]).unwrap() + 2_000;
    bytes[at] ^= 0x40;
    r.overwrite(&bytes);
    let step = r.walk(&Counted::default()).remove(0);
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 2, "both bad files fetched");
    assert!(r.run_gone());
    assert!(r.held_alone(r.at, r.lens[0]));
    assert!(r.held_alone(r.at + r.lens[0], r.lens[1]));

    let r = rig();
    FsStore::new(extents_dir(&r.dir))
        .unwrap()
        .put(
            &local_key("pack/q", r.at, r.lens[0]),
            &mut oss_blob::SliceSource::new(b"short"),
            &mut [0u8; 64],
        )
        .unwrap();
    let step = r.flip_second();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert!(r.run_gone() && r.held_alone(r.at, r.lens[0]));
}
