//! docs/specs/shard-copy: the copier's failure paths, kept apart from the
//! happy paths in `shard_copy.rs`: a source that fails mid-blob, sends too
//! little or too much, a copy that loses the race for its key, and the
//! streamed create's refusals.

use std::sync::{Arc, Mutex};

use oss_blob::copy::{Blob, NoPace};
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

/// A source that fails a GET after its first chunk, until healed.
struct Failing {
    inner: Arc<Emulator>,
    broken: Mutex<bool>,
}

impl BlobStore for Failing {
    fn meter(&self) -> &Meter {
        self.inner.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let broken = *self.broken.lock().unwrap();
        let mut chunks = 0u32;
        self.inner.get(key, range, buf, &mut |c: &[u8]| {
            chunks = chunks.saturating_add(1);
            if broken && chunks > 1 {
                return Err(BlobError::Unavailable);
            }
            sink.accept(c)
        })
    }

    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        self.inner.put(key, body, buf)
    }

    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        self.inner.create_if_absent(key, body, buf)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        self.inner.head(key)
    }

    fn delete(&self, key: &str) -> BlobResult<()> {
        self.inner.delete(key)
    }

    // LIST: test double, forwarded.
    fn list_prefix(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: test double, forwarded.
        self.inner.list_prefix(prefix, start_after, max_keys, visit)
    }

    // LIST: test double, forwarded.
    fn list_children(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_children: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        self.inner
            .list_children(prefix, start_after, max_children, visit)
    }

    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.inner.read_register(key, buf)
    }

    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.swap_register(key, expected, value)
    }

    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.create_register(key, value)
    }

    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete_register(key, expected)
    }
}

#[test]
fn ac3_a_mid_blob_source_error_leaves_no_local_object_and_a_retry_completes() {
    let (inner, blobs) = seeded();
    let source = Arc::new(Failing {
        inner,
        broken: Mutex::new(true),
    });
    let dir = TempDir::new("copy-ac3");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source.clone(), Arc::new(NoPace));
    // seg/b/0 spans three chunks; the first blob of one chunk copies.
    let wanted = [
        Blob::new("seg/a/1", 1),
        Blob::new("seg/b/0", blobs[2].1.len() as u64),
    ];
    let err = copier.copy(&wanted, &local, &mut [0u8; BUF]).unwrap_err();
    assert_eq!(err, BlobError::Unavailable);
    assert!(
        local.head("seg/a/1").unwrap().is_some(),
        "earlier blob stays"
    );
    assert!(
        local.head("seg/b/0").unwrap().is_none(),
        "no partial object"
    );

    *source.broken.lock().unwrap() = false;
    let report = copier.copy(&wanted, &local, &mut [0u8; BUF]).unwrap();
    assert_eq!((report.copied, report.present), (1, 1));
    assert_eq!(
        read_all(&local, "seg/b/0", ByteRange::Full).unwrap(),
        blobs[2].1
    );
}

#[test]
fn ac3_a_source_shorter_than_declared_leaves_no_local_object() {
    let (source, _) = seeded();
    let dir = TempDir::new("copy-ac3-len");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let wrong = [Blob::new("seg/a/0", 10_001)];
    let err = copier.copy(&wrong, &local, &mut [0u8; BUF]).unwrap_err();
    assert!(matches!(err, BlobError::InvalidArgument(_)), "{err:?}");
    assert!(local.head("seg/a/0").unwrap().is_none());
}

#[test]
fn ac3_a_missing_source_blob_is_not_found_and_copies_nothing() {
    let (source, _) = seeded();
    let dir = TempDir::new("copy-ac3-missing");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let gone = [Blob::new("seg/z/0", 5)];
    let err = copier.copy(&gone, &local, &mut [0u8; BUF]).unwrap_err();
    assert_eq!(err, BlobError::NotFound);
    assert!(local.head("seg/z/0").unwrap().is_none());
}

/// A source that, before its GET streams, lets another copy of the same
/// key land locally, so this copy's conditional create loses the race.
struct Racing {
    inner: Arc<Emulator>,
    rival: Arc<FsStore>,
}

