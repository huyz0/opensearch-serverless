//! docs/specs/local-copy-wiring AC-9: letting go of extents no open shard
//! names, and making room from the shard opened longest ago.

use std::sync::Arc;

use oss_blob::copy::{Pace, local_key};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_testkit::TempDir;

use super::{Gate, LocalCopies, WAIT, budget, extents_dir, open, s3, settings, start};

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_a_newer_commit_lets_go_of_extents_no_open_shard_names() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-newer");
    let copies = start(&dir, &s3, 1 << 20, 100);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    // Another shard names part of seg/a; i/0's newer commit names only its
    // pack part, so seg/a stays and nothing is deleted yet.
    assert_eq!(
        copies.opened("i/1", &mut [("seg/a", 0u64, 4_000u64)].into_iter()),
        0
    );
    let before = s3.meter().total();
    assert_eq!(
        copies.opened("i/0", &mut [("pack/p", 1_000u64, 2_000u64)].into_iter()),
        0
    );
    assert_eq!(copies.stats().evicted, 0);
    assert!(copies.extents().covering("seg/a", 0, 10_000).is_some());
    // i/1 moves on too: seg/a is named by no shard and is deleted.
    assert_eq!(copies.opened("i/1", &mut std::iter::empty()), 0);
    assert_eq!(copies.stats().evicted, 1);
    assert!(copies.extents().covering("seg/a", 0, 1).is_none());
    let disk = oss_blob::FsStore::new(extents_dir(&dir)).unwrap();
    assert!(disk.head(&local_key("seg/a", 0, 10_000)).unwrap().is_none());
    assert_eq!(s3.meter().total(), before, "letting go costs no S3 request");
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_a_full_disk_gives_up_the_shard_opened_longest_ago_never_the_one_copying() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-pressure");
    let copies = start(&dir, &s3, 12_000, 100);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.extents().bytes(), 12_000);
    assert_eq!(
        copies.opened("i/1", &mut [("pack/p", 5_000u64, 3_000u64)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.evicted, stats.refused), (3, 2, 0));
    assert!(copies.extents().covering("pack/p", 5_000, 3_000).is_some());
    assert!(copies.extents().covering("seg/a", 0, 1).is_none());
    // One shard alone past the bound gives up nothing of its own.
    assert_eq!(
        copies.opened("i/1", &mut [("pack/p", 0u64, 30_000u64)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.stats().refused, 1);
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_after_a_restart_extents_no_shard_names_go_first() {
    let dir = TempDir::new("local-copy-restart-room");
    {
        let s3 = s3();
        let copies = start(&dir, &s3, 1 << 20, 100);
        open(&copies);
        assert!(copies.wait_idle(WAIT));
    }
    let s3 = s3();
    let copies = start(&dir, &s3, 12_000, 100);
    let named = [("pack/p", 1_000u64, 2_000u64), ("pack/p", 20_000, 1_000)];
    assert_eq!(copies.opened("x/0", &mut named.into_iter()), 1);
    assert!(copies.wait_idle(WAIT));
    assert_eq!((copies.stats().evicted, copies.stats().copied), (1, 1));
    assert!(
        copies.extents().covering("seg/a", 0, 1).is_none(),
        "unnamed, so first"
    );
    assert!(
        copies.extents().covering("pack/p", 1_000, 2_000).is_some(),
        "named, so kept"
    );
}

/// Copies paced by a closed gate, so batches queue behind the first.
fn gated(dir: &TempDir, s3: &Arc<Emulator>, bytes: u64) -> (Arc<LocalCopies>, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let copies = LocalCopies::start_paced(
        &settings(dir, bytes, 100),
        Arc::clone(s3) as Arc<dyn BlobStore>,
        Arc::clone(&gate) as Arc<dyn Pace>,
        &budget(),
    )
    .unwrap();
    super::unchecked(&copies);
    (copies, gate)
}

/// Waits until the worker is inside its first ranged GET.
fn first_get_started(s3: &Emulator) {
    let deadline = std::time::Instant::now().checked_add(WAIT).unwrap();
    while s3.meter().count(S3Op::GetRange) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first copy never started"
        );
        std::thread::yield_now();
    }
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_the_shard_being_copied_keeps_its_extents_even_when_it_is_the_oldest() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-keep");
    let (copies, gate) = gated(&dir, &s3, 3_000);
    let mine = [("pack/p", 0u64, 2_000u64), ("pack/p", 5_000, 2_000)];
    assert_eq!(copies.opened("a/0", &mut mine.into_iter()), 2);
    first_get_started(&s3);
    // A newer shard, so a/0 is the one opened longest ago.
    assert_eq!(
        copies.opened("b/0", &mut [("seg/a", 0u64, 500u64)].into_iter()),
        1
    );
    gate.release();
    assert!(copies.wait_idle(WAIT));
    assert!(
        copies.extents().covering("pack/p", 0, 2_000).is_some(),
        "a/0's own run stays"
    );
    assert!(copies.extents().covering("pack/p", 5_000, 2_000).is_none());
    let stats = copies.stats();
    assert_eq!((stats.refused, stats.evicted), (1, 0));
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_an_extent_that_can_never_fit_lets_nothing_go_and_is_not_queued_again() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-too-big");
    let copies = start(&dir, &s3, 12_000, 100);
    open(&copies);
    assert!(copies.wait_idle(WAIT));
    let big = [("pack/p", 0u64, 13_000u64)];
    assert_eq!(copies.opened("i/1", &mut big.into_iter()), 1);
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.refused, stats.evicted), (1, 0));
    assert_eq!(copies.extents().bytes(), 12_000, "i/0's copies stay");
    let before = s3.meter().total();
    assert_eq!(copies.opened("i/1", &mut big.into_iter()), 0);
    assert_eq!(s3.meter().total(), before);
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_an_extent_let_go_while_it_is_copied_leaves_no_file() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-in-flight");
    let (copies, gate) = gated(&dir, &s3, 1 << 20);
    assert_eq!(
        copies.opened("i/0", &mut [("pack/p", 0u64, 2_000u64)].into_iter()),
        1
    );
    first_get_started(&s3);
    assert_eq!(copies.opened("i/0", &mut std::iter::empty()), 0);
    gate.release();
    assert!(copies.wait_idle(WAIT));
    assert!(copies.extents().is_empty());
    assert_eq!(copies.extents().bytes(), 0);
    let disk = oss_blob::FsStore::new(extents_dir(&dir)).unwrap();
    assert!(disk.head(&local_key("pack/p", 0, 2_000)).unwrap().is_none());
    assert_eq!(copies.stats().evicted, 1);
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_a_sweep_lets_go_of_only_enough_unnamed_extents() {
    let dir = TempDir::new("local-copy-enough");
    {
        let s3 = s3();
        let copies = start(&dir, &s3, 1 << 20, 100);
        open(&copies);
        assert!(copies.wait_idle(WAIT));
    }
    let s3 = s3();
    let copies = start(&dir, &s3, 12_000, 100);
    assert_eq!(
        copies.opened("y/0", &mut [("pack/p", 20_000u64, 1_000u64)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    assert_eq!(
        copies.stats().evicted,
        1,
        "one let go: 2,000 B make room for 1,000"
    );
    assert!(copies.extents().covering("seg/a", 0, 10_000).is_some());
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_a_queued_extent_its_shard_moved_on_from_is_skipped_without_a_get() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-stale");
    let (copies, gate) = gated(&dir, &s3, 1 << 20);
    let two = [("pack/p", 0u64, 2_000u64), ("pack/p", 5_000, 2_000)];
    assert_eq!(copies.opened("i/0", &mut two.into_iter()), 2);
    first_get_started(&s3);
    assert_eq!(copies.opened("i/0", &mut std::iter::empty()), 0);
    gate.release();
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.stats().stale, 1);
    assert_eq!(s3.meter().count(S3Op::GetRange), 1, "no GET of the second");
    let disk = oss_blob::FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        disk.head(&local_key("pack/p", 5_000, 2_000))
            .unwrap()
            .is_none()
    );
}

// docs/specs/local-copy-wiring AC-9
#[test]
fn ac9_at_the_count_bound_the_oldest_other_shard_goes_and_a_long_commit_lets_nothing_go() {
    let s3 = s3();
    let dir = TempDir::new("local-copy-count-bound");
    let copies = start(&dir, &s3, 1 << 20, 2);
    assert_eq!(
        copies.opened("a/0", &mut [("seg/a", 0u64, 100u64)].into_iter()),
        1
    );
    assert_eq!(
        copies.opened("b/0", &mut [("pack/p", 0u64, 100u64)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    // c/0's copy takes a/0's slot, the oldest; b/0 keeps its own.
    assert_eq!(
        copies.opened("c/0", &mut [("pack/p", 500u64, 100u64)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    assert!(copies.extents().covering("seg/a", 0, 100).is_none());
    assert!(copies.extents().covering("pack/p", 0, 100).is_some());
    assert_eq!((copies.stats().evicted, copies.stats().refused), (1, 0));
    // A commit naming more than the bound copies only what it names, and
    // lets nothing of its own go.
    let two = [("pack/p", 1_000u64, 10u64), ("pack/p", 2_000, 10)];
    assert_eq!(copies.opened("d/0", &mut two.into_iter()), 2);
    assert!(copies.wait_idle(WAIT));
    let before = copies.stats().evicted;
    let three = [
        ("pack/p", 1_000u64, 10u64),
        ("pack/p", 2_000, 10),
        ("pack/p", 3_000, 10),
    ];
    copies.opened("d/0", &mut three.into_iter());
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.stats().evicted, before);
}
