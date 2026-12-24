//! Ported from `LocalCheckpointTrackerTests`. Java's concurrent tests mark
//! from many threads; here the caller holds the lock, so they become
//! shuffled single-threaded orders.

// ARITH: test sequence numbers are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

fn tracker() -> LocalCheckpointTracker {
    LocalCheckpointTracker::new(NO_OPS_PERFORMED, NO_OPS_PERFORMED).unwrap()
}

/// A fixed shuffle (Fisher-Yates over a small LCG).
fn shuffled(n: i64, mut seed: u64) -> Vec<i64> {
    let mut v: Vec<i64> = (0..n).collect();
    for i in (1..v.len()).rev() {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let j = usize::try_from(seed >> 33).unwrap() % (i + 1);
        v.swap(i, j);
    }
    v
}

#[test]
fn simple_primary_processed() {
    let mut t = tracker();
    assert_eq!(t.processed_checkpoint(), NO_OPS_PERFORMED);
    let s = t.generate_seq_no();
    assert_eq!(s, 0);
    t.mark_seq_no_as_processed(s);
    assert_eq!(t.processed_checkpoint(), 0);
    assert!(t.has_processed(0) && !t.has_processed(1));
    let (s1, s2) = (t.generate_seq_no(), t.generate_seq_no());
    assert_eq!((s1, s2), (1, 2));
    t.mark_seq_no_as_processed(s2);
    assert_eq!(t.processed_checkpoint(), 0);
    assert!(!t.has_processed(s1) && t.has_processed(s2));
    t.mark_seq_no_as_processed(s1);
    assert_eq!(t.processed_checkpoint(), 2);
    assert!((0..=2).all(|s| t.has_processed(s)) && !t.has_processed(3));
    assert_eq!(t.persisted_checkpoint(), NO_OPS_PERFORMED);
    assert_eq!(t.max_seq_no(), 2);
}

#[test]
fn simple_primary_persisted() {
    let mut t = tracker();
    let s = t.generate_seq_no();
    t.mark_seq_no_as_persisted(s);
    assert_eq!(t.persisted_checkpoint(), 0);
    let (s1, s2) = (t.generate_seq_no(), t.generate_seq_no());
    t.mark_seq_no_as_persisted(s2);
    assert_eq!(t.persisted_checkpoint(), 0);
    t.mark_seq_no_as_persisted(s1);
    assert_eq!(t.persisted_checkpoint(), 2);
    assert_eq!(t.processed_checkpoint(), NO_OPS_PERFORMED);
    assert_eq!(t.max_seq_no(), 2);
    assert_eq!(
        t.stats(1),
        SeqNoStats {
            max_seq_no: 2,
            local_checkpoint: 2,
            global_checkpoint: 1
        }
    );
}

#[test]
fn simple_replica_processed_and_persisted() {
    let mut t = tracker();
    assert!(!t.has_processed(123_456));
    for (seq, checkpoint) in [(0, 0), (2, 0), (1, 2)] {
        t.mark_seq_no_as_processed(seq);
        t.mark_seq_no_as_persisted(seq);
        assert_eq!(t.processed_checkpoint(), checkpoint);
        assert_eq!(t.persisted_checkpoint(), checkpoint);
    }
    assert!(!t.has_processed(3));
    assert_eq!(t.max_seq_no(), 2);
    // A mark at or below the checkpoint changes nothing.
    t.mark_seq_no_as_processed(1);
    assert_eq!(t.processed_checkpoint(), 2);
}

#[test]
fn lazy_initialization_allocates_one_set() {
    let mut t = tracker();
    let seq = 1 << 50;
    t.mark_seq_no_as_processed(seq);
    assert_eq!(t.processed.above.len(), 1);
    assert!(t.has_processed(seq) && !t.has_processed(seq - 1) && !t.has_processed(7));
    assert_eq!(t.processed.above.len(), 1);
    assert_eq!(t.max_seq_no(), seq);
}

