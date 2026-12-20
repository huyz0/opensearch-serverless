//! docs/specs/local-copy-wiring: the copies over the emulator as S3 and a
//! temp directory, counting the emulator's requests.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use oss_blob::copy::{NoPace, Pace, local_key};
use oss_blob::{BlobStore, ByteRange, Emulator, S3Op, SliceSource};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_testkit::TempDir;

use super::rebuild::parse;
use super::{LocalCopies, Settings};

mod checksums;
mod classes;
mod disk_ops;
mod evict;
mod held;
mod holder_room;
mod holder_runs;
mod layout;
mod let_go;
mod on_disks_copy;
mod on_disks_read;
mod own_copy;
mod peer_copy;
mod peers;
mod pin_claim;
mod pin_named;
mod pin_restart;
mod read_through;
mod scrub;
mod scrub_repair;
mod scrub_run;
mod shed;
mod start_keeps;

const WAIT: Duration = Duration::from_secs(10);

fn body(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn s3() -> Arc<Emulator> {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    for (key, bytes) in [("seg/a", body(10_000, 1)), ("pack/p", body(30_000, 2))] {
        s3.put(key, &mut SliceSource::new(&bytes), &mut [0u8; 4096])
            .unwrap();
    }
    s3
}

fn settings(dir: &TempDir, bytes: u64, max_extents: usize) -> Settings {
    Settings {
        dir: dir.path().to_path_buf(),
        bytes,
        max_extents,
        bytes_per_second: 1 << 30,
        confirm: None,
        confirm_bulk: None,
    }
}

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(4 << 20)
            .with_pool(Pool::OpenIndexes, 4 << 20)
            .unwrap(),
    )
}

/// Copies over plain test bytes, not Lucene files: their footers are not
/// checked (the checked copies: tests/checksums.rs).
fn start_with(dir: &TempDir, s3: Arc<dyn BlobStore>, bytes: u64, max: usize) -> Arc<LocalCopies> {
    let copies = start_checked(dir, s3, bytes, max);
    unchecked(&copies);
    copies
}

/// Leaves `copies`' footers unchecked: the test's bytes are not Lucene
/// files.
fn unchecked(copies: &LocalCopies) {
    copies
        .shared
        .unchecked
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Copies as a node makes them, each file checked against its footer.
fn start_checked(
    dir: &TempDir,
    s3: Arc<dyn BlobStore>,
    bytes: u64,
    max: usize,
) -> Arc<LocalCopies> {
    let copies =
        LocalCopies::start_paced(&settings(dir, bytes, max), s3, Arc::new(NoPace), &budget())
            .unwrap();
    marks_off(&copies);
    copies
}

/// Turns the disk watermarks off: the host's own disk may be past stock's
/// marks (tests/holder_room.rs sets them).
fn marks_off(copies: &LocalCopies) {
    copies.set_marks(crate::disk_class::Marks {
        enabled: false,
        ..crate::disk_class::Marks::default()
    });
}

fn start(dir: &TempDir, s3: &Arc<Emulator>, bytes: u64, max: usize) -> Arc<LocalCopies> {
    start_with(dir, Arc::clone(s3) as Arc<dyn BlobStore>, bytes, max)
}

/// The directory the extents live in.
fn extents_dir(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("extents.v2")
}

fn read(store: &dyn BlobStore, key: &str, start: u64, len: u64) -> Vec<u8> {
    let mut out = Vec::new();
    store
        .get(
            key,
            ByteRange::From { start, len },
            &mut [0u8; 4096],
            &mut |c: &[u8]| {
                out.extend_from_slice(c);
                Ok(())
            },
        )
        .unwrap();
    out
}

/// A shard's files: two of `seg/a` and its part of a pack.
const FILES: [(&str, u64, u64); 3] = [
    ("seg/a", 0, 4_000),
    ("seg/a", 4_000, 6_000),
    ("pack/p", 1_000, 2_000),
];

fn open(copies: &LocalCopies) -> usize {
    copies.opened("i/0", &mut FILES.iter().copied())
}

// docs/specs/local-copy-wiring AC-3
#[test]
fn ac3_a_copied_shard_is_read_from_disk_and_other_ranges_from_s3() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-ac3");
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert_eq!(
        open(&copies),
        2,
        "two extents: seg/a whole, the pack's part"
    );
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.bytes, stats.failed), (2, 12_000, 0));
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        2,
        "one ranged GET an extent"
    );
    assert_eq!(s3.meter().count(S3Op::Head), 0);
    assert_eq!(s3.meter().count(S3Op::List), 0);

    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    let before = s3.meter().total();
    assert_eq!(
        read(&*store, "seg/a", 3_990, 20),
        body(10_000, 1)[3_990..4_010]
    );
    assert_eq!(
        read(&*store, "pack/p", 2_500, 500),
        body(30_000, 2)[2_500..3_000]
    );
    assert_eq!(s3.meter().total(), before, "no S3 request");
    assert_eq!(
        read(&*store, "pack/p", 5_000, 10),
        body(30_000, 2)[5_000..5_010]
    );
    assert_eq!(
        s3.meter().total(),
        before.saturating_add(1),
        "one GET, as before"
    );
}

