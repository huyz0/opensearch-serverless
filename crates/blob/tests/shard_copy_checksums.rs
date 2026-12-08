//! docs/specs/ebs-extent-checksums AC-1 to AC-4: a copy of an extent that
//! names its files checks each one against its own Lucene footer.

use std::sync::Arc;

use oss_blob::copy::{Blob, Extents, NoPace, local_key, lucene_file};
use oss_blob::{BlobError, BlobStore, Emulator, FsStore, RelayCopier, ShardCopier, SliceSource};
use oss_testkit::TempDir;

const BUF: usize = 4096;

/// Three Lucene files back to back in one pack, after 100 bytes of another
/// shard's, and their lengths.
fn pack() -> (Vec<u8>, [u64; 3]) {
    let files = [
        lucene_file(b"segment info"),
        lucene_file(&[9_u8; 10_000]),
        lucene_file(b"compound entries"),
    ];
    let lens = files.each_ref().map(|f| f.len() as u64);
    (
        ([vec![1_u8; 100]].concat().into_iter())
            .chain(files.concat())
            .collect(),
        lens,
    )
}

fn source(bytes: &[u8]) -> Arc<Emulator> {
    let source = Arc::new(Emulator::new(64 << 20, 7));
    source
        .put(
            "packs/n/e=1/0",
            &mut SliceSource::new(bytes),
            &mut [0u8; BUF],
        )
        .unwrap();
    source
}

// docs/specs/ebs-extent-checksums AC-1, AC-2
#[test]
fn a_run_of_files_is_checked_file_by_file() {
    let (bytes, lens) = pack();
    let len: u64 = lens.iter().sum();
    let dir = TempDir::new("copy-checked");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source(&bytes), Arc::new(NoPace));
    let report = copier
        .copy(
            &[Blob::files("packs/n/e=1/0", 100, len, &lens)],
            &local,
            &mut [0u8; BUF],
        )
        .unwrap();
    assert_eq!((report.copied, report.bytes), (1, len));
    assert!(
        local
            .head(&local_key("packs/n/e=1/0", 100, len))
            .unwrap()
            .is_some()
    );
}

// docs/specs/ebs-extent-checksums AC-2
#[test]
fn a_flip_in_a_middle_file_or_a_crc_leaves_nothing_and_gives_the_slot_back() {
    let (bytes, lens) = pack();
    let len: u64 = lens.iter().sum();
    let middle = 100 + lens[0] as usize + 5_000;
    let crc = 100 + len as usize - 1;
    for at in [middle, crc, 100 + lens[0] as usize - 16] {
        let mut bad = bytes.clone();
        bad[at] ^= 0x10;
        let dir = TempDir::new("copy-corrupt");
        let local = FsStore::new(dir.path()).unwrap();
        let extents = Arc::new(Extents::new(1));
        let copier =
            RelayCopier::new(source(&bad), Arc::new(NoPace)).with_extents(Arc::clone(&extents));
        let err = copier
            .copy(
                &[Blob::files("packs/n/e=1/0", 100, len, &lens)],
                &local,
                &mut [0u8; BUF],
            )
            .unwrap_err();
        assert!(matches!(err, BlobError::Corrupt(_)), "byte {at}: {err:?}");
        let key = local_key("packs/n/e=1/0", 100, len);
        assert_eq!(local.head(&key).unwrap(), None, "byte {at}: no file left");
        assert!(extents.covering("packs/n/e=1/0", 100, len).is_none());
        assert!(extents.hold("a", 0, 1).is_ok(), "the slot was given back");
    }
}

// docs/specs/ebs-extent-checksums AC-3
#[test]
fn a_file_with_no_footer_is_refused_and_an_empty_one_copies() {
    let plain = vec![5_u8; 64];
    let dir = TempDir::new("copy-no-footer");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source(&plain), Arc::new(NoPace));
    let err = copier
        .copy(
            &[Blob::files("packs/n/e=1/0", 0, 64, &[64])],
            &local,
            &mut [0u8; BUF],
        )
        .unwrap_err();
    assert!(matches!(err, BlobError::Corrupt(_)), "{err:?}");
    let short = copier
        .copy(
            &[Blob::files("packs/n/e=1/0", 0, 10, &[10])],
            &local,
            &mut [0u8; BUF],
        )
        .unwrap_err();
    assert!(matches!(short, BlobError::Corrupt(_)), "{short:?}");
    let empty = copier
        .copy(
            &[Blob::files("packs/n/e=1/0", 0, 0, &[0])],
            &local,
            &mut [0u8; BUF],
        )
        .unwrap();
    assert_eq!(empty.copied, 1);
}

// docs/specs/ebs-extent-checksums AC-4
#[test]
fn an_extent_that_names_no_files_copies_unchecked() {
    let plain = vec![5_u8; 64];
    let dir = TempDir::new("copy-unchecked");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source(&plain), Arc::new(NoPace));
    let report = copier
        .copy(
            &[Blob::extent("packs/n/e=1/0", 0, 64)],
            &local,
            &mut [0u8; BUF],
        )
        .unwrap();
    assert_eq!(report.copied, 1);
}
