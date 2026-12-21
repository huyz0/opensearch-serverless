//! This node's replica of other nodes' quorum write logs
//! (docs/specs/ebs-quorum-log, part 1b): the transport actions answered
//! from an `oss_quorum_log::QuorumReplica`, its opening on a thread of its
//! own, and its stats.
//!
//! The actions are always registered. Without a replica they answer `Off`;
//! while its journal replays they answer `Starting`, which callers treat
//! as busy; once open the replica answers them.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_quorum_log::QuorumReplica;

mod handler;
mod open;
#[cfg(test)]
mod tests;
mod upkeep;

pub use handler::ReplicaHandler;
pub use open::{OpenRetry, start_open};
pub use upkeep::{FIRST_WAIT, MAX_WAIT, OwnUpkeep, Registers, StoreRegisters, TICK, Upkeep};

/// What the replica is now.
#[derive(Clone)]
enum State {
    /// The node runs none.
    Off,
    /// The journal is replaying.
    Starting,
    /// Answering.
    Open(Arc<QuorumReplica>),
    /// The journal cannot be proven (corrupt, or its incarnation does not
    /// check): never counted until an operator moves it aside.
    Unprovable,
}

/// The actions, in the order their counts are kept.
const ACTIONS: [&str; 5] = ["incarnation", "append", "seal", "recover", "read"];
/// Outcomes counted per action: success, then each failure code.
const OUTCOMES: [&str; 15] = [
    "ok",
    "fenced",
    "wrong_incarnation",
    "gap",
    "mismatch",
    "not_sealed",
    "trimmed",
    "below_start",
    "too_large",
    "full",
    "invalid",
    "corrupt",
    "broken",
    "off",
    "starting",
];

/// The replica slot the handler answers from and the opener fills, with
/// the answers counted.
pub struct ReplicaSlot {
    state: Mutex<State>,
    /// The node drains (docs/specs/ebs-drain-quorum): no new epoch picks
    /// it, the epochs it holds go on until their writers roll off it.
    leaving: AtomicBool,
    counts: [[AtomicU64; OUTCOMES.len()]; ACTIONS.len()],
}

impl ReplicaSlot {
    /// A slot for a node that runs no replica: every action answers `Off`.
    #[must_use]
    pub fn off() -> Arc<Self> {
        Self::with(State::Off)
    }

    /// A slot whose replica is still opening: actions answer `Starting`.
    #[must_use]
    pub fn opening() -> Arc<Self> {
        Self::with(State::Starting)
    }

    /// A slot answering from `replica`, for the drain's tests.
    #[cfg(all(test, feature = "writer"))]
    pub(crate) fn serving(replica: Arc<QuorumReplica>) -> Arc<Self> {
        Self::with(State::Open(replica))
    }

    fn with(state: State) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            leaving: AtomicBool::new(false),
            counts: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
        })
    }

    fn state(&self) -> State {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Leaves `Starting` for `state`; `false` (and nothing changed) once the
    /// slot is closed.
    fn opened(&self, state: State) -> bool {
        let mut now = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*now, State::Starting) {
            return false;
        }
        *now = state;
        true
    }

    /// Closes the replica: actions answer `Off` from now on, an open still
    /// replaying is dropped when it ends, and the journal is let go once no
    /// call holds it.
    pub fn close(&self) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = State::Off;
    }

    /// Marks the node as leaving (docs/specs/ebs-drain-quorum): from now
    /// on its incarnation call answers `Off`, so no writer opens or rolls
    /// an epoch onto it; appends, seals, recoveries and reads of the
    /// epochs it holds are served as before. Never undone: a drain ends
    /// with the process.
    pub fn leave(&self) {
        self.leaving.store(true, Ordering::Release);
    }

    /// Whether [`Self::leave`] was called.
    #[must_use]
    pub fn leaving(&self) -> bool {
        self.leaving.load(Ordering::Acquire)
    }

    /// Whether this node runs a replica (opening, open or unprovable), so
    /// its slot has something to close.
    #[must_use]
    pub fn runs(&self) -> bool {
        !matches!(self.state(), State::Off)
    }

    /// Whether the node's lease advertises the replica to writers picking
    /// peers: open, its journal not broken by a failed write, and the node
    /// not leaving.
    #[must_use]
    pub fn advertises(&self) -> bool {
        !self.leaving() && self.replica().is_some_and(|r| !r.stats().broken)
    }

    /// Whether the journal is still replaying.
    pub(crate) fn starting(&self) -> bool {
        matches!(self.state(), State::Starting)
    }

    /// The replica, once open.
    #[must_use]
    pub fn replica(&self) -> Option<Arc<QuorumReplica>> {
        match self.state() {
            State::Open(r) => Some(r),
            _ => None,
        }
    }

    fn count(&self, action: usize, outcome: usize) {
        if let Some(c) = self.counts.get(action).and_then(|a| a.get(outcome)) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The `serverless_quorum_log` stats section: `None` on a node that
    /// runs no replica.
    #[must_use]
    pub fn stats_json(&self) -> Option<String> {
        use std::fmt::Write as _;
        let state = self.state();
        let stats = match &state {
            State::Open(r) => Some(r.stats()),
            _ => None,
        };
        let name = match &state {
            State::Off => return None,
            State::Starting => "starting",
            State::Open(_) if stats.is_some_and(|s| s.broken) => "broken",
            State::Open(_) => "open",
            State::Unprovable => "off",
        };
        // ALLOC: one short JSON object, per stats call.
        let mut out = format!("{{\"state\":\"{name}\",\"actions\":{{");
        for (i, (action, counts)) in ACTIONS.iter().zip(&self.counts).enumerate() {
            let sep = if i == 0 { "" } else { "," };
            let _ = write!(out, "{sep}\"{action}\":{{");
            let mut first = true;
            for (outcome, c) in OUTCOMES.iter().zip(counts) {
                let n = c.load(Ordering::Relaxed);
                if n > 0 {
                    let sep = if first { "" } else { "," };
                    let _ = write!(out, "{sep}\"{outcome}\":{n}");
                    first = false;
                }
            }
            out.push('}');
        }
        out.push('}');
        if let Some(s) = stats {
            let _ = write!(
                out,
                ",\"journal_bytes\":{},\"segments\":{},\"live_entries\":{},\"writers\":{},\"groups\":{},\"entries\":{}",
                s.journal_bytes, s.segments, s.live_entries, s.writers, s.groups, s.entries
            );
        }
        out.push('}');
        Some(out)
    }
}