// docs/specs/local-copy-wiring AC-6
#[test]
fn ac6_a_reopen_queues_nothing_and_makes_no_request() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-reopen");
    let copies = start(&dir, &s3, 1 << 20, 100);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    let before = s3.meter().total();
    assert_eq!(open(&copies), 0);
    assert!(copies.wait_idle(WAIT));
    assert_eq!(s3.meter().total(), before);
    assert_eq!(copies.stats().queued, 1);
    assert_eq!(copies.opened("i/0", &mut std::iter::empty()), 0);
}

/// A pace that holds the copy at its first charge until opened.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    turned: Condvar,
}

impl Gate {
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.turned.notify_all();
    }
}

impl Pace for Gate {
    fn charge(&self, _bytes: u64) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.turned.wait(open).unwrap();
        }
    }
}

// docs/specs/local-copy-wiring AC-6
#[test]
fn ac6_a_full_queue_drops_the_batch_without_blocking() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-full");
    let gate = Arc::new(Gate::default());
    let copies = LocalCopies::start_paced(
        &settings(&dir, 1 << 20, 1_000),
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        Arc::clone(&gate) as Arc<dyn Pace>,
        &budget(),
    )
    .unwrap();
    unchecked(&copies);
    // The first batch is taken and held at the gate; 64 fill the queue.
    assert_eq!(
        copies.opened("i/0", &mut [("seg/a", 0u64, 1u64)].into_iter()),
        1
    );
    let deadline = std::time::Instant::now().checked_add(WAIT).unwrap();
    while s3.meter().count(S3Op::GetRange) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first copy never started"
        );
        std::thread::yield_now();
    }
    for i in 1..=super::QUEUE as u64 {
        assert_eq!(
            copies.opened(&format!("i/{i}"), &mut [("seg/a", i, 1u64)].into_iter()),
            1
        );
    }
    assert_eq!(
        copies.opened("j/0", &mut [("seg/a", 9_000u64, 1u64)].into_iter()),
        0
    );
    assert!(!copies.wait_idle(Duration::from_millis(10)));
    gate.release();
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.queued, stats.dropped, stats.copied), (65, 1, 65));
    assert_eq!(stats.stale, 0);
}

// docs/specs/local-copy-wiring AC-4
#[test]
fn ac4_copies_stop_at_the_bounds_with_no_request_and_reads_go_to_s3() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-bounds");
    let copies = start(&dir, &s3, 5_000, 100);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!(
        (stats.copied, stats.refused),
        (1, 1),
        "seg/a's 10,000 B are past the bound"
    );
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        1,
        "no GET for the refused extent"
    );
    assert!(copies.extents().bytes() <= 5_000);
    let disk = oss_blob::FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        disk.head(&local_key("seg/a", 0, 10_000)).unwrap().is_none(),
        "nothing written"
    );
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    assert_eq!(read(&*store, "seg/a", 0, 10), body(10_000, 1)[..10]);
    assert_eq!(s3.meter().count(S3Op::GetRange), 2, "read from S3");

    let dir = TempDir::new("local-copy-count");
    let copies = start(&dir, &s3, 1 << 20, 1);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    // One extent named and copied; the commit's second is past what the
    // copies name at this bound, so it is skipped without a GET.
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.refused, stats.stale), (1, 0, 1));
    assert_eq!(copies.extents().len(), 1);
}

// docs/specs/local-copy-wiring AC-5
#[test]
fn ac5_a_restart_holds_whole_extents_and_deletes_the_rest_with_no_request() {
    let dir = TempDir::new("local-copy-restart");
    {
        let s3 = s3();
        let copies = start(&dir, &s3, 1 << 20, 100);
        open(&copies);
        assert!(copies.wait_idle(WAIT));
    }
    let planted = oss_blob::FsStore::new(extents_dir(&dir)).unwrap();
    // A copy a crash cut short, staged where the store stages them.
    let staged = extents_dir(&dir).join("seg/.opensearch-register-locks#");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join("pending-1"), b"partial").unwrap();
    // A file beside the extents' directory is not the copies' to delete.
    std::fs::write(dir.path().join("mine"), b"keep").unwrap();
    for (key, bytes) in [
        ("junk", &b"abc"[..]),
        (&local_key("x/short", 0, 5)[..], b"abc"),
        ("x/y#007:3", b"abc"),
    ] {
        planted
            .put(key, &mut SliceSource::new(bytes), &mut [0u8; 16])
            .unwrap();
    }
    let s3 = s3();
    let before = s3.meter().total();
    let copies = start(&dir, &s3, 1 << 20, 100);
    let stats = copies.stats();
    assert_eq!((stats.rebuilt, stats.discarded), (2, 4));
    assert!(!staged.join("pending-1").exists());
    assert!(dir.path().join("mine").exists());
    assert_eq!(s3.meter().total(), before, "no S3 request at start");
    assert!(planted.head("junk").unwrap().is_none());
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    assert_eq!(
        read(&*store, "pack/p", 1_000, 5),
        body(30_000, 2)[1_000..1_005]
    );
    assert_eq!(s3.meter().total(), before, "served from the rebuilt extent");
    assert_eq!(open(&copies), 0, "nothing to copy again");
    drop(copies);

    // Past the bound at start, the rest are deleted.
    let copies = start(&dir, &s3, 1 << 20, 1);
    assert_eq!((copies.stats().rebuilt, copies.stats().discarded), (1, 1));
}

