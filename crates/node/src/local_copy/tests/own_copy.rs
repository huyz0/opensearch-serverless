//! docs/specs/ebs-accept AC-6: the writer's own copy is read from the
//! source it is handed (its directory), pinned and on disk, with no request
//! to the object store and nothing counted as the holder's fetches.

// ARITH: test request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_blob::copy::local_key;
use oss_blob::{BlobStore, FsStore};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{body, extents_dir, read, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};

#[test]
fn the_writers_own_copy_is_read_from_its_source_with_no_request() {
    let bucket = s3();
    // The writer's directory: the same bytes, somewhere else.
    let directory = s3();
    let dir = TempDir::new("own-copy");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let files = [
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
    ];
    let (before, read_before) = (bucket.meter().total(), directory.meter().total());
    let key = CommitKey {
        term: 1,
        generation: 5,
    };
    copies
        .copy_from(("i/0", None), key, Files::Whole, &files, &*directory)
        .unwrap();
    assert_eq!(bucket.meter().total(), before, "no object-store request");
    assert_eq!(
        directory.meter().total() - read_before,
        2,
        "one ranged read an extent"
    );
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    for f in &files {
        assert!(
            local
                .head(&local_key(&f.key, f.offset, f.len))
                .unwrap()
                .is_some(),
            "{} on disk",
            f.key
        );
    }
    let fetched = copies.holder_copies();
    assert_eq!((fetched.gets, fetched.runs, fetched.bytes), (0, 0, 0));
    let store = copies.reader_store(Arc::clone(&bucket) as Arc<dyn BlobStore>);
    assert_eq!(
        read(&*store, "pack/p", 1_500, 100),
        body(30_000, 2)[1_500..1_600]
    );
    assert_eq!(bucket.meter().total(), before, "read from disk");
}

// docs/specs/ebs-accept EA-iii design D1
#[test]
fn a_base_the_writers_directory_does_not_hold_is_refused_and_never_read_from_the_bucket() {
    let bucket = s3();
    // A writer whose directory holds only what it wrote, and no copy of an
    // older base on disk.
    let directory = Arc::new(oss_blob::Emulator::new(64 << 20, 7));
    directory
        .put(
            "seg/a",
            &mut oss_blob::SliceSource::new(&body(10_000, 1)),
            &mut [0u8; 4096],
        )
        .unwrap();
    let dir = TempDir::new("own-copy-base");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let files = [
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
    ];
    let before = bucket.meter().total();
    let key = CommitKey {
        term: 2,
        generation: 1,
    };
    let copied = copies.copy_from(("i/0", None), key, Files::Whole, &files, &*directory);
    assert!(matches!(copied, Err(CopyFailure::Failed)), "{copied:?}");
    assert_eq!(
        bucket.meter().total(),
        before,
        "nothing read from the bucket"
    );
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        local
            .head(&local_key("pack/p", 1_000, 2_000))
            .unwrap()
            .is_none(),
        "the base the directory lacks is not on disk"
    );
}

#[test]
fn the_writers_increment_over_its_own_set_reads_no_bucket_and_its_release_keeps_the_new_set() {
    let bucket = s3();
    let directory = s3();
    let dir = TempDir::new("own-copy-over");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let seg = CopyFile {
        key: "seg/a".to_owned(),
        offset: 0,
        len: 10_000,
    };
    let pack = CopyFile {
        key: "pack/p".to_owned(),
        offset: 1_000,
        len: 2_000,
    };
    let (first, second) = (
        CommitKey {
            term: 1,
            generation: 5,
        },
        CommitKey {
            term: 1,
            generation: 6,
        },
    );
    let before = bucket.meter().total();
    copies
        .copy_from(
            ("i/0", None),
            first,
            Files::Whole,
            std::slice::from_ref(&seg),
            &*directory,
        )
        .unwrap();
    let read = directory.meter().total();
    copies
        .copy_from(
            ("i/0", None),
            second,
            Files::Over(first),
            &[pack],
            &*directory,
        )
        .unwrap();
    assert_eq!(
        directory.meter().total() - read,
        1,
        "only the new file read"
    );
    assert_eq!(bucket.meter().total(), before);
    let pins = |k: CommitKey| copies.shared.pins.lock().unwrap().keeps("i/0", k);
    assert!(pins(first) && pins(second));
    let sets = copies.shared.pins.lock().unwrap().by_shard["i/0"]
        .pins
        .clone();
    assert_eq!(sets.set(second).map(|s| s.len()), Some(2), "base and new");
    copies.release("i/0", second.generation).unwrap();
    assert!(!pins(first) && pins(second), "only the published set kept");
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        local
            .head(&local_key(&seg.key, seg.offset, seg.len))
            .unwrap()
            .is_some()
    );
}
