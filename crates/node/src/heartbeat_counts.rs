//! What this node's lease heartbeat judged and what judging cost it, for
//! the `heartbeat` member of the `serverless_cost` node stats section
//! ([spec](../../../docs/specs/zone-loss-takeover/SPEC.md)). Totals since
//! the node started; a rate is two samples apart.

use std::sync::atomic::{AtomicU64, Ordering};

/// One counter for each step a suspect can stop at, in the order a
/// judgement takes them.
#[derive(Debug, Default)]
pub struct HeartbeatCounts {
    /// Suspects handed to a judgement that were still live.
    suspects: AtomicU64,
    /// Suspects the other watchers and the probes also found silent.
    dead_by_evidence: AtomicU64,
    /// Judgements this node stood down from, being the one cut off.
    stood_down: AtomicU64,
    /// Suspects that answered the last ping before a verdict.
    answered_now: AtomicU64,
    /// Suspects passed over because the lease this node holds is within
    /// its due time: judged with no request.
    held_fresh: AtomicU64,
    /// Suspects whose stored lease was read to see whether it missed a
    /// renewal.
    store_checks: AtomicU64,
    /// Store checks that found the lease still renewing.
    not_missed: AtomicU64,
    /// Verdicts the per-minute cap held back.
    withheld: AtomicU64,
    /// Verdicts recorded.
    verdicts: AtomicU64,
}

/// A step of a judgement, counted by [`HeartbeatCounts::note`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A live suspect handed to a judgement.
    Suspect,
    /// The evidence says dead.
    DeadByEvidence,
    /// This node is cut off and stood down.
    StoodDown,
    /// The suspect answered after all.
    AnsweredNow,
    /// The held lease is within its due time.
    HeldFresh,
    /// The stored lease was read.
    StoreCheck,
    /// The stored lease had not missed a renewal.
    NotMissed,
    /// The cap held the verdict back.
    Withheld,
    /// A verdict was recorded.
    Verdict,
}

impl HeartbeatCounts {
    /// Counts one `step`.
    pub fn note(&self, step: Step) {
        self.counter(step).fetch_add(1, Ordering::Relaxed);
    }

    fn counter(&self, step: Step) -> &AtomicU64 {
        match step {
            Step::Suspect => &self.suspects,
            Step::DeadByEvidence => &self.dead_by_evidence,
            Step::StoodDown => &self.stood_down,
            Step::AnsweredNow => &self.answered_now,
            Step::HeldFresh => &self.held_fresh,
            Step::StoreCheck => &self.store_checks,
            Step::NotMissed => &self.not_missed,
            Step::Withheld => &self.withheld,
            Step::Verdict => &self.verdicts,
        }
    }

    /// How many times `step` was counted.
    #[must_use]
    pub fn count(&self, step: Step) -> u64 {
        self.counter(step).load(Ordering::Relaxed)
    }

    /// The counts as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one stats line a read.
        format!(
            "{{\"suspects\":{},\"dead_by_evidence\":{},\"stood_down\":{},\"answered_now\":{},\"held_fresh\":{},\"store_checks\":{},\"not_missed\":{},\"withheld\":{},\"verdicts\":{}}}",
            self.count(Step::Suspect),
            self.count(Step::DeadByEvidence),
            self.count(Step::StoodDown),
            self.count(Step::AnsweredNow),
            self.count(Step::HeldFresh),
            self.count(Step::StoreCheck),
            self.count(Step::NotMissed),
            self.count(Step::Withheld),
            self.count(Step::Verdict),
        )
    }
}
