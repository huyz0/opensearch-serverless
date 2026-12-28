//! docs/specs/extent-copy: the copier's extent paths: a copy of part of a
//! blob, an empty blob, a source sending more than the extent, and a full
//! index.

use std::sync::Arc;

use oss_blob::copy::{Blob, NoPace, local_key};
use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, ChunkSource, CreateOutcome, Emulator,
    FsStore, GetOutcome, ListPage, Meter, ObjectMeta, RegisterRead, RelayCopier, ShardCopier,
    SliceSource, SwapOutcome,
};
use oss_testkit::TempDir;

const BUF: usize = 4096;

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn source_with(blobs: &[(&str, Vec<u8>)]) -> Arc<Emulator> {
    let source = Arc::new(Emulator::new(64 << 20, 7));
    for (key, bytes) in blobs {
        source
            .put(key, &mut SliceSource::new(bytes), &mut [0u8; BUF])
            .unwrap();
    }
    source
}

fn read_all(store: &dyn BlobStore, key: &str, range: ByteRange) -> BlobResult<Vec<u8>> {
    let mut out = Vec::new();
    store.get(key, range, &mut [0u8; BUF], &mut |c: &[u8]| {
        out.extend_from_slice(c);
        Ok(())
    })?;
    Ok(out)
}

fn seeded() -> (Arc<Emulator>, Vec<(&'static str, Vec<u8>)>) {
    let blobs = vec![
        ("seg/a/0", body(10_000, 1)),
        ("seg/a/1", body(1, 2)),
        ("seg/b/0", body(3 * BUF, 3)),
    ];
    (source_with(&blobs), blobs)
}

#[test]
fn ac3_an_extent_shorter_than_its_blob_copies_only_its_own_bytes() {
    let (source, blobs) = seeded();
    let dir = TempDir::new("copy-long");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let report = copier
        .copy(&[Blob::extent("seg/b/0", 7, 5)], &local, &mut [0u8; BUF])
        .unwrap();
    assert_eq!((report.copied, report.bytes), (1, 5));
    assert_eq!(
        read_all(&local, &local_key("seg/b/0", 7, 5), ByteRange::Full).unwrap(),
        blobs[2].1[7..12]
    );
}

#[test]
fn ac1_a_zero_length_blob_is_copied() {
    let source = source_with(&[("seg/e/0", Vec::new())]);
    let dir = TempDir::new("copy-empty");
    let local = FsStore::new(dir.path()).unwrap();
    let report = RelayCopier::new(source, Arc::new(NoPace))
        .copy(&[Blob::new("seg/e/0", 0)], &local, &mut [0u8; BUF])
        .unwrap();
    assert_eq!((report.copied, report.bytes), (1, 0));
    assert_eq!(
        local
            .head(&local_key("seg/e/0", 0, 0))
            .unwrap()
            .map(|m| m.len),
        Some(0)
    );
}

/// A source that ignores the range asked and sends the whole blob.
struct Ignoring(Arc<Emulator>);

impl BlobStore for Ignoring {
    fn meter(&self) -> &Meter {
        self.0.meter()
    }

    fn get(
        &self,
        key: &str,
        _range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        self.0.get(key, ByteRange::Full, buf, sink)
    }

    fn put(&self, _: &str, _: &mut dyn ChunkSource, _: &mut [u8]) -> BlobResult<()> {
        Err(BlobError::Denied)
    }

    fn create_if_absent(
        &self,
        _: &str,
        _: &mut dyn ChunkSource,
        _: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        Err(BlobError::Denied)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        self.0.head(key)
    }

    fn delete(&self, _: &str) -> BlobResult<()> {
        Err(BlobError::Denied)
    }

    // LIST: refused by the test double, never issued.
    fn list_prefix(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        Err(BlobError::Denied)
    }

    // LIST: refused by the test double, never issued.
    fn list_children(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        Err(BlobError::Denied)
    }

    fn read_register(&self, _: &str, _: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        Err(BlobError::Denied)
    }

    fn swap_register(&self, _: &str, _: u64, _: &[u8]) -> BlobResult<SwapOutcome> {
        Err(BlobError::Denied)
    }

    fn create_register(&self, _: &str, _: &[u8]) -> BlobResult<SwapOutcome> {
        Err(BlobError::Denied)
    }

    fn delete_register(&self, _: &str, _: u64) -> BlobResult<bool> {
        Err(BlobError::Denied)
    }
}

#[test]
fn ac3_a_source_sending_more_than_the_extent_is_refused_and_leaves_nothing() {
    let (source, _) = seeded();
    let dir = TempDir::new("copy-ignoring");
    let local = FsStore::new(dir.path()).unwrap();
    let extents = Arc::new(oss_blob::copy::Extents::new(4));
    let err = RelayCopier::new(Arc::new(Ignoring(source)), Arc::new(NoPace))
        .with_extents(extents.clone())
        .copy(&[Blob::extent("seg/b/0", 7, 5)], &local, &mut [0u8; BUF])
        .unwrap_err();
    assert!(matches!(err, BlobError::InvalidArgument(_)), "{err:?}");
    assert!(local.head(&local_key("seg/b/0", 7, 5)).unwrap().is_none());
    assert!(extents.is_empty(), "the index slot is given back");
}

#[test]
fn ac3_a_full_index_refuses_before_any_request() {
    let (source, _) = seeded();
    let dir = TempDir::new("copy-full-index");
    let local = FsStore::new(dir.path()).unwrap();
    let extents = Arc::new(oss_blob::copy::Extents::new(1));
    extents.hold("other", 0, 1).unwrap();
    let before = source.meter().total();
    let err = RelayCopier::new(source.clone(), Arc::new(NoPace))
        .with_extents(extents)
        .copy(&[Blob::new("seg/a/1", 1)], &local, &mut [0u8; BUF])
        .unwrap_err();
    assert_eq!(err, BlobError::CapacityExceeded);
    assert_eq!(source.meter().total(), before, "no GET");
    assert!(
        local.head(&local_key("seg/a/1", 0, 1)).unwrap().is_none(),
        "no orphan file"
    );
}

#[test]
fn staged_files_a_crash_left_are_cleared_and_nothing_else() {
    let dir = TempDir::new("copy-staged");
    let local = FsStore::new(dir.path()).unwrap();
    local
        .put("seg/a/0", &mut SliceSource::new(b"kept"), &mut [0u8; BUF])
        .unwrap();
    let reserved = ".opensearch-register-locks#";
    for (sub, name) in [
        ("", "pending-1"),
        ("seg/a", "pending-2"),
        ("seg/a", "a-lock"),
    ] {
        let at = dir.path().join(sub).join(reserved);
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join(name), b"partial").unwrap();
    }
    assert_eq!(local.clear_staged().unwrap(), 2);
    assert_eq!(local.clear_staged().unwrap(), 0);
    assert!(
        dir.path()
            .join("seg/a")
            .join(reserved)
            .join("a-lock")
            .exists()
    );
    assert_eq!(
        read_all(&local, "seg/a/0", ByteRange::Full).unwrap(),
        b"kept"
    );
}
