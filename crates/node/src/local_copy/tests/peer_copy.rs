//! docs/specs/ebs-accept AC-6: a holder copies an `ebs` commit from the
//! nodes the asker named, with no request to the object store and nothing
//! counted as the holder's bucket fetches; a run no source holds refuses.

// ARITH: test request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::copy::local_key;
use oss_blob::{BlobError, BlobResult, BlobStore, FsStore};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};
use oss_transport::actions::copy_confirm::CopyFile;

use super::{body, extents_dir, read, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::Dial;
use crate::peer_blob::BlobPeer;

/// A source node holding whole blobs.
struct Source {
    blobs: Vec<(&'static str, Vec<u8>)>,
    calls: AtomicU64,
}

impl BlobPeer for Source {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let Some((_, bytes)) = self.blobs.iter().find(|(k, _)| *k == ask.key) else {
            return answer(BlobReadResponse::NotFound);
        };
        let len = bytes.len() as u64;
        if ask.start >= len {
            return Err(BlobError::NotFound);
        }
        let end = (ask.start + u64::from(ask.len)).min(len);
        answer(BlobReadResponse::Found {
            object_len: len,
            bytes: &bytes[ask.start as usize..end as usize],
        })
    }
}

fn holding_both() -> Arc<Source> {
    Arc::new(Source {
        blobs: vec![("seg/a", body(10_000, 1)), ("pack/p", body(30_000, 2))],
        calls: AtomicU64::new(0),
    })
}

fn dial(sources: Vec<(&'static str, Arc<Source>)>) -> Dial {
    Box::new(move |id: &str| {
        sources
            .iter()
            .find(|(name, _)| *name == id)
            .map(|(_, s)| (Arc::clone(s) as Arc<dyn BlobPeer>, false))
    })
}

fn files() -> [CopyFile; 2] {
    [
        CopyFile {
            key: "seg/a".to_owned(),
            offset: 0,
            len: 10_000,
        },
        CopyFile {
            key: "pack/p".to_owned(),
            offset: 1_000,
            len: 2_000,
        },
    ]
}

const KEY: CommitKey = CommitKey {
    term: 1,
    generation: 5,
};

fn names(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn a_holder_copies_from_the_named_sources_with_no_bucket_request() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    assert!(copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))])));
    let before = bucket.meter().total();
    copies
        .copy_peers(
            ("i/0", None),
            (KEY, Files::Whole),
            &files(),
            (&names(&["w"]), false, None),
        )
        .unwrap();
    assert_eq!(bucket.meter().total(), before, "no object-store request");
    assert_eq!(writer.calls.load(Ordering::Relaxed), 2, "one read a run");
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    for f in &files() {
        let on_disk = local.head(&local_key(&f.key, f.offset, f.len)).unwrap();
        assert!(on_disk.is_some(), "{} on disk", f.key);
    }
    let fetched = copies.holder_copies();
    assert_eq!((fetched.gets, fetched.bytes), (0, 0), "no bucket fetch");
    let hold = copies.peer_hold();
    assert_eq!(hold.calls.load(Ordering::Relaxed), 2);
    assert_eq!(hold.bytes.load(Ordering::Relaxed), 12_000);
    let store = copies.reader_store(Arc::clone(&bucket) as Arc<dyn BlobStore>);
    assert_eq!(
        read(&*store, "pack/p", 1_500, 100),
        body(30_000, 2)[1_500..1_600]
    );
    assert_eq!(bucket.meter().total(), before, "read from disk");
}

#[test]
fn no_dial_or_no_source_holding_a_run_refuses_with_no_bucket_request() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-none");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let before = bucket.meter().total();
    let ask = |copies: &crate::local_copy::LocalCopies, generation| {
        copies.copy_peers(
            ("i/0", None),
            (
                CommitKey {
                    term: 1,
                    generation,
                },
                Files::Whole,
            ),
            &files(),
            (&names(&["w", "gone"]), false, None),
        )
    };
    assert_eq!(ask(&copies, 5), Err(CopyFailure::NoSource), "no dial");
    // The writer holds only the segment: the pack run finds no source.
    let partial = Arc::new(Source {
        blobs: vec![("seg/a", body(10_000, 1))],
        calls: AtomicU64::new(0),
    });
    copies.set_hold_dial(dial(vec![("w", partial)]));
    assert_eq!(ask(&copies, 6), Err(CopyFailure::NoSource));
    assert_eq!(bucket.meter().total(), before, "never the bucket");
    assert_eq!(copies.peer_hold().exhausted.load(Ordering::Relaxed), 1);
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        local
            .head(&local_key("pack/p", 1_000, 2_000))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_copy_whose_asker_stopped_waiting_is_expired_with_no_read() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-late");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))]));
    let late = Some(std::time::Instant::now());
    assert_eq!(
        copies.copy_peers(
            ("i/0", None),
            (KEY, Files::Whole),
            &files(),
            (&names(&["w"]), false, late),
        ),
        Err(CopyFailure::Expired)
    );
    assert_eq!(writer.calls.load(Ordering::Relaxed), 0);
}