#[test]
fn only_the_spelling_of_a_local_key_parses() {
    assert_eq!(parse("a/b#1:2"), Some(("a/b", 1, 2)));
    assert_eq!(parse("a#b#0:2"), Some(("a#b", 0, 2)));
    for bad in ["a#01:2", "a#1:+2", "#1:2", "a#1", "a#x:2", "a", "a#1:2:3"] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}

// docs/specs/local-copy-wiring AC-6
#[test]
fn ac6_an_extent_a_larger_held_one_covers_is_not_queued() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-covered");
    let copies = start(&dir, &s3, 1 << 20, 100);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    let before = s3.meter().total();
    assert_eq!(
        copies.opened("i/0", &mut [("seg/a", 0u64, 4_000u64)].into_iter()),
        0
    );
    assert!(copies.wait_idle(WAIT));
    assert_eq!(s3.meter().total(), before);
}

// docs/specs/local-copy-wiring AC-8
#[test]
fn ac8_a_failed_extent_is_not_queued_again_for_a_while_and_others_still_copy() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-failed");
    let copies = start(&dir, &s3, 1 << 20, 100);
    let missing = [("seg/gone", 0u64, 10u64), ("seg/a", 0, 10_000)];
    assert_eq!(copies.opened("i/0", &mut missing.into_iter()), 2);
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!(
        (stats.failed, stats.copied),
        (1, 1),
        "one failure stops no other"
    );
    let before = s3.meter().total();
    assert_eq!(copies.opened("i/0", &mut missing.into_iter()), 0);
    assert!(copies.wait_idle(WAIT));
    assert_eq!(
        s3.meter().total(),
        before,
        "no GET of the failed extent again"
    );
}

// docs/specs/local-copy-wiring AC-8
#[test]
fn ac8_closing_stops_the_worker_at_its_next_extent() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-stop");
    let gate = Arc::new(Gate::default());
    let copies = LocalCopies::start_paced(
        &settings(&dir, 1 << 20, 1_000),
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        Arc::clone(&gate) as Arc<dyn Pace>,
        &budget(),
    )
    .unwrap();
    unchecked(&copies);
    let many: Vec<(&str, u64, u64)> = (0..50u64).map(|i| ("seg/a", i * 2, 1)).collect();
    assert_eq!(copies.opened("i/0", &mut many.into_iter()), 50);
    let deadline = std::time::Instant::now().checked_add(WAIT).unwrap();
    while s3.meter().count(S3Op::GetRange) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first copy never started"
        );
        std::thread::yield_now();
    }
    let closing = Arc::clone(&gate);
    let opener = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        closing.release();
    });
    drop(copies);
    opener.join().unwrap();
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        1,
        "the rest of the batch is not copied"
    );
}

// docs/specs/ebs-settings AC-6
#[test]
fn ac6_the_rates_in_force_follow_what_the_register_says() {
    let dir = TempDir::new("lc-rates");
    let s3 = s3();
    let copies = LocalCopies::start(
        &settings(&dir, 1 << 20, 16),
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        &budget(),
    )
    .unwrap();
    unchecked(&copies);
    assert_eq!(
        copies.rates(),
        (Some(1 << 30), 1 << 30),
        "the settings' rate"
    );
    copies.set_rates(40 << 20, 0);
    assert_eq!(
        copies.rates(),
        (Some(40 << 20), 0),
        "reader and holder apart"
    );
    copies.set_rates(0, 1 << 20);
    assert_eq!(copies.rates(), (Some(0), 1 << 20));

    // Given its own pace, the worker keeps it; the holder's still follows.
    let own = start(&TempDir::new("lc-rates-own"), &s3, 1 << 20, 16);
    own.set_rates(5, 7);
    assert_eq!(own.rates(), (None, 7));
}
