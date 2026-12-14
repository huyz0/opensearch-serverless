//! docs/specs/ebs-disk-shed AC-2 to AC-5, AC-7 and AC-8: a holder past the
//! high mark sheds the idle held shard freeing the most, never one being
//! answered or answered within the window, and only after its pin log is
//! gone.

// ARITH: instants and durations of a few minutes in tests.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::{Arc, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use oss_blob::copy::local_key;
use oss_blob::{BlobStore, Emulator, FsStore};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{LocalCopies, WAIT, extents_dir, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};

const IDLE: Duration = Duration::from_secs(75);

fn key(generation: u64) -> CommitKey {
    CommitKey {
        term: 1,
        generation,
    }
}

fn file(key: &str, offset: u64, len: u64) -> CopyFile {
    CopyFile {
        key: key.to_owned(),
        offset,
        len,
    }
}

fn holds(copies: &LocalCopies, shard: &str) -> bool {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .holds(shard)
}

fn on_disk(dir: &TempDir, key: &str, offset: u64, len: u64) -> bool {
    FsStore::new(extents_dir(dir))
        .unwrap()
        .head(&local_key(key, offset, len))
        .unwrap()
        .is_some()
}

fn hold(copies: &LocalCopies, shard: &str, files: &[CopyFile]) {
    copies
        .copy((shard, Some("logs")), key(5), Files::Whole, files)
        .unwrap();
}

/// `a/0` shares seg/a with `b/0`, which also has 3,000 bytes of its own;
/// `c/0` has 1,000 of its own.
fn three(copies: &LocalCopies) {
    hold(copies, "a/0", &[file("seg/a", 0, 10_000)]);
    hold(
        copies,
        "b/0",
        &[file("seg/a", 0, 10_000), file("pack/p", 0, 3_000)],
    );
    hold(copies, "c/0", &[file("pack/p", 10_000, 1_000)]);
}

// docs/specs/ebs-disk-shed AC-2, AC-5
#[test]
fn the_idle_shard_freeing_the_most_goes_first_and_shared_extents_stay() {
    let dir = TempDir::new("shed-order");
    let s3 = s3();
    let since = Instant::now();
    let late = since + IDLE + Duration::from_secs(1);
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        three(&copies);
        // A reader names c/0's extent too.
        let mut read = [("pack/p", 10_000, 1_000)].into_iter();
        copies.opened("r/0", &mut read);
        assert!(copies.wait_idle(WAIT));
        let requests = s3.meter().total();
        // Within the window counted from start: nothing.
        assert_eq!(copies.shed_one(IDLE, since + IDLE / 2, since), None);
        assert!(holds(&copies, "a/0") && holds(&copies, "b/0") && holds(&copies, "c/0"));
        assert_eq!(copies.shed_one(IDLE, late, since), Some(3_000));
        assert!(!holds(&copies, "b/0"));
        assert!(!on_disk(&dir, "pack/p", 0, 3_000), "b/0's own extent goes");
        assert!(on_disk(&dir, "seg/a", 0, 10_000), "a/0 still keeps seg/a");
        // a/0 now names seg/a alone: it frees more than c/0, whose extent
        // the reader keeps.
        assert_eq!(copies.shed_one(IDLE, late, since), Some(10_000));
        assert!(!on_disk(&dir, "seg/a", 0, 10_000));
        assert_eq!(copies.shed_one(IDLE, late, since), Some(0));
        assert!(
            on_disk(&dir, "pack/p", 10_000, 1_000),
            "the reader keeps it"
        );
        assert_eq!(copies.shed_one(IDLE, late, since), None, "none left");
        assert_eq!(s3.meter().total(), requests, "a shed makes no request");
        assert_eq!(
            copies.shed_stats_json().as_deref(),
            Some(r#"{"shed":3,"shed_bytes":13000,"failed":0,"superseded":0,"copied_first":0}"#)
        );
    }
    // Over a restart the shed shards are not held.
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.held_shards().is_empty());
    assert_eq!(copies.shed_one(IDLE, late, since), None);
}

