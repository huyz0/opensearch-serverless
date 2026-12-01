//! The thread that drains the reclaim queue.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::DeleteService;
use crate::restore_background::BackgroundRestores;

/// Decides, each tick, whether this node drains the queue: a fleet drains
/// with one node, so a drain that finds nothing is one LIST for the fleet and
/// not one for each node.
#[derive(Clone)]
pub struct DrainGate(Arc<dyn Fn() -> bool + Send + Sync>);

impl DrainGate {
    /// A gate that opens when `open` answers true.
    pub fn new(open: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(open))
    }

    /// Whether this tick drains.
    pub fn is_open(&self) -> bool {
        (self.0)()
    }
}

impl std::fmt::Debug for DrainGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DrainGate")
    }
}

/// Runs [`DeleteService::drain`] every interval until dropped.
pub struct DrainTimer {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
    restores: Option<Arc<BackgroundRestores>>,
}

impl DrainTimer {
    /// Starts the thread: one drain every `every`. A failed drain is tried
    /// again next tick; its intents are kept.
    pub fn spawn(service: Arc<DeleteService>, every: Duration) -> Self {
        Self::spawn_gated(service, every, None)
    }

    /// As [`Self::spawn`], draining only on the ticks `gate` is open; none
    /// drains on every tick.
    pub fn spawn_gated(
        service: Arc<DeleteService>,
        every: Duration,
        gate: Option<DrainGate>,
    ) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("reclaim-drain".to_owned())
            .spawn(move || {
                let (flag, wake) = &*signal;
                loop {
                    let stopped = flag.lock().unwrap_or_else(PoisonError::into_inner);
                    // Waits only while not stopped: a stop sent before the wait began
                    // is not lost.
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, every, |stopped| !*stopped)
                        .unwrap_or_else(PoisonError::into_inner);
                    if *stopped {
                        return;
                    }
                    drop(stopped);
                    if gate.as_ref().is_none_or(DrainGate::is_open) {
                        let _ = service.drain();
                    }
                }
            })
            .ok();
        Self {
            stop,
            thread,
            restores: None,
        }
    }

    /// Drains `restores` when this timer is dropped: the node's shutdown
    /// stops the background copies before the reclaim thread ends.
    #[must_use]
    pub fn with_restores(mut self, restores: Option<Arc<BackgroundRestores>>) -> Self {
        self.restores = restores;
        self
    }
}

impl Drop for DrainTimer {
    fn drop(&mut self) {
        // Copies stop first: what a cancelled copy deletes is not left for
        // a reclaim that no longer runs.
        if let Some(restores) = &self.restores {
            let _ = restores.drain();
        }
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