#[test]
fn simple_overflow_drops_passed_sets() {
    for (max_ops, seed) in [(1024 * 3, 1), (1024 * 2 + 17, 2), (1024 + 1023, 3)] {
        let mut t = tracker();
        let order = shuffled(max_ops, seed);
        for &s in &order {
            t.mark_seq_no_as_processed(s);
        }
        assert_eq!(t.processed_checkpoint(), max_ops - 1);
        let aligned = max_ops % 1024 == 0;
        assert_eq!(t.processed.above.len(), usize::from(!aligned));
        if !aligned {
            assert!(
                t.processed
                    .above
                    .contains_key(&(t.processed_checkpoint() / 1024))
            );
        }
        assert!(t.has_processed(order[0]) && !t.has_processed(max_ops));
    }
}

// testConcurrentPrimary / testConcurrentReplica as interleavings
#[test]
fn any_order_of_marks_reaches_the_same_checkpoint() {
    for seed in 0..20 {
        let mut t = tracker();
        let n = 3000;
        // A replica leaves one operation out; the checkpoint stops below it.
        let missing = i64::try_from(seed * 97).unwrap();
        for s in shuffled(n, seed) {
            if s != missing {
                t.mark_seq_no_as_processed(s);
            }
        }
        assert_eq!(t.processed_checkpoint(), missing - 1);
        assert!(!t.has_processed(missing) && t.has_processed(n - 1));
        t.mark_seq_no_as_processed(missing);
        assert_eq!(t.processed_checkpoint(), n - 1);
        assert!(t.processed.above.len() <= 1);
    }
}

#[test]
fn contains_what_is_below_the_checkpoint_or_marked() {
    for (max_seq_no, local_checkpoint) in [(-1, -1), (50, -1), (100, 40), (100, 100)] {
        let mut t = LocalCheckpointTracker::new(max_seq_no, local_checkpoint).unwrap();
        if local_checkpoint >= 0 {
            assert!(t.has_processed(local_checkpoint) && t.has_processed(0));
        }
        assert!(!t.has_processed(local_checkpoint + 1));
        let marked: Vec<i64> = shuffled(1000, 9).into_iter().take(60).collect();
        for &s in &marked {
            t.mark_seq_no_as_processed(s);
        }
        for s in (0..1100).chain([i64::MAX - 1, 1 << 40]) {
            assert_eq!(
                t.has_processed(s),
                s <= local_checkpoint || marked.contains(&s) || s <= t.processed_checkpoint(),
                "{s}"
            );
        }
    }
}

#[test]
fn a_checkpoint_or_max_below_no_ops_is_refused() {
    assert!(
        LocalCheckpointTracker::new(5, -2)
            .unwrap_err()
            .contains("local checkpoint")
    );
    assert!(
        LocalCheckpointTracker::new(-2, -1)
            .unwrap_err()
            .contains("max seq. no.")
    );
    // Java accepts a checkpoint above the max; nothing above the max counts.
    let above = LocalCheckpointTracker::new(5, 10).unwrap();
    assert!(above.has_processed(5) && !above.has_processed(6) && !above.has_processed(8));
    let t = LocalCheckpointTracker::new(9, 4).unwrap();
    assert_eq!(
        (
            t.max_seq_no(),
            t.processed_checkpoint(),
            t.persisted_checkpoint()
        ),
        (9, 4, 4)
    );
}

#[test]
fn fast_forward_processed_seq_no() {
    let mut t = tracker();
    let s = t.generate_seq_no();
    t.fast_forward_processed_seq_no(s);
    assert_eq!(t.processed_checkpoint(), 0);
    t.fast_forward_processed_seq_no(s);
    assert_eq!(t.processed_checkpoint(), 0);
    t.fast_forward_processed_seq_no(-1);
    assert_eq!(t.processed_checkpoint(), 0);
    assert!(t.has_processed(0));
    t.fast_forward_processed_seq_no(10);
    assert_eq!((t.processed_checkpoint(), t.max_seq_no()), (10, 10));
    assert_eq!(t.persisted_checkpoint(), NO_OPS_PERFORMED);
    t.mark_seq_no_as_processed(11);
    assert_eq!(t.processed_checkpoint(), 11);
}

#[test]
fn advance_max_seq_no_only_raises() {
    let mut t = tracker();
    t.advance_max_seq_no(5);
    t.advance_max_seq_no(3);
    assert_eq!(t.generate_seq_no(), 6);
}