// docs/specs/ebs-disk-shed AC-3
#[test]
fn a_shard_being_answered_or_answered_within_the_window_is_not_shed() {
    let dir = TempDir::new("shed-answering");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    // Started long ago: every shard not answered since is idle.
    let since = Instant::now().checked_sub(IDLE * 2).unwrap();
    hold(&copies, "b/0", &[file("pack/p", 0, 3_000)]);
    hold(&copies, "c/0", &[file("pack/p", 10_000, 1_000)]);
    // b/0 frees the most, but a confirmation for it is being answered.
    copies.begin("b/0");
    let late = Instant::now() + IDLE * 2;
    assert_eq!(
        copies.shed_one(IDLE, late, since),
        Some(1_000),
        "c/0 instead"
    );
    assert_eq!(copies.shed_one(IDLE, late, since), None);
    // Answered now: idle from now, not from start.
    copies.end("b/0");
    let answered = Instant::now();
    assert_eq!(
        copies.shed_one(IDLE, answered + Duration::from_secs(1), since),
        None
    );
    assert!(holds(&copies, "b/0"));
    assert_eq!(
        copies.shed_one(IDLE, answered + IDLE + Duration::from_secs(1), since),
        Some(3_000)
    );
}

// docs/specs/ebs-disk-shed AC-3
#[test]
fn a_set_shed_during_its_copy_is_answered_busy() {
    let dir = TempDir::new("shed-mid-copy");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    let since = Instant::now();
    let extent = ("seg/a".to_owned(), 0, 10_000);
    let claim = copies.shared.claim(&extent);
    let (send, done) = mpsc::sync_channel(1);
    let holder = Arc::clone(&copies);
    thread::spawn(move || {
        send.send(holder.copy(
            ("i/0", None),
            key(5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        ))
    });
    while !holds(&copies, "i/0") {
        thread::yield_now();
    }
    assert!(copies.shed_one(IDLE, since + IDLE * 2, since).is_some());
    drop(claim);
    assert_eq!(done.recv_timeout(WAIT), Ok(Err(CopyFailure::Busy)));
    assert!(!holds(&copies, "i/0"));
}

// docs/specs/ebs-disk-shed AC-4
#[test]
fn a_pin_log_that_cannot_be_removed_leaves_the_shard_held_and_its_files() {
    let dir = TempDir::new("shed-log-stuck");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    let since = Instant::now();
    hold(&copies, "i/0", &[file("pack/p", 0, 3_000)]);
    // The log replaced by a directory that is not empty: no remove works.
    let logs: Vec<_> = std::fs::read_dir(dir.path().join("pins.v2"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "pins"))
        .collect();
    assert_eq!(logs.len(), 1);
    std::fs::remove_file(&logs[0]).unwrap();
    std::fs::create_dir(&logs[0]).unwrap();
    std::fs::write(logs[0].join("x"), b"x").unwrap();
    assert_eq!(copies.shed_one(IDLE, since + IDLE * 2, since), None);
    assert!(holds(&copies, "i/0"));
    assert!(on_disk(&dir, "pack/p", 0, 3_000));
    assert_eq!(
        copies.shed_stats_json().as_deref(),
        Some(r#"{"shed":0,"shed_bytes":0,"failed":1,"superseded":0,"copied_first":0}"#)
    );
}

// docs/specs/ebs-disk-shed AC-7
#[test]
fn after_a_shed_an_increment_needs_the_whole_list_and_a_whole_copy_confirms() {
    let dir = TempDir::new("shed-then-whole");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    let since = Instant::now();
    assert_eq!(
        copies.shed_stats_json(),
        None,
        "nothing shown before a shed"
    );
    hold(&copies, "i/0", &[file("pack/p", 0, 3_000)]);
    assert_eq!(copies.shed_one(IDLE, since + IDLE * 2, since), Some(3_000));
    let more = [file("seg/a", 0, 10_000)];
    assert_eq!(
        copies.copy(("i/0", None), key(6), Files::Over(key(5)), &more),
        Err(CopyFailure::NeedWhole)
    );
    copies
        .copy(("i/0", None), key(6), Files::Whole, &more)
        .unwrap();
    assert!(holds(&copies, "i/0"));
}

// docs/specs/ebs-repair-walk AC-7, docs/specs/ebs-node-gc AC-2
#[test]
fn a_deleted_indexs_shard_is_let_go_unless_answered_since_the_look_up() {
    let dir = TempDir::new("release-unanswered");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    hold(&copies, "b/0", &[file("pack/p", 0, 3_000)]);
    hold(&copies, "c/0", &[file("pack/p", 10_000, 1_000)]);
    let looked = Instant::now();
    copies.begin("b/0");
    assert!(copies.holds("b/0"));
    assert!(
        !copies.release_untouched_since("b/0", looked),
        "being answered"
    );
    copies.end("b/0");
    assert!(
        !copies.release_untouched_since("b/0", looked),
        "answered after the look-up"
    );
    assert!(holds(&copies, "b/0"));
    assert!(on_disk(&dir, "pack/p", 0, 3_000));
    assert!(copies.release_untouched_since("c/0", looked));
    assert!(!holds(&copies, "c/0") && !copies.holds("c/0"));
    assert!(!on_disk(&dir, "pack/p", 10_000, 1_000), "its files go too");
    assert!(holds(&copies, "b/0"), "others stay");
    assert!(
        copies.release_untouched_since("x/0", looked),
        "nothing held: nothing to do"
    );
    // A confirmation begun before its pins holds the shard's line.
    copies.begin("z/0");
    assert!(copies.holds("z/0"), "being answered, not yet pinned");
    copies.end("z/0");
    assert!(!copies.holds("z/0"));
    // On a running node: answered before a later look-up, let go.
    assert!(copies.release_untouched_since("b/0", Instant::now()));
    assert!(!holds(&copies, "b/0") && !copies.holds("b/0"));
}

// docs/specs/ebs-accept EA-vi design S
#[test]
fn a_shard_kept_on_node_disks_is_never_shed_without_a_copy_first() {
    let dir = TempDir::new("shed-on-disks");
    let s3 = s3();
    let since = Instant::now();
    let late = since + IDLE + Duration::from_secs(1);
    let copies = start(&dir, &s3, 1 << 20, 100);
    // e/0 frees the most, but no object-store copy stands behind it.
    copies
        .copy_from(
            ("e/0", Some("logs")),
            key(5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
            &*s3,
        )
        .unwrap();
    hold(&copies, "h/0", &[file("pack/p", 0, 1_000)]);
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.shed_one(IDLE, late, since), Some(1_000));
    assert!(!holds(&copies, "h/0"));
    assert_eq!(copies.shed_one(IDLE, late, since), None);
    assert!(holds(&copies, "e/0"));
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
}

fn keep_on_disks(
    copies: &LocalCopies,
    s3: &Emulator,
    shard: &str,
    generation: u64,
    files: &[CopyFile],
) {
    copies
        .copy_from(
            (shard, Some("logs")),
            key(generation),
            Files::Whole,
            files,
            s3,
        )
        .unwrap();
}

// docs/specs/ebs-accept EA-vi design S
#[test]
fn shards_on_node_disks_are_listed_freeing_most_first_and_shed_only_untouched() {
    let dir = TempDir::new("shed-copy-first");
    let s3 = s3();
    let since = Instant::now();
    let late = since + IDLE + Duration::from_secs(1);
    let copies = start(&dir, &s3, 1 << 20, 100);
    keep_on_disks(&copies, &s3, "e/0", 4, &[file("pack/p", 20_000, 1_000)]);
    keep_on_disks(&copies, &s3, "e/0", 5, &[file("seg/a", 0, 10_000)]);
    keep_on_disks(&copies, &s3, "f/0", 5, &[file("pack/p", 0, 1_000)]);
    hold(&copies, "h/0", &[file("pack/p", 10_000, 3_000)]);
    assert!(copies.wait_idle(WAIT));
    let names = |list: Vec<(String, Option<Arc<str>>)>| {
        list.into_iter().map(|(s, _)| s).collect::<Vec<_>>()
    };
    assert_eq!(
        names(copies.idle_on_disks((IDLE, late, since), 8)),
        ["e/0", "f/0"]
    );
    assert_eq!(names(copies.idle_on_disks((IDLE, late, since), 1)), ["e/0"]);
    assert!(
        copies
            .idle_on_disks((IDLE, since + IDLE / 2, since), 8)
            .is_empty()
    );
    // Being answered: not listed.
    copies.begin("f/0");
    assert_eq!(names(copies.idle_on_disks((IDLE, late, since), 8)), ["e/0"]);
    copies.end("f/0");
    // Superseded: the set below the register's generation goes, once.
    assert_eq!(copies.kept_keys("e/0"), [(1, 4), (1, 5)]);
    assert!(copies.drop_superseded("e/0", 5));
    assert_eq!(copies.kept_keys("e/0"), [(1, 5)]);
    assert!(!copies.drop_superseded("e/0", 5));
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
    assert!(!on_disk(&dir, "pack/p", 20_000, 1_000), "its own file goes");
    // Answered after it was listed: kept.
    let listed = Instant::now();
    copies.begin("f/0");
    copies.end("f/0");
    assert!(!copies.shed_copied("f/0", listed));
    assert!(holds(&copies, "f/0"));
    assert!(copies.shed_copied("f/0", Instant::now()));
    assert!(!holds(&copies, "f/0"));
    assert!(!on_disk(&dir, "pack/p", 0, 1_000));
    assert!(!copies.shed_copied("x/0", Instant::now()), "nothing held");
    assert_eq!(
        copies.shed_stats_json().as_deref(),
        Some(r#"{"shed":1,"shed_bytes":1000,"failed":0,"superseded":1,"copied_first":1}"#)
    );
}
