//! Which replica a quorum reader asks first, and how much it asks for.
//!
//! Replicas are asked fastest first by a decaying mean of their measured
//! read time, kept by node id across epochs; one not yet measured is asked
//! before any measured one, so each is measured once and a slow replica
//! that served first does not keep serving; a failed read counts as a
//! slow one, and each other replica in turn is asked first now and then
//! so one that recovered is found again. A take's hint is the reader's, not
//! the take's: takes sharing a reader may size each other's reads, never
//! change what they read. Every answer's checks stay
//! with the caller: a replica asked first that fails gives way to the
//! next as before.
//!
//! A take names the run of entries it reads next, and a whole-entry read
//! inside that run asks up to its end, not to `L`: a take reads its own
//! shard's entries, not the span's.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use oss_format::OrdinalRange;

use super::locked;

/// The read time a failed read counts as.
const FAILED: Duration = Duration::from_secs(10);

/// Orders between probes of the replica ranked second.
const PROBE_EVERY: u64 = 64;

/// Measured read times by node, and the run a take reads next.
#[derive(Default)]
pub(super) struct Choice {
    /// Decaying mean read time by node, in microseconds: one entry a node
    /// any of the predecessor's fragments named while this reader lived,
    /// at most the cluster's nodes.
    micros: Mutex<HashMap<String, u64>>,
    /// Orders made, for the probe of a replica not asked first.
    orders: std::sync::atomic::AtomicU64,
    /// The epoch and run a take reads next.
    run: Mutex<Option<(u64, OrdinalRange)>>,
}

impl Choice {
    /// Orders `replicas` to be asked: unmeasured first, then fastest;
    /// ties keep their order. Every [`PROBE_EVERY`] orders one of the
    /// others, each in turn, is asked first, so a replica counted slow
    /// after a failure is measured again.
    pub(super) fn order(&self, replicas: &mut [(String, [u8; 16])]) {
        let micros = locked(&self.micros);
        replicas.sort_by_key(|(node, _)| micros.get(node).map_or((false, 0), |m| (true, *m)));
        let n = self
            .orders
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        // Each replica past the first in turn, so one ranked last is
        // measured again too.
        let others = u64::try_from(replicas.len().saturating_sub(1)).unwrap_or(0);
        if n.is_multiple_of(PROBE_EVERY) && others > 0 {
            let round = n.checked_div(PROBE_EVERY).unwrap_or(0);
            let probed = round.checked_rem(others).unwrap_or(0).saturating_add(1);
            replicas.swap(0, usize::try_from(probed).unwrap_or(1));
        }
    }

    /// Records one read's time at `node`: a quarter of the new sample, the
    /// rest the mean so far; a sample under a quarter of the mean replaces
    /// it, so a replica that failed once and serves fast again is fast at
    /// once.
    pub(super) fn record(&self, node: &str, took: Duration) {
        let sample = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let mut micros = locked(&self.micros);
        match micros.get_mut(node) {
            Some(mean) if sample.saturating_mul(4) < *mean => *mean = sample,
            Some(mean) => *mean = (*mean / 4).saturating_mul(3).saturating_add(sample / 4),
            None => {
                // ALLOC: one node id, the first time it is measured.
                micros.insert(node.to_owned(), sample);
            }
        }
    }

    /// Records a read `node` failed (refused it or did not answer) as one
    /// taking [`FAILED`]: it is asked after the others until it serves a
    /// read again, probed every [`PROBE_EVERY`] orders times the other
    /// replicas at most.
    pub(super) fn failed(&self, node: &str) {
        self.record(node, FAILED);
    }

    /// Notes that a take reads `run` of `epoch` next.
    pub(super) fn reading(&self, epoch: u64, run: OrdinalRange) {
        *locked(&self.run) = Some((epoch, run));
    }

    /// The last entry a whole-entry read from `ordinal` asks for: the end
    /// of the run being read when it holds `ordinal`, else `last`.
    pub(super) fn read_to(&self, epoch: u64, ordinal: u64, last: u64) -> u64 {
        match *locked(&self.run) {
            Some((e, run)) if e == epoch && run.from <= ordinal && ordinal <= run.to => {
                run.to.min(last)
            }
            _ => last,
        }
    }
}