impl Racing {
    fn rival_lands(&self, key: &str) {
        let bytes = read_all(&*self.inner, key, ByteRange::Full).unwrap();
        self.rival
            .put(key, &mut SliceSource::new(&bytes), &mut [0u8; BUF])
            .unwrap();
    }
}

#[test]
fn ac1_a_copy_that_loses_the_race_for_its_key_counts_the_blob_present() {
    let (inner, blobs) = seeded();
    let dir = TempDir::new("copy-race");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let racing = Racing {
        inner: inner.clone(),
        rival: local.clone(),
    };
    let wanted = [Blob::new("seg/b/0", blobs[2].1.len() as u64)];
    let mut fill_calls = 0u32;
    let outcome = local
        .create_streamed(wanted[0].key, wanted[0].len, &mut |w| {
            fill_calls = fill_calls.saturating_add(1);
            racing.rival_lands("seg/b/0");
            inner.get(
                "seg/b/0",
                ByteRange::Full,
                &mut [0u8; BUF],
                &mut |c: &[u8]| w.write_all(c).map_err(|_| BlobError::Stream("write")),
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(outcome, CreateOutcome::AlreadyExists);
    assert_eq!(fill_calls, 1);
    assert_eq!(local.meter().errors(), 1, "the lost create is an error");
    assert_eq!(
        read_all(&*local, "seg/b/0", ByteRange::Full).unwrap(),
        blobs[2].1
    );

    // The copier counts a lost race as present, not copied.
    let report = RelayCopier::new(Arc::new(RaceSource(racing)), Arc::new(NoPace))
        .copy(&[Blob::new("seg/a/0", 10_000)], &local, &mut [0u8; BUF])
        .unwrap();
    assert_eq!((report.copied, report.present, report.bytes), (0, 1, 0));
}

/// [`Racing`] as a store: each GET lets the rival land first.
struct RaceSource(Racing);

impl BlobStore for RaceSource {
    fn meter(&self) -> &Meter {
        self.0.inner.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        self.0.rival_lands(key);
        self.0.inner.get(key, range, buf, sink)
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
        self.0.inner.head(key)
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
fn ac3_a_streamed_create_refuses_a_taken_key_an_overlong_body_and_a_fill_error() {
    let dir = TempDir::new("copy-streamed");
    let local = FsStore::new(dir.path()).unwrap();
    local
        .put("seg/t", &mut SliceSource::new(b"held"), &mut [0u8; BUF])
        .unwrap();
    let mut called = false;
    let taken = local
        .create_streamed("seg/t", 4, &mut |_| {
            called = true;
            Ok(())
        })
        .unwrap();
    assert_eq!(taken, CreateOutcome::AlreadyExists);
    assert!(!called, "a taken key streams nothing");

    let long = local
        .create_streamed("seg/long", 3, &mut |w| {
            w.write_all(b"four").map_err(|_| BlobError::Stream("write"))
        })
        .unwrap_err();
    assert_eq!(long, BlobError::Stream("write"));
    assert!(local.head("seg/long").unwrap().is_none());

    let failed = local
        .create_streamed("seg/fail", 3, &mut |w| {
            w.write_all(b"ab").map_err(|_| BlobError::Stream("write"))?;
            Err(BlobError::Unavailable)
        })
        .unwrap_err();
    assert_eq!(failed, BlobError::Unavailable);
    assert!(local.head("seg/fail").unwrap().is_none());
    assert!(local.create_streamed("", 0, &mut |_| Ok(())).is_err());
}

#[test]
fn ac3_a_source_longer_than_declared_is_refused_before_it_fills_the_disk() {
    let (source, _) = seeded();
    let dir = TempDir::new("copy-long");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let err = copier
        .copy(&[Blob::new("seg/b/0", 5)], &local, &mut [0u8; BUF])
        .unwrap_err();
    assert!(matches!(err, BlobError::InvalidArgument(_)), "{err:?}");
    assert!(local.head("seg/b/0").unwrap().is_none());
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
    assert_eq!(local.head("seg/e/0").unwrap().map(|m| m.len), Some(0));
}
