//! docs/specs/ebs-copy-confirm AC-20 to AC-22: a held shard's pins survive
//! a restart through their log, over the emulator and a temp directory.

use std::path::PathBuf;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{LocalCopies, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::named::held_name;
use crate::local_copy::pin_log::COMPACT_MIN;

fn key(term: u64, generation: u64) -> CommitKey {
    CommitKey { term, generation }
}

fn file(key: &str, offset: u64, len: u64) -> CopyFile {
    CopyFile {
        key: key.to_owned(),
        offset,
        len,
    }
}

fn hold(
    copies: &LocalCopies,
    k: CommitKey,
    shape: Files,
    files: &[CopyFile],
) -> Result<(), CopyFailure> {
    copies.copy(("i/0", Some("logs")), k, shape, files)
}

fn keeps(copies: &LocalCopies, k: CommitKey) -> bool {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keeps("i/0", k)
}

/// How many extents shard `i/0`'s pins name.
fn named(copies: &LocalCopies) -> usize {
    copies
        .shared
        .named
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .of(&held_name("i/0"))
        .len()
}

/// The pin logs in `dir`, and every other file there.
fn logs(dir: &TempDir) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir.path().join("pins.v2"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    found.sort();
    found
}

fn the_log(dir: &TempDir) -> PathBuf {
    let found = logs(dir);
    assert_eq!(found.len(), 1, "{found:?}");
    found.into_iter().next().unwrap()
}

// docs/specs/ebs-copy-confirm AC-20
#[test]
fn ac20_pins_and_their_files_survive_a_restart() {
    let dir = TempDir::new("pins-restart");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        hold(
            &copies,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        )
        .unwrap();
        hold(
            &copies,
            key(1, 6),
            Files::Over(key(1, 5)),
            &[file("pack/p", 0, 2_000)],
        )
        .unwrap();
    }
    let gets = s3.meter().count(S3Op::GetRange);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(keeps(&copies, key(1, 5)) && keeps(&copies, key(1, 6)));
    assert_eq!(named(&copies), 2, "named again before any eviction");
    // An increment over the last key needs no whole list and no GET.
    hold(&copies, key(1, 7), Files::Over(key(1, 6)), &[]).unwrap();
    assert_eq!(s3.meter().count(S3Op::GetRange), gets);
    // A request below what the log kept is stale, as before the restart.
    assert_eq!(
        hold(&copies, key(1, 4), Files::Whole, &[]),
        Err(CopyFailure::Stale)
    );
    assert_eq!(
        s3.meter().count(S3Op::Head) + s3.meter().count(S3Op::List),
        0
    );
}

// docs/specs/ebs-copy-confirm AC-20
#[test]
fn ac20_a_release_and_a_release_held_survive_a_restart() {
    let dir = TempDir::new("pins-restart-release");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        hold(
            &copies,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        )
        .unwrap();
        hold(
            &copies,
            key(1, 6),
            Files::Whole,
            &[file("pack/p", 0, 2_000)],
        )
        .unwrap();
        // Refused, but its generation lets the set over 5 go.
        assert_eq!(
            hold(&copies, key(1, 7), Files::Over(key(9, 9)), &[]),
            Err(CopyFailure::NeedWhole)
        );
        assert!(!keeps(&copies, key(1, 5)));
    }
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        assert!(!keeps(&copies, key(1, 5)) && keeps(&copies, key(1, 6)));
        copies.release_held("i/0");
        assert!(logs(&dir).is_empty(), "the log goes with the pins");
    }
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(!keeps(&copies, key(1, 6)));
    assert_eq!(named(&copies), 0);
}

// docs/specs/ebs-copy-confirm AC-21
#[test]
fn ac21_a_torn_append_is_cut_and_foreign_files_are_removed() {
    let dir = TempDir::new("pins-torn");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        hold(
            &copies,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        )
        .unwrap();
    }
    let log = the_log(&dir);
    let len = std::fs::metadata(&log).unwrap().len();
    // A crash cut an append: half a frame past the end.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &[40, 0, 0, 0, 1, 2]))
        .unwrap();
    // A rewrite a crash left staged, and a log of another name's shard.
    let pins = dir.path().join("pins.v2");
    std::fs::write(pins.join("x.pins.tmp"), b"staged").unwrap();
    std::fs::copy(&log, pins.join(format!("{}.pins", "0".repeat(64)))).unwrap();
    std::fs::write(pins.join("notes.txt"), b"not ours").unwrap();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        assert_eq!(copies.shared.torn_pins.load(Ordering::Relaxed), 1);
        assert!(keeps(&copies, key(1, 5)));
        assert_eq!(
            std::fs::metadata(&log).unwrap().len(),
            len,
            "cut at the torn frame"
        );
        assert_eq!(logs(&dir), vec![log.clone(), pins.join("notes.txt")]);
        // Appends after the cut replay too.
        hold(
            &copies,
            key(1, 6),
            Files::Over(key(1, 5)),
            &[file("pack/p", 0, 2_000)],
        )
        .unwrap();
    }
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert_eq!(copies.shared.torn_pins.load(Ordering::Relaxed), 0);
    assert!(keeps(&copies, key(1, 6)));
}

