//! What follows a native call that outlives its deadline
//! (`serverless.plugins.native.stuck_action`, ADR 0080 section 6): a hung
//! thread cannot be killed soundly, so `quarantine` leaves it running and
//! counts it, and once the node holds `max_stuck` of them it exits as `exit`
//! does at once: the node drains and ends with [`STUCK_EXIT_STATUS`], for its
//! supervisor to restart it.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The process status of a node that ended because of stuck native calls,
/// distinct from a failure (1), a refused configuration (2) and a second
/// signal (130).
pub const STUCK_EXIT_STATUS: u8 = 3;

/// The action a stuck call leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StuckAction {
    /// Leave the thread running and count it.
    Quarantine,
    /// Drain the node and end the process.
    Exit,
}

/// The node's stuck-call settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeStuck {
    /// `serverless.plugins.native.stuck_action`.
    pub action: StuckAction,
    /// `serverless.plugins.native.max_stuck`: the leaked threads, across the
    /// node's libraries, that turn `quarantine` into `exit`.
    pub max_stuck: u32,
}

impl Default for NativeStuck {
    fn default() -> Self {
        Self {
            action: StuckAction::Quarantine,
            max_stuck: 4,
        }
    }
}

/// Counts the node's stuck calls and acts on each.
pub struct StuckPolicy {
    settings: NativeStuck,
    leaked: AtomicU32,
    exiting: AtomicBool,
    exit: Box<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for StuckPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StuckPolicy")
            .field("settings", &self.settings)
            .field("leaked", &self.leaked())
            .finish_non_exhaustive()
    }
}

impl StuckPolicy {
    /// A policy that calls `exit` once, when a stuck call should end the node.
    pub fn new(settings: NativeStuck, exit: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            settings,
            leaked: AtomicU32::new(0),
            exiting: AtomicBool::new(false),
            exit: Box::new(exit),
        }
    }

    /// Records one stuck call; answers whether the node is now exiting.
    pub fn stuck(&self) -> bool {
        let leaked = self.leaked.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let exit = self.settings.action == StuckAction::Exit || leaked >= self.settings.max_stuck;
        if exit && !self.exiting.swap(true, Ordering::SeqCst) {
            (self.exit)();
        }
        exit
    }

    /// Stuck calls recorded so far, whose threads were left running.
    pub fn leaked(&self) -> u32 {
        self.leaked.load(Ordering::SeqCst)
    }
}

static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Whether a stuck call asked the node to end; the binary then exits with
/// [`STUCK_EXIT_STATUS`] after retiring.
pub fn stuck_exit_requested() -> bool {
    EXIT_REQUESTED.load(Ordering::SeqCst)
}

/// The production exit: records the request and sends the process the
/// signal that starts its drain, as an operator's stop would.
pub fn request_exit() {
    EXIT_REQUESTED.store(true, Ordering::SeqCst);
    #[cfg(unix)]
    let _ = signal_hook::low_level::raise(signal_hook::consts::SIGTERM);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::{NativeStuck, StuckAction, StuckPolicy};

    fn policy(action: StuckAction, max_stuck: u32) -> (StuckPolicy, Arc<AtomicU32>) {
        let exits = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&exits);
        let p = StuckPolicy::new(NativeStuck { action, max_stuck }, move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        (p, exits)
    }

    #[test]
    fn quarantine_counts_and_turns_into_exit_at_max_stuck_once() {
        let (p, exits) = policy(StuckAction::Quarantine, 4);
        for n in 1..4 {
            assert!(!p.stuck(), "{n} leaked: still serving");
            assert_eq!(exits.load(Ordering::SeqCst), 0);
        }
        assert!(p.stuck(), "the fourth turns into exit");
        assert!(p.stuck(), "and stays exiting");
        assert_eq!(exits.load(Ordering::SeqCst), 1, "exit is asked once");
        assert_eq!(p.leaked(), 5);
        assert!(format!("{p:?}").contains("leaked: 5"));
    }

    #[test]
    fn exit_ends_the_node_at_the_first_stuck_call() {
        let (p, exits) = policy(StuckAction::Exit, 4);
        assert!(p.stuck());
        assert_eq!(exits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_default_is_quarantine_up_to_four() {
        let d = NativeStuck::default();
        assert_eq!((d.action, d.max_stuck), (StuckAction::Quarantine, 4));
    }
}
