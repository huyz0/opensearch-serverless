//! Restarting a group whose driver failed. A disk error is final for a
//! driver (it never goes on with a log it could not write), but not for the
//! replica: its directory recovers like after a crash, so the node tears the
//! failed driver down and opens the directory again, pausing longer after
//! each failed try.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::children::{ChildStarter, Running};
use super::handlers::ServiceSlot;
use super::link::ReplicaOutbound;
use super::service::Service;

/// The first pause after a failed reopen.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
/// The longest pause between tries.
const MAX_PAUSE: Duration = Duration::from_secs(30);

impl ChildStarter {
    /// Takes over a group started outside the starter (the root), so a
    /// failed driver is restarted like any other.
    pub fn adopt(
        &self,
        group: u64,
        dir: PathBuf,
        service: Arc<Service>,
        out: Arc<ReplicaOutbound>,
        slot: Arc<ServiceSlot>,
    ) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Running {
                group,
                dir,
                service,
                out,
                slot,
            });
    }

    /// Starts a thread that, every `every`, restarts the groups whose driver
    /// failed ([`Self::restart_failed`]); [`Self::stop`] ends it.
    ///
    /// # Errors
    /// The thread cannot start.
    pub fn supervise(self: &Arc<Self>, every: Duration) -> std::io::Result<()> {
        let me = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("state-supervise".to_owned())
            .spawn(move || {
                let slice = Duration::from_millis(100).min(every);
                let mut waited = Duration::ZERO;
                while !me.stopped.load(Ordering::SeqCst) {
                    thread::sleep(slice);
                    waited = waited.saturating_add(slice);
                    if waited >= every {
                        waited = Duration::ZERO;
                        me.restart_failed();
                    }
                }
            })?;
        *self
            .supervisor
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(handle);
        Ok(())
    }

    /// Tears down every group whose driver failed and opens the ones that are
    /// down and due again from their directories. Returns how many were
    /// started.
    pub fn restart_failed(&self) -> usize {
        let failed: Vec<_> = {
            let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            let mut gone = Vec::new();
            let mut i = 0;
            while i < running.len() {
                if running.get(i).is_some_and(|r| r.service.failed()) {
                    gone.push(running.remove(i));
                } else {
                    i = i.saturating_add(1);
                }
            }
            gone
        };
        for r in failed {
            // Out of the set first: calls to it are turned away, not parked.
            self.groups.remove(r.group);
            r.slot.clear();
            r.service.stop();
            r.out.stop();
            self.down
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(r.group, (r.dir.clone(), Instant::now(), FIRST_PAUSE));
        }
        let now = Instant::now();
        let due: Vec<(u64, PathBuf, Duration)> = self
            .down
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, (_, at, _))| *at <= now)
            .map(|(id, (dir, _, pause))| (*id, dir.clone(), *pause))
            .collect();
        let mut started = 0_usize;
        for (id, dir, pause) in due {
            if self.stopped.load(Ordering::SeqCst) || self.is_dropped(id) {
                self.down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                continue;
            }
            // One start of a group at a time, whoever asks.
            if !self
                .starting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id)
            {
                continue;
            }
            let done = self.start_in(&dir, id, &[], None, false);
            self.starting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            let mut down = self.down.lock().unwrap_or_else(PoisonError::into_inner);
            if done.is_ok() {
                down.remove(&id);
                started = started.saturating_add(1);
            } else {
                let next = pause.saturating_mul(2).min(MAX_PAUSE);
                let at = Instant::now()
                    .checked_add(next)
                    .unwrap_or_else(Instant::now);
                down.insert(id, (dir, at, next));
            }
        }
        started
    }
}