// docs/specs/ebs-copy-confirm AC-21
#[test]
fn ac21_a_log_that_cannot_be_written_changes_nothing_and_a_lost_one_is_rewritten() {
    let dir = TempDir::new("pins-unwritable");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    hold(
        &copies,
        key(1, 5),
        Files::Whole,
        &[file("seg/a", 0, 10_000)],
    )
    .unwrap();
    let log = the_log(&dir);
    // The log's place taken by a directory: no append, no rewrite.
    std::fs::remove_file(&log).unwrap();
    std::fs::create_dir(&log).unwrap();
    let gets = s3.meter().count(S3Op::GetRange);
    assert_eq!(
        hold(
            &copies,
            key(1, 6),
            Files::Over(key(1, 5)),
            &[file("pack/p", 0, 2_000)]
        ),
        Err(CopyFailure::Failed)
    );
    assert!(keeps(&copies, key(1, 5)) && !keeps(&copies, key(1, 6)));
    assert_eq!(named(&copies), 1, "what the request named is let go");
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        gets,
        "no copy for pins not on disk"
    );
    // The log lost: the next change writes it whole.
    std::fs::remove_dir(&log).unwrap();
    hold(
        &copies,
        key(1, 6),
        Files::Over(key(1, 5)),
        &[file("pack/p", 0, 2_000)],
    )
    .unwrap();
    drop(copies);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(keeps(&copies, key(1, 5)) && keeps(&copies, key(1, 6)));
}

// docs/specs/ebs-copy-confirm AC-22
#[test]
fn ac22_a_growing_log_is_rewritten_and_replays_the_same() {
    let dir = TempDir::new("pins-rewrite");
    let s3 = s3();
    let long = "k".repeat(1_000);
    let mut largest = 0;
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        for g in 1..200u64 {
            // Each request names a blob the emulator lacks: its copy fails,
            // and its pins stay until a later generation lets them go.
            let files = [file(&format!("{long}{g}"), 0, 10)];
            assert_eq!(
                hold(&copies, key(1, g), Files::Whole, &files),
                Err(CopyFailure::Failed)
            );
            largest = largest.max(std::fs::metadata(the_log(&dir)).unwrap().len());
        }
        assert!(keeps(&copies, key(1, 198)) && keeps(&copies, key(1, 199)));
    }
    // Two sets of one 1 KiB key: a rewrite is under 3 KiB, so the log
    // never passes the floor plus one request's frame.
    assert!(largest > COMPACT_MIN / 2, "the log grew: {largest}");
    assert!(largest <= COMPACT_MIN + 2_048, "rewritten: {largest}");
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(keeps(&copies, key(1, 198)) && keeps(&copies, key(1, 199)));
    assert!(!keeps(&copies, key(1, 197)));
    assert_eq!(named(&copies), 2);
    // docs/specs/ebs-drain AC-3: a rewritten log keeps the index name.
    assert_eq!(copies.held_shards(), super::pin_named::logs_held());
}

// docs/specs/ebs-copy-confirm AC-20
#[test]
fn ac20_each_change_is_fsynced_before_its_copies_and_a_failed_fsync_stops_confirming() {
    let dir = TempDir::new("pins-fsync");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        hold(
            &copies,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        )
        .unwrap();
        assert_eq!(copies.stats().pin_syncs, 1);
        hold(
            &copies,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        )
        .unwrap();
        assert_eq!(copies.stats().pin_syncs, 2, "one fsync a change");
        let gets = s3.meter().count(S3Op::GetRange);
        copies
            .pin_files
            .fail_next_sync
            .store(true, Ordering::Relaxed);
        let more = [file("pack/p", 0, 2_000)];
        assert_eq!(
            hold(&copies, key(1, 6), Files::Over(key(1, 5)), &more),
            Err(CopyFailure::Failed)
        );
        assert_eq!(
            s3.meter().count(S3Op::GetRange),
            gets,
            "no copy before the fsync"
        );
        // Pages another fsync reported may not be on disk: nothing more
        // is confirmed until a restart, and refusals stay refusals.
        assert_eq!(
            hold(&copies, key(1, 7), Files::Over(key(1, 6)), &more),
            Err(CopyFailure::Failed)
        );
        assert_eq!(
            hold(&copies, key(1, 8), Files::Over(key(9, 9)), &[]),
            Err(CopyFailure::NeedWhole)
        );
        assert_eq!(s3.meter().count(S3Op::GetRange), gets);
        assert_eq!(copies.stats().pin_syncs, 2);
    }
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(keeps(&copies, key(1, 5)));
    // Recording again after the restart.
    hold(
        &copies,
        key(1, 9),
        Files::Whole,
        &[file("pack/p", 0, 2_000)],
    )
    .unwrap();
    assert_eq!(copies.stats().pin_syncs, 1);
}