fn file(key: &str, offset: u64, len: u64) -> CopyFile {
    CopyFile {
        key: key.to_owned(),
        offset,
        len,
    }
}

fn at(name: &str, f: &CopyFile) -> oss_writer::takeover::FileAt {
    oss_writer::takeover::FileAt {
        name: name.to_owned(),
        key: f.key.clone(),
        offset: f.offset,
        length: f.len,
    }
}

// docs/specs/ebs-accept EA-iii-a: a successor keeps a commit from holders
// in two sets (so one blob's files sit in two extents that touch, and a
// pack's two files have a gap between them), then restores it from its own
// disk with no request to the object store.
#[test]
fn a_commit_kept_from_holders_restores_from_local_extents_alone() {
    use lucene_store::{ByteBuffersDirectory, Directory};
    use oss_writer::takeover::{Reads, restore_files_as};

    let bucket = s3();
    let dir = TempDir::new("peer-copy-restore");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    assert!(copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))])));
    let first = [file("seg/a", 0, 4_000), file("pack/p", 1_000, 1_000)];
    let second = [file("seg/a", 4_000, 6_000), file("pack/p", 5_000, 1_000)];
    let before = bucket.meter().total();
    copies
        .copy_peers(
            ("i/0", None),
            (KEY, Files::Whole),
            &first,
            (&names(&["w"]), false, None),
        )
        .unwrap();
    let next = CommitKey {
        term: 2,
        generation: 6,
    };
    copies
        .copy_peers(
            ("i/0", None),
            (next, Files::Over(KEY)),
            &second,
            (&names(&["w"]), false, None),
        )
        .unwrap();
    assert_eq!(
        copies.extents().runs_of("seg/a"),
        [(0, 4_000), (4_000, 6_000)]
    );
    let restored: Vec<_> = [("a1", &first[0]), ("p1", &first[1]), ("a2", &second[0])]
        .into_iter()
        .chain([("p2", &second[1])])
        .map(|(name, f)| at(name, f))
        .collect();
    let local = copies.local_only();
    let into = ByteBuffersDirectory::new();
    restore_files_as(&local, &restored, &into, &mut [0u8; 4_096], Reads::Runs).unwrap();
    let (seg, pack) = (body(10_000, 1), body(30_000, 2));
    assert_eq!(into.open("a1").unwrap().to_vec(), seg[..4_000]);
    assert_eq!(into.open("a2").unwrap().to_vec(), seg[4_000..]);
    assert_eq!(into.open("p1").unwrap().to_vec(), pack[1_000..2_000]);
    assert_eq!(into.open("p2").unwrap().to_vec(), pack[5_000..6_000]);
    assert_eq!(bucket.meter().total(), before, "no object-store request");
    // One read over the pack's span would ask for bytes no extent holds.
    let spans = ByteBuffersDirectory::new();
    let refused = restore_files_as(&local, &restored, &spans, &mut [0u8; 4_096], Reads::Spans);
    assert!(
        matches!(
            refused,
            Err(oss_writer::takeover::RestoreError::Blob(BlobError::Stream(
                _
            )))
        ),
        "the gap is never read: {refused:?}"
    );
    assert_eq!(bucket.meter().total(), before);
}

