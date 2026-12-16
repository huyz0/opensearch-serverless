//! The drain a node told to stop (`SIGTERM`) runs before it retires, for a
//! load balancer that learns of a stopping node only from its readiness
//! probe. Spec: docs/specs/stop-drain/SPEC.md.

use std::time::Duration;

use super::Readiness;
use crate::lifecycle_bus::Bus;

/// What a stop does before it retires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopDrain {
    /// The wait is 0: the node retires at once, as it always did.
    Off,
    /// The node never became ready, so no load balancer sends to it; it
    /// does not drain, and plugins hear `node.stopping` only if an earlier
    /// drain told them.
    NeverReady,
    /// The node drains and waits this long; zero when a drain started
    /// earlier (an operator's `preStop`) already waited the whole wait.
    Wait {
        /// What is left of the wait.
        left: Duration,
        /// Whether something drained the node before the stop.
        already_draining: bool,
    },
}

impl StopDrain {
    /// How long the stop still waits.
    #[must_use]
    pub fn left(self) -> Duration {
        match self {
            Self::Wait { left, .. } => left,
            Self::Off | Self::NeverReady => Duration::ZERO,
        }
    }
}

/// Starts the drain of a node told to stop, as `POST /_serverless/drain`
/// does (readiness answers 503, the lease drops the `search` role at its next
/// renewal, plugins hear `node.stopping` once), and says how much of `wait`
/// is left, counted from when the node started to drain.
pub fn stop_drain(readiness: &Readiness, events: &Bus, wait: Duration) -> StopDrain {
    if wait.is_zero() {
        return StopDrain::Off;
    }
    if readiness.is_warming() {
        return StopDrain::NeverReady;
    }
    let already_draining = !super::routes::begin(readiness, events);
    let since = readiness.draining_for().unwrap_or_default();
    StopDrain::Wait {
        left: wait.saturating_sub(since),
        already_draining,
    }
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
