//! Says why a commit cannot find enough holders: a warning at most once a
//! minute a node, naming how many live nodes a full disk keeps out of
//! holder picks, so a fleet refusing writes "too few holders confirmed"
//! is not silent in its logs.

use std::sync::atomic::{AtomicI64, Ordering};

use oss_format::{DiskClass, NodeLease};

/// The least time between two warnings of one node.
const EVERY_MILLIS: i64 = 60_000;

/// Whether a warning is due at `now`, the last one at `last`; a due one is
/// noted as the last.
pub(super) fn due(last: &AtomicI64, now: i64) -> bool {
    let before = last.load(Ordering::Relaxed);
    if before != 0 && now.saturating_sub(before) < EVERY_MILLIS {
        return false;
    }
    last.compare_exchange(before, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

/// The live leases whose disk is past the flood mark: never picked as
/// holders.
pub(super) fn full(leases: &[NodeLease]) -> usize {
    leases.iter().filter(|l| l.disk == DiskClass::Flood).count()
}

/// Warns, when one is due, that the fleet of `leases` could not meet the
/// copy rule: `ranked` holders ranked, `asked` would be asked.
pub(super) fn warn(
    last: &AtomicI64,
    now: i64,
    leases: &[NodeLease],
    (ranked, asked): (usize, usize),
) {
    if !due(last, now) {
        return;
    }
    oss_obs::warn!(
        "a commit cannot find enough holders",
        live = leases.len(),
        disk_full = full(leases),
        ranked = ranked,
        asked = asked,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_is_due_once_a_minute() {
        let last = AtomicI64::new(0);
        assert!(due(&last, 1_000));
        assert!(!due(&last, 30_000));
        assert!(!due(&last, 60_999));
        assert!(due(&last, 61_000));
        assert!(!due(&last, 61_001));
    }

    #[test]
    fn only_a_flooded_disk_counts_as_full() {
        let lease = |n: &str| NodeLease::new(n, "e", "127.0.0.1:9300", 60_000);
        let mut leases = [lease("a"), lease("b"), lease("c")];
        leases[0].disk = DiskClass::Flood;
        leases[1].disk = DiskClass::High;
        assert_eq!(full(&leases), 1);
    }
}
