//! Opening the replica's journal on a thread of its own: actions answer
//! `Starting` meanwhile. A journal another process holds, or a disk error,
//! is tried again with backoff; a journal that cannot be proven leaves the
//! actions answering `Off`, so the replica is never counted.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oss_quorum_log::{OpenError, QuorumReplica};

use super::{ReplicaSlot, State};

/// How an open that may succeed later is tried again.
#[derive(Clone, Debug)]
pub struct OpenRetry {
    /// The first wait.
    pub first: Duration,
    /// The longest wait; each one doubles up to it.
    pub max: Duration,
    /// Set to stop trying. Trying also stops once the slot is closed, or
    /// nothing but the opener holds it (the node's transport server is gone).
    pub stop: Arc<AtomicBool>,
}

impl Default for OpenRetry {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(1),
            max: Duration::from_secs(60),
            stop: Arc::default(),
        }
    }
}

/// Opens the replica with `open` on thread "quorum-log-open", filling
/// `slot` once it answers.
///
/// # Errors
///
/// The thread could not be started.
pub fn start_open(
    slot: Arc<ReplicaSlot>,
    open: Box<dyn FnMut() -> Result<QuorumReplica, OpenError> + Send>,
    retry: OpenRetry,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("quorum-log-open".into())
        .spawn(move || run(&slot, open, &retry))
}

fn run(
    slot: &Arc<ReplicaSlot>,
    mut open: Box<dyn FnMut() -> Result<QuorumReplica, OpenError> + Send>,
    retry: &OpenRetry,
) {
    // At least a millisecond, so a zero wait never spins.
    let mut wait = retry.first.max(Duration::from_millis(1));
    loop {
        let began = Instant::now();
        match open() {
            Ok(replica) => {
                oss_obs::info!(
                    "quorum log replica open",
                    took_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX)
                );
                slot.opened(State::Open(Arc::new(replica)));
                return;
            }
            Err(e @ (OpenError::Locked | OpenError::Io(_))) => {
                oss_obs::warn!(
                    "quorum log replica not open yet, trying again",
                    why = &e.to_string()
                );
            }
            Err(e @ (OpenError::Corrupt(_) | OpenError::Incarnation)) => {
                oss_obs::error!(
                    "quorum log replica off; move its directory aside to rejoin under a new incarnation",
                    why = &e.to_string()
                );
                slot.opened(State::Unprovable);
                return;
            }
        }
        // Sleep in short slices, so a stopping node is not held.
        let until = Instant::now().checked_add(wait);
        while until.is_some_and(|u| Instant::now() < u) {
            if stopped(slot, retry) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20).min(wait));
        }
        if stopped(slot, retry) {
            return;
        }
        wait = wait.saturating_mul(2).min(retry.max);
    }
}

fn stopped(slot: &Arc<ReplicaSlot>, retry: &OpenRetry) -> bool {
    retry.stop.load(Ordering::Relaxed) || Arc::strong_count(slot) == 1 || !slot.starting()
}
