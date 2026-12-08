//! docs/specs/ebs-copy-confirm AC-16 to AC-19: a held shard's pinned
//! copies over the emulator as S3 and a temp directory.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use oss_blob::copy::{Pace, local_key};
use oss_blob::{BlobStore, FsStore, S3Op, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{Gate, LocalCopies, WAIT, body, budget, extents_dir, read, s3, settings, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};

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

fn on_disk(dir: &TempDir, key: &str, offset: u64, len: u64) -> bool {
    FsStore::new(extents_dir(dir))
        .unwrap()
        .head(&local_key(key, offset, len))
        .unwrap()
        .is_some()
}

fn hold(
    copies: &LocalCopies,
    k: CommitKey,
    shape: Files,
    files: &[CopyFile],
) -> Result<(), CopyFailure> {
    copies.copy(("i/0", None), k, shape, files)
}

// docs/specs/ebs-copy-confirm AC-16
#[test]
fn ac16_a_held_shards_files_are_copied_before_the_answer_and_read_from_disk() {
    let s3 = s3();
    let dir = TempDir::new("held-ac16");
    let copies = start(&dir, &s3, 1 << 20, 100);
    let files = [file("seg/a", 0, 10_000), file("pack/p", 1_000, 2_000)];
    hold(&copies, key(1, 5), Files::Whole, &files).unwrap();
    assert!(on_disk(&dir, "seg/a", 0, 10_000) && on_disk(&dir, "pack/p", 1_000, 2_000));
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        2,
        "one ranged GET an extent"
    );
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    let before = s3.meter().total();
    assert_eq!(
        read(&*store, "pack/p", 1_500, 100),
        body(30_000, 2)[1_500..1_600]
    );
    assert_eq!(s3.meter().total(), before, "read from disk");
    // The same request again, and an increment over it: held files cost no GET.
    hold(&copies, key(1, 5), Files::Whole, &files).unwrap();
    hold(&copies, key(1, 6), Files::Over(key(1, 5)), &[]).unwrap();
    assert_eq!(s3.meter().count(S3Op::GetRange), 2);
    assert_eq!(
        s3.meter().count(S3Op::Head) + s3.meter().count(S3Op::List),
        0
    );
}

// docs/specs/ebs-copy-confirm AC-17
#[test]
fn ac17_pins_survive_let_go_and_eviction_and_past_their_share_are_refused() {
    let s3 = s3();
    let dir = TempDir::new("held-ac17");
    // Room for 10 extents; pins may take 7 of them.
    let copies = start(&dir, &s3, 1 << 20, 10);
    hold(
        &copies,
        key(1, 5),
        Files::Whole,
        &[file("seg/a", 0, 10_000)],
    )
    .unwrap();
    // A reader of the shard names the same extent, then moves on: kept.
    copies.opened("i/0", &mut [("seg/a", 0u64, 10_000u64)].into_iter());
    copies.opened("i/0", &mut std::iter::empty());
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
    // Readers fill the index; the pins are never given up to make room.
    for n in 0..12u64 {
        let shard = format!("r/{n}");
        copies.opened(&shard, &mut [("pack/p", n * 1_000, 1_000u64)].into_iter());
        assert!(copies.wait_idle(WAIT));
    }
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
    assert!(copies.extents().covering("seg/a", 0, 10_000).is_some());
    // Pins past 70% of the index are refused and nothing pinned changes.
    let many: Vec<CopyFile> = (0..7u64)
        .map(|n| file("pack/p", 20_000 + n * 100, 100))
        .collect();
    let gets = s3.meter().count(S3Op::GetRange);
    assert_eq!(
        hold(&copies, key(1, 6), Files::Over(key(1, 5)), &many),
        Err(CopyFailure::NoRoom)
    );
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        gets,
        "refused before any GET"
    );
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
    // Within the share, pins evict readers' copies.
    let evicted = copies.stats().evicted;
    hold(&copies, key(1, 6), Files::Over(key(1, 5)), &many[..5]).unwrap();
    assert!(copies.extents().covering("seg/a", 0, 10_000).is_some());
    assert!(
        copies.stats().evicted > evicted,
        "readers' copies gave room"
    );
}

