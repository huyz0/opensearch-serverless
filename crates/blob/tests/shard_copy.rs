//! docs/specs/shard-copy: the relay copier over the emulator as the source
//! and `FsStore` as the local store, and `LocalFirst` reads counted on
//! both meters.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::copy::{Blob, Extents, NoPace, PaceClock, RatePace, local_key, plan};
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
        let held = local_key(key, 0, bytes.len() as u64);
        assert_eq!(&read_all(&local, &held, ByteRange::Full).unwrap(), bytes);
    }
    assert_eq!(source.meter().count(S3Op::GetRange), 3);
    assert_eq!(
        source.meter().total(),
        3 + 3,
        "three seeding PUTs, three GETs"
    );

    let again = copier.copy(&wanted, &local, &mut [0u8; BUF]).unwrap();
    assert_eq!((again.copied, again.bytes, again.present), (0, 0, 3));
    assert_eq!(
        source.meter().count(S3Op::GetRange),
        3,
        "no GET of the source"
    );
}

#[test]
fn ac2_a_local_blob_of_another_length_is_replaced() {
    let (source, blobs) = seeded();
    let dir = TempDir::new("copy-ac2");
    let local = FsStore::new(dir.path()).unwrap();
    local
        .put(
            &local_key("seg/a/0", 0, 10_000),
            &mut SliceSource::new(b"truncated"),
            &mut [0u8; BUF],
        )
        .unwrap();
    let copier = RelayCopier::new(source, Arc::new(NoPace));
    let report = copier.copy(&list(&blobs), &local, &mut [0u8; BUF]).unwrap();
    assert_eq!((report.copied, report.present), (3, 0));
    assert_eq!(
        read_all(&local, &local_key("seg/a/0", 0, 10_000), ByteRange::Full).unwrap(),
        blobs[0].1
    );
    assert_eq!(local.meter().count(S3Op::Delete), 1);
}

fn local_first() -> (Arc<Emulator>, Arc<FsStore>, LocalFirst, TempDir) {
    let (source, blobs) = seeded();
    let dir = TempDir::new("copy-lf");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let extents = Arc::new(Extents::new(64));
    // seg/a/0 held as two extents, 0..4,000 and 6,000..10,000; seg/a/1 whole.
    let wanted = [
        Blob::extent("seg/a/0", 0, 4_000),
        Blob::extent("seg/a/0", 6_000, 4_000),
        Blob::new("seg/a/1", blobs[1].1.len() as u64),
    ];
    RelayCopier::new(source.clone(), Arc::new(NoPace))
        .with_extents(extents.clone())
        .copy(&wanted, &local, &mut [0u8; BUF])
        .unwrap();
    let store = LocalFirst::new(local.clone(), source.clone(), extents);
    (source, local, store, dir)
}

#[test]
fn ac4_a_range_inside_an_extent_is_served_locally_and_others_from_the_remote() {
    let (source, local, store, _dir) = local_first();
    let a = body(10_000, 1);
    assert_eq!(store.extents().len(), 3);
    let remote_before = source.meter().total();

    let inside = read_all(&store, "seg/a/0", ByteRange::From { start: 5, len: 7 }).unwrap();
    assert_eq!(inside, a[5..12]);
    let whole = read_all(
        &store,
        "seg/a/0",
        ByteRange::From {
            start: 6_000,
            len: 4_000,
        },
    )
    .unwrap();
    assert_eq!(whole, a[6_000..]);
    let shifted = read_all(
        &store,
        "seg/a/0",
        ByteRange::From {
            start: 9_000,
            len: 500,
        },
    )
    .unwrap();
    assert_eq!(shifted, a[9_000..9_500]);
    assert_eq!(source.meter().total(), remote_before, "0 remote requests");
    assert_eq!(local.meter().count(S3Op::GetRange), 3);

    // Crossing an edge, in the gap, a whole GET, an unheld key: the
    // remote's requests exactly, and the local store is not asked.
    let local_before = local.meter().total();
    let cross = read_all(
        &store,
        "seg/a/0",
        ByteRange::From {
            start: 3_990,
            len: 20,
        },
    )
    .unwrap();
    assert_eq!(cross, a[3_990..4_010]);
    let gap = read_all(
        &store,
        "seg/a/0",
        ByteRange::From {
            start: 5_000,
            len: 10,
        },
    )
    .unwrap();
    assert_eq!(gap, a[5_000..5_010]);
    assert_eq!(read_all(&store, "seg/a/0", ByteRange::Full).unwrap(), a);
    assert_eq!(
        read_all(&store, "seg/b/0", ByteRange::Full).unwrap(),
        body(3 * BUF, 3)
    );
    assert_eq!(source.meter().total(), remote_before.saturating_add(4));
    assert_eq!(
        local.meter().total(),
        local_before,
        "unheld ranges never probe locally"
    );
    assert!(std::ptr::eq(store.meter(), source.meter()), "remote meter");
}

