//! docs/specs/ebs-scrub: the scrub's walk over a holder's pinned files.

// ARITH: test sizes and offsets are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

use oss_blob::copy::{Pace, local_key, lucene_file};
use oss_blob::{BlobStore, Emulator, FsStore, S3Op, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{WAIT, extents_dir, start_checked};
use crate::copy_confirm::CopyFiles;
use crate::local_copy::scrub::check_file;
use crate::local_copy::{Cursor, Found, LocalCopies, Step};

pub(super) const KEY: CommitKey = CommitKey {
    term: 1,
    generation: 5,
};

/// Charges counted, and a hook run at the first charge.
#[derive(Default)]
pub(super) struct Counted {
    pub(super) charged: Mutex<Vec<u64>>,
    pub(super) at_first: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Pace for Counted {
    fn charge(&self, bytes: u64) {
        self.charged.lock().unwrap().push(bytes);
        if let Some(hook) = self.at_first.lock().unwrap().take() {
            hook();
        }
    }
}

pub(super) struct Rig {
    pub(super) dir: TempDir,
    pub(super) s3: Arc<Emulator>,
    pub(super) copies: Arc<LocalCopies>,
    /// The two pinned files of `key`, back to back after an unpinned
    /// one: one local run from `at`.
    pub(super) lens: [u64; 2],
    pub(super) at: u64,
    /// The blob holding the pinned files.
    pub(super) key: &'static str,
}

/// A holder pinning two touching files of `pack/q` for shard `i/0`, and a
/// reader holding `seg/r`, which no shard pins.
pub(super) fn rig() -> Rig {
    rig_with(1 << 20)
}

/// As [`rig`], with the extent index bound to `bytes`.
pub(super) fn rig_with(bytes: u64) -> Rig {
    rig_on("pack/q", bytes)
}

/// As [`rig_with`], the pinned files in blob `key`.
pub(super) fn rig_on(key: &'static str, bytes: u64) -> Rig {
    let a = lucene_file(b"segment info of a small segment");
    let b = lucene_file(&[3_u8; 5_000]);
    let lens = [a.len() as u64, b.len() as u64];
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let put = |key: &str, bytes: &[u8]| {
        s3.put(key, &mut SliceSource::new(bytes), &mut [0u8; 4096])
            .unwrap();
    };
    let first = lucene_file(b"a file no shard here pins");
    let at = first.len() as u64;
    put(key, &[first, a, b].concat());
    let other = lucene_file(b"a reader's file");
    put("seg/r", &other);
    let dir = TempDir::new("scrub");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, bytes, 100);
    let files = [(at, lens[0]), (at + lens[0], lens[1])].map(|(offset, len)| CopyFile {
        key: key.to_owned(),
        offset,
        len,
    });
    copies
        .copy(("i/0", Some("logs")), KEY, Files::Whole, &files)
        .unwrap();
    let len = other.len() as u64;
    assert_eq!(
        copies.opened("j/0", &mut [("seg/r", 0, len)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    Rig {
        dir,
        s3,
        copies,
        lens,
        at,
        key,
    }
}

impl Rig {
    pub(super) fn total(&self) -> u64 {
        self.lens[0] + self.lens[1]
    }

    pub(super) fn walk(&self, pace: &dyn Pace) -> Vec<Step> {
        let mut cursor: Option<Cursor> = None;
        let mut steps = Vec::new();
        let mut buf = vec![0u8; 4096];
        loop {
            let step = self.copies.scrub_step(&mut cursor, pace, &mut buf);
            let ended = step == Step::Ended;
            steps.push(step);
            if ended {
                return steps;
            }
        }
    }

    /// Replaces the local run's file with `bytes`.
    pub(super) fn overwrite(&self, bytes: &[u8]) {
        FsStore::new(extents_dir(&self.dir))
            .unwrap()
            .put(
                &local_key(self.key, self.at, self.total()),
                &mut SliceSource::new(bytes),
                &mut [0u8; 4096],
            )
            .unwrap();
    }

    pub(super) fn local_bytes(&self) -> Vec<u8> {
        super::read(
            &FsStore::new(extents_dir(&self.dir)).unwrap(),
            &local_key(self.key, self.at, self.total()),
            0,
            self.total(),
        )
    }
}

// docs/specs/ebs-scrub AC-1, AC-5 and AC-12
#[test]
fn a_walk_reads_each_pinned_file_once_and_no_reader_only_run() {
    let r = rig();
    let pace = Counted::default();
    let gets = r.s3.meter().total();
    let steps = r.walk(&pace);
    assert_eq!(
        steps,
        [
            Step::Clean { bytes: r.total() },
            Step::Clean { bytes: 0 },
            Step::Ended
        ],
        "the pinned run, then the reader's, unread"
    );
    assert_eq!(*pace.charged.lock().unwrap(), r.lens, "each file charged");
    assert_eq!(r.s3.meter().total(), gets, "no object-store request");
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (
            stats.runs.load(Relaxed),
            stats.files.load(Relaxed),
            stats.bytes.load(Relaxed),
            stats.cycles.load(Relaxed),
        ),
        (1, 2, r.total(), 1)
    );
    assert!(stats.json().contains("\"files\":2,"));
    // Nothing held: a step ends the walk at once.
    let dir = TempDir::new("scrub-empty");
    let empty = start_checked(&dir, Arc::clone(&r.s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    let mut cursor = None;
    let step = empty.scrub_step(&mut cursor, &pace, &mut [0u8; 64]);
    assert_eq!(step, Step::Ended);
    assert_eq!(pace.charged.lock().unwrap().len(), 2, "nothing read");
}

// docs/specs/ebs-scrub AC-2
#[test]
fn a_flipped_byte_in_a_pinned_file_is_found_at_its_own_offset() {
    let r = rig();
    let mut bytes = r.local_bytes();
    let at = usize::try_from(r.lens[0]).unwrap() + 2_000;
    bytes[at] ^= 0x40;
    r.overwrite(&bytes);
    let steps = r.walk(&Counted::default());
    assert_eq!(
        steps[0],
        Step::Bad {
            run: ("pack/q".to_owned(), r.at, r.total()),
            file: (r.at + r.lens[0], r.lens[1]),
            found: Found::Corrupt,
        }
    );
    assert_eq!(r.copies.scrub_stats().corrupt.load(Relaxed), 1);
    assert_eq!(r.copies.scrub_stats().files.load(Relaxed), 1, "the first");
}

// docs/specs/ebs-scrub AC-8
#[test]
fn a_short_or_absent_file_is_missing_and_a_failed_read_is_a_read_error() {
    let r = rig();
    let bytes = r.local_bytes();
    r.overwrite(&bytes[..bytes.len() - 100]);
    let steps = r.walk(&Counted::default());
    assert!(
        matches!(steps[0], Step::Bad { found: Found::Missing, file, .. } if file.0 == r.at + r.lens[0]),
        "{steps:?}"
    );
    FsStore::new(extents_dir(&r.dir))
        .unwrap()
        .delete(&local_key("pack/q", r.at, r.total()))
        .unwrap();
    let steps = r.walk(&Counted::default());
    assert!(
        matches!(
            steps[0],
            Step::Bad {
                found: Found::Missing,
                file,
                ..
            } if file.0 == r.at
        ),
        "{steps:?}"
    );
    assert_eq!(r.copies.scrub_stats().missing.load(Relaxed), 2);
    // A store whose read fails.
    let store = Emulator::new(1 << 20, 7);
    let file = lucene_file(b"x");
    store
        .put("k", &mut SliceSource::new(&file), &mut [0u8; 64])
        .unwrap();
    let len = file.len() as u64;
    assert_eq!(check_file(&store, "k", (0, len), &mut [0u8; 64]), Ok(()));
    store.fail_next(S3Op::GetRange, 1);
    assert_eq!(
        check_file(&store, "k", (0, len), &mut [0u8; 64]),
        Err(Found::ReadError)
    );
}

// docs/specs/ebs-scrub AC-7
#[test]
fn a_run_let_go_while_read_is_skipped_not_counted_bad() {
    let r = rig();
    let pace = Counted::default();
    let copies = Arc::clone(&r.copies);
    *pace.at_first.lock().unwrap() = Some(Box::new(move || copies.release_held("i/0")));
    let steps = r.walk(&pace);
    assert_eq!(steps[0], Step::Skipped, "{steps:?}");
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (
            stats.skipped.load(Relaxed),
            stats.corrupt.load(Relaxed),
            stats.missing.load(Relaxed)
        ),
        (1, 0, 0)
    );
}

// docs/specs/ebs-scrub AC-1: a narrower run that cuts a pinned file short
// (overlapping runs) checks only the files wholly inside it.
#[test]
fn a_run_that_cuts_a_pinned_file_checks_only_the_files_inside_it() {
    let r = rig();
    let cut = r.lens[0] + 100;
    let bytes = r.local_bytes();
    let narrow = usize::try_from(cut).unwrap();
    FsStore::new(extents_dir(&r.dir))
        .unwrap()
        .put(
            &local_key("pack/q", r.at, cut),
            &mut SliceSource::new(&bytes[..narrow]),
            &mut [0u8; 4096],
        )
        .unwrap();
    r.copies.extents.hold("pack/q", r.at, cut).unwrap();
    let steps = r.walk(&Counted::default());
    assert_eq!(
        steps,
        [
            Step::Clean { bytes: r.lens[0] },
            Step::Clean { bytes: r.total() },
            Step::Clean { bytes: 0 },
            Step::Ended
        ]
    );
}
