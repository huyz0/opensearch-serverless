//! How a call is run: its limits and what admits it.

use std::time::Duration;

/// The limits one call runs under: the host's, lowered by the descriptor's.
#[derive(Clone, Copy)]
pub(crate) struct Effective {
    pub(crate) fuel: u64,
    pub(crate) memory: u64,
    pub(crate) deadline_ms: u64,
}

/// A replay of a logged write: the limits its index recorded, stretched.
#[derive(Clone, Copy, Debug)]
pub struct Replay {
    /// What the index recorded when its pin was made.
    pub limits: oss_ext::pin::ResolvedLimits,
    /// Fuel and memory are the record times this; the deadline is ten
    /// times the record, a guard against a hang and not a correctness limit.
    pub factor: u64,
    /// How long a call waits for its reservation before it answers busy.
    pub wait: Duration,
}

/// A recovery of state that is not a replay (a tail overlay build): the
/// recorded limits exactly, never refused by the gate or the tenant's share,
/// waiting for its reservation up to `wait`.
#[derive(Clone, Copy, Debug)]
pub struct Recovery {
    /// What the index recorded when its pin was made.
    pub limits: oss_ext::pin::ResolvedLimits,
    /// How long a call waits for its reservation before it answers busy.
    pub wait: Duration,
}

/// How a call is run.
#[derive(Clone, Copy, Debug)]
pub enum Run {
    /// Under the module's own limits, behind the gate.
    Live,
    /// Under the limits an index recorded exactly, behind the gate.
    Recorded(oss_ext::pin::ResolvedLimits),
    /// A replay: never refused by the gate.
    Replay(Replay),
    /// A tail overlay build: the recorded limits, never refused by the gate.
    Recovery(Recovery),
}

impl Run {
    pub(crate) fn effective(self, own: Effective) -> Effective {
        match self {
            Run::Live => own,
            Run::Recorded(l) | Run::Recovery(Recovery { limits: l, .. }) => Effective {
                fuel: l.fuel,
                memory: l.memory_bytes,
                deadline_ms: l.deadline_ms,
            },
            Run::Replay(r) => Effective {
                fuel: r.limits.fuel.saturating_mul(r.factor),
                memory: r.limits.memory_bytes.saturating_mul(r.factor),
                deadline_ms: r.limits.deadline_ms.saturating_mul(10),
            },
        }
    }
}
