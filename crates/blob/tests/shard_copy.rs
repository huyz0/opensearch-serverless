//! docs/specs/shard-copy: the relay copier over the emulator as the source
//! and `FsStore` as the local store, and `LocalFirst` reads counted on
//! both meters.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::copy::{Blob, NoPace, PaceClock, RatePace};
use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, CreateOutcome, Emulator, FsStore, LocalFirst,
    RelayCopier, S3Op, ShardCopier, SliceSource, SwapOutcome,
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

fn list(blobs: &[(&'static str, Vec<u8>)]) -> Vec<Blob<'static>> {
    blobs
        .iter()
        .map(|(key, bytes)| Blob::new(key, bytes.len() as u64))
        .collect()
}

#[test]
fn ac1_copies_each_blob_once_and_a_second_copy_makes_no_source_get() {
    let (source, blobs) = seeded();
    let dir = TempDir::new("copy-ac1");
    let local = FsStore::new(dir.path()).unwrap();
    let copier = RelayCopier::new(source.clone(), Arc::new(NoPace));
    let wanted = list(&blobs);

    let report = copier.copy(&wanted, &local, &mut [0u8; BUF]).unwrap();
    let total: u64 = blobs.iter().map(|(_, b)| b.len() as u64).sum();
    assert_eq!((report.copied, report.bytes, report.present), (3, total, 0));
    for (key, bytes) in &blobs {
        assert_eq!(&read_all(&local, key, ByteRange::Full).unwrap(), bytes);
    }
    assert_eq!(source.meter().count(S3Op::Get), 3);
    assert_eq!(
        source.meter().total(),
        3 + 3,
        "three seeding PUTs, three GETs"
    );

    let again = copier.copy(&wanted, &local, &mut [0u8; BUF]).unwrap();
    assert_eq!((again.copied, again.bytes, again.present), (0, 0, 3));
    assert_eq!(source.meter().count(S3Op::Get), 3, "no GET of the source");
}

#[test]
fn ac2_a_local_blob_of_another_length_is_replaced() {
    let (source, blobs) = seeded();
    let dir = TempDir::new("copy-ac2");
    let local = FsStore::new(dir.path()).unwrap();
    local
        .put(
            "seg/a/0",
            &mut SliceSource::new(b"truncated"),
            &mut [0u8; BUF],
        )
        .unwrap();
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let report = copier.copy(&list(&blobs), &local, &mut [0u8; BUF]).unwrap();
    assert_eq!((report.copied, report.present), (3, 0));
    assert_eq!(
        read_all(&local, "seg/a/0", ByteRange::Full).unwrap(),
        blobs[0].1
    );
    assert_eq!(local.meter().count(S3Op::Delete), 1);
}

fn local_first() -> (Arc<Emulator>, Arc<FsStore>, LocalFirst, TempDir) {
    let (source, blobs) = seeded();
    let dir = TempDir::new("copy-lf");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    RelayCopier::new(source.clone(), Arc::new(NoPace))
        .copy(&list(&blobs[..2]), &local, &mut [0u8; BUF])
        .unwrap();
    let store = LocalFirst::new(local.clone(), source.clone(), vec!["seg/".to_owned()]).unwrap();
    (source, local, store, dir)
}

#[test]
fn ac4_a_copied_key_is_served_locally_and_others_from_the_remote() {
    let (source, local, store, _dir) = local_first();
    let remote_before = source.meter().total();

    let got = read_all(&store, "seg/a/0", ByteRange::Full).unwrap();
    assert_eq!(got, body(10_000, 1));
    let ranged = read_all(&store, "seg/a/0", ByteRange::From { start: 5, len: 7 }).unwrap();
    assert_eq!(ranged, body(10_000, 1)[5..12]);
    assert_eq!(source.meter().total(), remote_before, "0 remote requests");
    assert_eq!(local.meter().count(S3Op::Get), 1);
    assert_eq!(local.meter().count(S3Op::GetRange), 1);

    // Not copied: one local probe, then exactly the remote's GET.
    let local_before = local.meter().total();
    let got = read_all(&store, "seg/b/0", ByteRange::Full).unwrap();
    assert_eq!(got, body(3 * BUF, 3));
    assert_eq!(source.meter().total(), remote_before.saturating_add(1));
    assert_eq!(
        source.meter().count(S3Op::Get),
        3,
        "two copies, then this GET"
    );
    assert_eq!(local.meter().total(), local_before.saturating_add(1));

    // Outside the copied prefixes: the local store is never asked.
    source
        .put("meta/m", &mut SliceSource::new(b"m"), &mut [0u8; BUF])
        .unwrap();
    let local_before = local.meter().total();
    assert_eq!(read_all(&store, "meta/m", ByteRange::Full).unwrap(), b"m");
    assert_eq!(local.meter().total(), local_before);
    assert!(std::ptr::eq(store.meter(), source.meter()), "remote meter");
}

#[test]
fn ac4_a_truncated_copy_falls_back_to_the_remote_for_a_range_past_its_end() {
    let (source, local, store, _dir) = local_first();
    local.delete("seg/a/0").unwrap();
    local
        .put("seg/a/0", &mut SliceSource::new(b"short"), &mut [0u8; BUF])
        .unwrap();
    let before = source.meter().total();
    let got = read_all(&store, "seg/a/0", ByteRange::From { start: 100, len: 4 }).unwrap();
    assert_eq!(got, body(10_000, 1)[100..104]);
    assert_eq!(
        source.meter().total(),
        before.saturating_add(1),
        "one remote GET"
    );
    // A range past the real end is still the remote's answer.
    let err = read_all(&store, "seg/a/1", ByteRange::From { start: 9, len: 1 }).unwrap_err();
    assert_eq!(err, BlobError::InvalidRange);
}

#[test]
fn ac4_an_empty_copied_prefix_is_refused() {
    let dir = TempDir::new("copy-lf-empty");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let remote = Arc::new(Emulator::new(1 << 20, 1));
    let made = LocalFirst::new(local, remote, vec!["seg/".to_owned(), String::new()]);
    assert!(matches!(made, Err(BlobError::InvalidArgument(_))));
}

#[test]
fn ac5_a_delete_of_a_copied_key_removes_the_local_copy_too() {
    let (source, local, store, _dir) = local_first();
    store.delete("seg/a/0").unwrap();
    store.delete_many(&["seg/a/1", "seg/b/0"]).unwrap();
    assert!(local.head("seg/a/0").unwrap().is_none());
    assert!(local.head("seg/a/1").unwrap().is_none());
    assert!(source.head("seg/a/0").unwrap().is_none());
    assert_eq!(
        read_all(&store, "seg/a/0", ByteRange::Full).unwrap_err(),
        BlobError::NotFound,
        "a read after a delete never finds the copy"
    );
}

#[test]
fn ac4_a_sink_error_after_local_bytes_is_returned_not_retried_remotely() {
    let (source, _local, store, _dir) = local_first();
    let before = source.meter().total();
    let err = store
        .get(
            "seg/a/0",
            ByteRange::Full,
            &mut [0u8; 16],
            &mut |_: &[u8]| Err(BlobError::Stream("caller stopped")),
        )
        .unwrap_err();
    assert_eq!(err, BlobError::Stream("caller stopped"));
    assert_eq!(source.meter().total(), before);
}

#[test]
fn ac5_writes_registers_deletes_and_listings_reach_only_the_remote() {
    let (source, local, store, _dir) = local_first();
    let mut buf = [0u8; BUF];

    store
        .put("seg/new", &mut SliceSource::new(b"n"), &mut buf)
        .unwrap();
    assert_eq!(
        store
            .create_if_absent("meta/new2", &mut SliceSource::new(b"n"), &mut buf)
            .unwrap(),
        CreateOutcome::Created
    );
    assert_eq!(store.head("seg/a/0").unwrap().map(|m| m.len), Some(10_000));
    assert!(store.age_millis("seg/a/0").unwrap().is_some());
    assert!(local.head("seg/new").unwrap().is_none(), "no write-through");
    let local_before = local.meter().total();
    store.delete_many(&["meta/new2"]).unwrap();
    let mut keys = 0usize;
    // LIST: one page through the remote.
    store
        .list_prefix("seg/", None, 10, &mut |_, _| keys = keys.saturating_add(1))
        .unwrap();
    assert_eq!(keys, 4);
    let mut children = 0usize;
    // LIST: one page through the remote.
    store
        .list_children("seg/", None, 10, &mut |_| {
            children = children.saturating_add(1)
        })
        .unwrap();
    assert_eq!(children, 3);
    let SwapOutcome::Applied(generation) = store.create_register("r", b"v1").unwrap() else {
        panic!("create refused");
    };
    let read = store.read_register("r", &mut [0u8; 64]).unwrap().unwrap();
    assert_eq!(read.generation, generation);
    let SwapOutcome::Applied(next) = store.swap_register("r", generation, b"v2").unwrap() else {
        panic!("swap refused");
    };
    assert!(store.delete_register("r", next).unwrap());
    assert!(source.read_register("r", &mut [0u8; 64]).unwrap().is_none());
    store.validate_key("seg/x").unwrap();

    assert_eq!(local.meter().total(), local_before, "local sees nothing");
    assert!(source.head("meta/new2").unwrap().is_none());
    assert!(source.head("seg/new").unwrap().is_some());
    assert_eq!(store.local().meter().total(), local_before);
    assert!(std::ptr::eq(store.remote().meter(), source.meter()));
}

#[derive(Default)]
struct FakeClock {
    now: Mutex<Duration>,
    slept: Mutex<Duration>,
    // The time each chunk was charged, against the bytes sent before it.
    charges: Mutex<Vec<Duration>>,
}

struct Clock(Arc<FakeClock>);

impl PaceClock for Clock {
    fn now(&self) -> Duration {
        let now = *self.0.now.lock().unwrap();
        self.0.charges.lock().unwrap().push(now);
        now
    }

    fn sleep(&self, d: Duration) {
        let mut now = self.0.now.lock().unwrap();
        *now = now.saturating_add(d);
        drop(now);
        let mut slept = self.0.slept.lock().unwrap();
        *slept = slept.saturating_add(d);
    }
}

#[test]
fn ac6_a_paced_copy_waits_for_its_bytes_and_never_sends_early() {
    let blobs = vec![("seg/p/0", body(10 * BUF, 9))];
    let source = source_with(&blobs);
    let dir = TempDir::new("copy-ac6");
    let local = FsStore::new(dir.path()).unwrap();
    let clock = Arc::new(FakeClock::default());
    let rate = BUF as u64; // one chunk a second
    let copier = RelayCopier::new(source, Arc::new(RatePace::new(rate, Clock(clock.clone()))));
    copier.copy(&list(&blobs), &local, &mut [0u8; BUF]).unwrap();

    let slept = *clock.slept.lock().unwrap();
    // B / R - one chunk = 10 - 1 seconds at least.
    assert!(slept >= Duration::from_secs(9), "slept {slept:?}");
    // Chunk k (from 0) is charged no earlier than k seconds after the first.
    let charges = clock.charges.lock().unwrap();
    assert_eq!(charges.len(), 10);
    for (k, at) in charges.iter().enumerate() {
        assert!(
            *at >= Duration::from_secs(k as u64),
            "chunk {k} at {at:?} came early"
        );
    }
}