// docs/specs/ebs-copy-confirm AC-21
#[test]
fn ac21_a_key_past_the_log_bounds_is_refused_and_pins_nothing() {
    let dir = TempDir::new("pins-long-key");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    let long = "k".repeat(70_000);
    assert_eq!(
        hold(&copies, key(1, 5), Files::Whole, &[file(&long, 0, 10)]),
        Err(CopyFailure::Failed)
    );
    assert!(!keeps(&copies, key(1, 5)));
    assert_eq!(named(&copies), 0);
    assert_eq!(s3.meter().count(S3Op::GetRange), 0);
}

/// Every kept set of `shard`.
/// A kept set and its extents.
type Set = (CommitKey, Vec<(String, u64, u64)>);

fn sets(copies: &LocalCopies, shard: &str) -> Vec<Set> {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .snapshot(shard)
}

// docs/specs/ebs-copy-confirm AC-22
#[test]
fn ac22_a_set_of_more_runs_than_a_frame_holds_replays_whole() {
    let dir = TempDir::new("pins-many-runs");
    let s3 = s3();
    let long = "k".repeat(1_000);
    let before;
    {
        let copies = start(&dir, &s3, 1 << 20, 1_000);
        // 310 runs of 1 KiB keys in three parts: the third passes twice
        // the first rewrite, so the log is rewritten as restore frames of
        // at most 256 runs.
        for (part, count) in [(0u64, 150), (1, 150), (2, 10)] {
            let files: Vec<CopyFile> = (0..count)
                .map(|i| file(&format!("{long}{part}-{i}"), 0, 10))
                .collect();
            assert_eq!(
                hold(&copies, key(1, 5), Files::Whole, &files),
                Err(CopyFailure::Failed)
            );
        }
        before = sets(&copies, "i/0");
        assert_eq!(before[0].1.len(), 310);
    }
    let copies = start(&dir, &s3, 1 << 20, 1_000);
    assert_eq!(sets(&copies, "i/0"), before);
}

/// A small generator of test choices.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33).checked_rem(n.max(1)).unwrap_or(0)
    }
}

// docs/specs/ebs-copy-confirm AC-22
#[test]
fn ac22_replay_reproduces_the_live_pins_over_random_histories() {
    let s3 = s3();
    let long = "k".repeat(600);
    for seed in 0..12u64 {
        let dir = TempDir::new(&format!("pins-random-{seed}"));
        let mut rng = Lcg(seed);
        // A small bound, so the pins' share refuses some requests.
        let mut copies = start(&dir, &s3, 1 << 20, 20);
        let mut generation = 1u64;
        for _ in 0..120 {
            let shard = ["i/0", "i/1"][usize::try_from(rng.below(2)).unwrap()];
            match rng.below(10) {
                0 => {
                    let want = sets(&copies, "i/0");
                    let other = sets(&copies, "i/1");
                    drop(copies);
                    copies = start(&dir, &s3, 1 << 20, 20);
                    assert_eq!(sets(&copies, "i/0"), want, "seed {seed}");
                    assert_eq!(sets(&copies, "i/1"), other, "seed {seed}");
                }
                1 => copies.release_held(shard),
                _ => {
                    generation = generation.saturating_add(rng.below(2));
                    let g = generation.saturating_sub(rng.below(2));
                    let k = key(1u64.saturating_add(rng.below(3)), g);
                    let files: Vec<CopyFile> = (0..rng.below(6))
                        .map(|_| file(&format!("{long}{}", rng.below(12)), 0, 10))
                        .collect();
                    let shape = if rng.below(2) == 0 {
                        Files::Whole
                    } else {
                        Files::Over(key(1u64.saturating_add(rng.below(3)), g.saturating_sub(1)))
                    };
                    let _ = copies.copy((shard, None), k, shape, &files);
                }
            }
        }
        let (want, other) = (sets(&copies, "i/0"), sets(&copies, "i/1"));
        drop(copies);
        copies = start(&dir, &s3, 1 << 20, 20);
        assert_eq!(
            (sets(&copies, "i/0"), sets(&copies, "i/1")),
            (want, other),
            "seed {seed}"
        );
    }
}