#[test]
fn ac4_a_copy_of_a_shared_blob_holds_only_the_named_bytes() {
    // A pack holding three shards' segments; this shard's files name two
    // runs of it.
    let pack = body(30_000, 5);
    let source = source_with(&[("packs/n/e=1/0", pack.clone())]);
    let files = [
        ("packs/n/e=1/0", 1_000u64, 500u64),
        ("packs/n/e=1/0", 1_500, 1_500),
        ("packs/n/e=1/0", 20_000, 2_000),
    ];
    let extents = plan(&mut files.into_iter());
    let dir = TempDir::new("copy-pack");
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let report = RelayCopier::new(source.clone(), Arc::new(NoPace))
        .copy(&extents, &local, &mut [0u8; BUF])
        .unwrap();
    assert_eq!(
        (report.copied, report.bytes),
        (2, 4_000),
        "only this shard's bytes"
    );
    assert_eq!(source.meter().count(S3Op::GetRange), 2, "one GET an extent");
    assert_eq!(
        source.meter().total(),
        1 + 2,
        "the seeding PUT and two GETs: no HEAD, no LIST"
    );
    assert_eq!(
        read_all(
            &*local,
            &local_key("packs/n/e=1/0", 20_000, 2_000),
            ByteRange::Full
        )
        .unwrap(),
        pack[20_000..22_000]
    );
}

#[test]
fn ac4_a_copy_of_the_wrong_length_is_dropped_before_a_byte_is_served() {
    let (source, local, store, _dir) = local_first();
    let held = local_key("seg/a/0", 6_000, 4_000);
    local.delete(&held).unwrap();
    local
        .put(&held, &mut SliceSource::new(b"short"), &mut [0u8; BUF])
        .unwrap();
    let before = source.meter().total();
    let mut first_chunk = None;
    store
        .get(
            "seg/a/0",
            ByteRange::From {
                start: 6_000,
                len: 2,
            },
            &mut [0u8; BUF],
            &mut |c: &[u8]| {
                first_chunk.get_or_insert_with(|| c.to_vec());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        first_chunk.unwrap(),
        body(10_000, 1)[6_000..6_002],
        "never the short copy's bytes"
    );
    assert_eq!(
        source.meter().total(),
        before.saturating_add(1),
        "one remote GET"
    );
    assert!(
        local.head(&held).unwrap().is_none(),
        "the short copy is deleted"
    );
    assert_eq!(store.extents().covering("seg/a/0", 6_000, 2), None);
    let got = read_all(
        &store,
        "seg/a/0",
        ByteRange::From {
            start: 6_100,
            len: 4,
        },
    )
    .unwrap();
    assert_eq!(got, body(10_000, 1)[6_100..6_104]);
}

#[test]
fn ac5_a_delete_of_a_copied_key_removes_its_local_extents_too() {
    let (source, local, store, _dir) = local_first();
    store.delete("seg/a/0").unwrap();
    store.delete_many(&["seg/a/1", "seg/b/0"]).unwrap();
    assert!(
        local
            .head(&local_key("seg/a/0", 0, 4_000))
            .unwrap()
            .is_none()
    );
    assert!(
        local
            .head(&local_key("seg/a/0", 6_000, 4_000))
            .unwrap()
            .is_none()
    );
    assert!(local.head(&local_key("seg/a/1", 0, 1)).unwrap().is_none());
    assert!(store.extents().is_empty());
    assert!(source.head("seg/a/0").unwrap().is_none());
    assert_eq!(
        read_all(&store, "seg/a/0", ByteRange::From { start: 0, len: 5 }).unwrap_err(),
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
            ByteRange::From { start: 0, len: 100 },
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
    assert!(
        local.head(&local_key("seg/new", 0, 1)).unwrap().is_none(),
        "no write-through"
    );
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
    // The time each chunk was charged, against the bytes sent before it:
    // the first clock read of each charge (a charge sleeps in slices and
    // reads the clock again after each).
    charges: Mutex<Vec<Duration>>,
    charging: std::sync::atomic::AtomicBool,
}

/// Marks the start of each charge for the clock to record.
struct Marked(RatePace<Clock>, Arc<FakeClock>);

impl oss_blob::copy::Pace for Marked {
    fn charge(&self, bytes: u64) {
        self.1
            .charging
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.charge(bytes);
    }
}

struct Clock(Arc<FakeClock>);

impl PaceClock for Clock {
    fn now(&self) -> Duration {
        let now = *self.0.now.lock().unwrap();
        if self
            .0
            .charging
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.0.charges.lock().unwrap().push(now);
        }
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
    let pace = Marked(RatePace::new(rate, Clock(clock.clone())), clock.clone());
    let copier = RelayCopier::new(source, Arc::new(pace));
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
