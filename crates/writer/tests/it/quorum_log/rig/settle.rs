//! Waiting until every run a log sent has its answer. An append returns
//! once its quorum lands; the third replica's run may still be waiting for
//! its thread, and on a loaded runner that thread can run it after the
//! test's next step (a peer brought back, a successor's read), landing
//! entries the test meant that replica not to hold. A test settles before
//! such a step.

use std::time::{Duration, Instant};

use oss_writer::log::quorum::QuorumStats;

/// Long enough for any in-process run on a loaded runner.
const SETTLE_WITHIN: Duration = Duration::from_secs(30);

/// Waits until `stats` shows no run out; fails the test after
/// [`SETTLE_WITHIN`].
pub(in crate::quorum_log) fn settle(stats: impl Fn() -> QuorumStats) {
    let started = Instant::now();
    while stats().runs_out > 0 {
        assert!(
            started.elapsed() < SETTLE_WITHIN,
            "runs still out after {SETTLE_WITHIN:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits until `link` has taken `n` seal calls in all: a close or fence
/// returns once a seal quorum answers, and the seal to the third replica
/// may still be on its way.
pub(in crate::quorum_log) fn seals_reach(link: &super::Link, n: u64) {
    let started = Instant::now();
    while link.calls[0].load(std::sync::atomic::Ordering::Relaxed) < n {
        assert!(
            started.elapsed() < SETTLE_WITHIN,
            "{n} seals not sent after {SETTLE_WITHIN:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