// docs/specs/ebs-copy-confirm AC-18
#[test]
fn ac18_a_later_generation_lets_superseded_files_go_and_stale_requests_copy_nothing() {
    let s3 = s3();
    let dir = TempDir::new("held-ac18");
    let copies = start(&dir, &s3, 1 << 20, 100);
    hold(
        &copies,
        key(1, 5),
        Files::Whole,
        &[file("seg/a", 0, 10_000)],
    )
    .unwrap();
    // A merge over 6 drops seg/a: kept, since it may never publish.
    hold(
        &copies,
        key(1, 6),
        Files::Whole,
        &[file("pack/p", 0, 3_000)],
    )
    .unwrap();
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
    let gets = s3.meter().count(S3Op::GetRange);
    assert_eq!(
        hold(
            &copies,
            key(1, 4),
            Files::Whole,
            &[file("pack/p", 9_000, 10)]
        ),
        Err(CopyFailure::Stale)
    );
    assert_eq!(
        hold(
            &copies,
            key(1, 7),
            Files::Over(key(1, 3)),
            &[file("pack/p", 9_000, 10)]
        ),
        Err(CopyFailure::NeedWhole)
    );
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        gets,
        "refused before any GET"
    );
    // Over 7: the set over 5 is superseded and its file deleted.
    hold(&copies, key(1, 7), Files::Over(key(1, 6)), &[]).unwrap();
    assert!(!on_disk(&dir, "seg/a", 0, 10_000));
    assert!(on_disk(&dir, "pack/p", 0, 3_000));
    // Given up by a drain, nothing is pinned or on disk.
    copies.release_held("i/0");
    assert!(!on_disk(&dir, "pack/p", 0, 3_000));
}

// docs/specs/ebs-copy-confirm AC-19
#[test]
fn ac19_one_copy_of_an_extent_runs_at_a_time() {
    let s3 = s3();
    let dir = TempDir::new("held-ac19");
    let copies = start(&dir, &s3, 1 << 20, 100);
    let extent = ("seg/a".to_owned(), 0, 10_000);
    let claim = copies.shared.claim(&extent);
    let (send, done) = mpsc::sync_channel(1);
    let holder = Arc::clone(&copies);
    thread::spawn(move || {
        send.send(hold(
            &holder,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        ))
    });
    assert!(
        done.recv_timeout(Duration::from_millis(200)).is_err(),
        "waits for the copy in flight"
    );
    drop(claim);
    assert_eq!(done.recv_timeout(WAIT), Ok(Ok(())));
    assert!(copies.shared.copying.lock().unwrap().is_empty());
}

// docs/specs/ebs-copy-confirm AC-19
#[test]
fn ac19_a_copy_whose_commit_was_superseded_meanwhile_is_not_confirmed_nor_kept() {
    let s3 = s3();
    let dir = TempDir::new("held-ac19-superseded");
    let copies = start(&dir, &s3, 1 << 20, 100);
    let extent = ("seg/a".to_owned(), 0, 10_000);
    let claim = copies.shared.claim(&extent);
    let (send, done) = mpsc::sync_channel(1);
    let holder = Arc::clone(&copies);
    thread::spawn(move || {
        send.send(hold(
            &holder,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        ))
    });
    // Pinned, and waiting for the copy in flight.
    while !copies.shared.pins.lock().unwrap().keeps("i/0", key(1, 5)) {
        thread::yield_now();
    }
    // While it waits, two later commits prove the one over 5 superseded.
    hold(&copies, key(1, 6), Files::Whole, &[file("pack/p", 0, 100)]).unwrap();
    hold(&copies, key(1, 7), Files::Whole, &[file("pack/p", 0, 100)]).unwrap();
    drop(claim);
    assert_eq!(done.recv_timeout(WAIT), Ok(Err(CopyFailure::Busy)));
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        1,
        "pack/p only: no GET for a superseded commit"
    );
    assert!(!on_disk(&dir, "seg/a", 0, 10_000), "nothing names it");
    assert!(copies.extents().covering("seg/a", 0, 10_000).is_none());
}