// docs/specs/ebs-accept EA-iii design D5
#[test]
fn a_failed_copy_of_a_shard_held_nowhere_here_leaves_no_pins_and_an_older_set_stays() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-let-go");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    // The source holds only the segment: the pack run finds no source.
    let partial = Arc::new(Source {
        blobs: vec![("seg/a", body(10_000, 1))],
        calls: AtomicU64::new(0),
    });
    let writer = holding_both();
    copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer)), ("p", partial)]));
    // As a holder answers: the confirmation counted as being answered
    // while it copies.
    let ask = |shard: &str, generation, from: &str| {
        let mut wanted = files().to_vec();
        if generation > 5 {
            // A file the older set does not hold.
            wanted.push(file("pack/p", 5_000, 1_000));
        }
        copies.begin(shard);
        let copied = copies.copy_peers(
            (shard, None),
            (
                CommitKey {
                    term: 1,
                    generation,
                },
                Files::Whole,
            ),
            &wanted,
            (&names(&[from]), false, None),
        );
        copies.end(shard);
        copied
    };
    let pinned = |shard: &str| {
        copies
            .shared
            .pins
            .lock()
            .unwrap()
            .by_shard
            .contains_key(shard)
    };
    let before = bucket.meter().total();
    assert_eq!(ask("i/0", 5, "p"), Err(CopyFailure::NoSource));
    assert!(!pinned("i/0"), "no pins left");
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        local
            .head(&local_key("seg/a", 0, 10_000))
            .unwrap()
            .is_none(),
        "the run copied before the failure is let go of"
    );
    // Asked again once a node holding the whole commit answers: kept.
    ask("i/0", 5, "w").unwrap();
    assert!(pinned("i/0"));
    // A shard holding an older set keeps it when a newer copy fails.
    ask("i/1", 5, "w").unwrap();
    assert_eq!(ask("i/1", 6, "p"), Err(CopyFailure::NoSource));
    assert!(pinned("i/1"));
    assert!(copies.shared.pins.lock().unwrap().keeps("i/1", KEY));
    // Another confirmation of the shard being answered keeps what it pins.
    copies.begin("i/2");
    assert_eq!(ask("i/2", 6, "p"), Err(CopyFailure::NoSource));
    assert!(pinned("i/2"), "not let go under another answer");
    copies.end("i/2");
    assert_eq!(bucket.meter().total(), before, "never the bucket");
}

// docs/specs/ebs-accept EA-iii design D5
#[test]
fn an_expired_copy_keeps_what_it_pinned_for_the_next_ask() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-expired-keeps");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))]));
    let late = Some(std::time::Instant::now());
    let copied = copies.copy_peers(
        ("i/0", None),
        (KEY, Files::Whole),
        &files(),
        (&names(&["w"]), false, late),
    );
    assert_eq!(copied, Err(CopyFailure::Expired));
    assert!(
        copies.shared.pins.lock().unwrap().keeps("i/0", KEY),
        "asked again"
    );
}

// docs/specs/stock-ebs AC-20: a successor's keep of the published commit
// at its own claim key is not held up by a set the deposed writer left
// over the same generation with a file only that writer had.
#[test]
fn a_takes_claim_set_needs_only_the_commit_beside_a_deposed_writers_unfinished_set() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-deposed");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    assert!(copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))])));
    let commit = &files()[..1];
    let at = |term, generation| CommitKey { term, generation };
    // The published commit, kept as a holder over 4.
    copies
        .copy_peers(
            ("i/0", Some("logs")),
            (at(2, 4), Files::Whole),
            commit,
            (&names(&["w"]), false, None),
        )
        .unwrap();
    // The deposed writer's close asks over 5 for a file only it had, and
    // nobody named can serve it: the ask fails, its set stays pinned.
    let lost = CopyFile {
        key: "seg/lost".to_owned(),
        offset: 0,
        len: 500,
    };
    let close = [commit[0].clone(), lost];
    assert!(
        copies
            .copy_peers(
                ("i/0", Some("logs")),
                (at(2, 5), Files::Whole),
                &close,
                (&names(&["w"]), false, None),
            )
            .is_err()
    );
    // Kept at the deposed writer's key, the commit would need its lost
    // file too.
    assert!(
        copies
            .copy_peers(
                ("i/0", Some("logs")),
                (at(2, 5), Files::Whole),
                commit,
                (&names(&["w"]), false, None),
            )
            .is_err(),
        "joined with the unfinished set"
    );
    let before = writer.calls.load(Ordering::Relaxed);
    // The successor at term 3 keeps the register's commit as its claim set
    // over 5: everything is on disk, nothing is read.
    copies
        .copy_peers(
            ("i/0", Some("logs")),
            (at(3, 5), Files::Claim(None)),
            commit,
            (&names(&["w"]), false, None),
        )
        .unwrap();
    assert_eq!(writer.calls.load(Ordering::Relaxed), before, "no copy");
    // Its take's claim over that set, as its own copy, adds nothing and
    // reads nothing (the source here is the bucket, which it never reads).
    let requests = bucket.meter().total();
    copies
        .copy_from(
            ("i/0", Some("logs")),
            at(3, 5),
            Files::Claim(Some(at(3, 5))),
            &[],
            &*bucket,
        )
        .unwrap();
    assert_eq!(bucket.meter().total(), requests, "nothing read");
}
