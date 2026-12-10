//! docs/specs/ebs-cost-meter AC-4: the disk work of the filesystem
//! store's objects: a put is one write of its bytes, a file sync and a
//! directory sync; a ranged read one read of its bytes.

use oss_blob::fs::{DiskCount, EBS_IO_BYTES};
use oss_blob::{BlobStore, ByteRange, CreateOutcome, SliceSource};

use super::{get_all, put, store};

// docs/specs/ebs-cost-meter AC-4
#[test]
fn puts_creates_reads_and_syncs_count_their_disk_work() {
    let (store, _dir) = store("fs-disk");
    // The key's directories made first, so their syncs are not in the count.
    put(&store, "a/b/first", b"x");
    let before = store.disk();
    let big = vec![3u8; usize::try_from(EBS_IO_BYTES).unwrap() + 10];
    put(&store, "a/b/big", &big);
    let outcome = store
        .create_if_absent("a/b/new", &mut SliceSource::new(b"hello"), &mut [0u8; 64])
        .unwrap();
    assert_eq!(outcome, CreateOutcome::Created);
    let streamed = store
        .create_streamed("a/b/streamed", 4, &mut |w| {
            w.write_all(b"four")
                .map_err(|_| oss_blob::BlobError::Unavailable)
        })
        .unwrap();
    assert_eq!(streamed, CreateOutcome::Created);
    let range = ByteRange::From {
        start: 100,
        len: 1_000,
    };
    assert_eq!(get_all(&store, "a/b/big", range).unwrap().len(), 1_000);
    store.sync("a/b/first").unwrap();
    let written = big.len() as u64 + 5 + 4;
    assert_eq!(
        store.disk().since(&before),
        DiskCount {
            writes: 3,
            write_bytes: written,
            // 2 for the object past 256 KiB, 1 each for the small ones.
            write_ios: 4,
            reads: 1,
            read_bytes: 1_000,
            read_ios: 1,
            // Each object's file, and the file synced on its own.
            syncs: 4,
            dir_syncs: 4,
        }
    );
    let got = store.disk().since(&before);
    assert_eq!((got.optimistic_ops(), got.pessimistic_ops()), (5, 13));
    // A taken key writes nothing more: no body, no sync.
    let again = store.disk();
    let taken = store
        .create_if_absent("a/b/new", &mut SliceSource::new(b"other"), &mut [0u8; 64])
        .unwrap();
    assert_eq!(taken, CreateOutcome::AlreadyExists);
    assert_eq!(store.disk(), again);
}