// docs/specs/ebs-copy-confirm AC-19
#[test]
fn ac19_a_holder_waits_for_the_workers_copy_of_the_same_extent() {
    let s3 = s3();
    let dir = TempDir::new("held-ac19-worker");
    let gate = Arc::new(Gate::default());
    let copies = LocalCopies::start_paced(
        &settings(&dir, 1 << 20, 100),
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        Arc::clone(&gate) as Arc<dyn Pace>,
        &budget(),
    )
    .unwrap();
    super::unchecked(&copies);
    super::marks_off(&copies);
    // The worker starts copying seg/a for a reader and is held at its pace.
    copies.opened("i/1", &mut [("seg/a", 0u64, 10_000u64)].into_iter());
    while s3.meter().count(S3Op::GetRange) == 0 {
        thread::yield_now();
    }
    let (send, done) = mpsc::sync_channel(1);
    let holder = Arc::clone(&copies);
    thread::spawn(move || {
        send.send(hold(
            &holder,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        ))
    });
    let early = done.recv_timeout(Duration::from_millis(200));
    // Released before asserting, so a failure does not leave the worker
    // held at its pace.
    gate.release();
    assert!(early.is_err(), "waits for the worker");
    assert_eq!(done.recv_timeout(WAIT), Ok(Ok(())));
    assert_eq!(s3.meter().count(S3Op::GetRange), 1, "one GET: the worker's");
    assert!(on_disk(&dir, "seg/a", 0, 10_000));
}

// docs/specs/ebs-copy-confirm AC-16
#[test]
fn ac16_an_increment_copies_its_bases_files_that_were_never_copied() {
    let s3 = s3();
    let dir = TempDir::new("held-ac16-base");
    let copies = start(&dir, &s3, 1 << 20, 100);
    // The base's copy failed after it was pinned: its file is missing.
    let missing = file("seg/missing", 0, 10);
    assert_eq!(
        hold(
            &copies,
            key(1, 5),
            Files::Whole,
            &[file("seg/a", 0, 10_000), missing]
        ),
        Err(CopyFailure::Failed)
    );
    assert!(copies.extents().covering("seg/a", 0, 10_000).is_some());
    s3.put(
        "seg/missing",
        &mut SliceSource::new(&[7u8; 10]),
        &mut [0u8; 64],
    )
    .unwrap();
    hold(
        &copies,
        key(1, 6),
        Files::Over(key(1, 5)),
        &[file("pack/p", 0, 100)],
    )
    .unwrap();
    assert!(
        on_disk(&dir, "seg/missing", 0, 10),
        "the base's file, copied now"
    );
}

// docs/specs/ebs-copy-confirm AC-17
#[test]
fn ac17_the_pins_share_counts_every_set_that_stores_an_extent() {
    let s3 = s3();
    let dir = TempDir::new("held-ac17-stored");
    // Pins may store 70 entries; ten files, kept by eight writers' sets.
    let copies = start(&dir, &s3, 1 << 20, 100);
    let ten: Vec<CopyFile> = (0..10u64).map(|n| file("pack/p", n * 10, 10)).collect();
    let mut refused = None;
    for (n, (term, generation)) in [
        (1, 5),
        (2, 5),
        (3, 5),
        (4, 5),
        (1, 6),
        (2, 6),
        (3, 6),
        (4, 6),
    ]
    .into_iter()
    .enumerate()
    {
        if let Err(e) = hold(&copies, key(term, generation), Files::Whole, &ten) {
            refused = Some((n, e));
            break;
        }
    }
    assert_eq!(
        refused,
        Some((7, CopyFailure::NoRoom)),
        "the eighth set would store 80"
    );
}
