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
                started: std::time::Instant::now(),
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
        let failed: Vec<u64> = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|r| r.service.failed())
            .map(|r| r.group)
            .collect();
        for id in failed {
            // The group is claimed while it is taken apart, so a drop of it
            // waits instead of deleting a directory a driver still holds.
            if !self
                .starting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id)
            {
                continue;
            }
            let gone = {
                let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
                running
                    .iter()
                    .position(|r| r.group == id && r.service.failed())
                    .map(|i| running.remove(i))
            };
            if let Some(r) = gone {
                // Out of the set first: calls to it are turned away.
                self.groups.remove(r.group);
                r.slot.clear();
                r.service.stop();
                r.out.stop();
                self.health.went_down(r.group);
                self.down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(r.group, (r.dir, Instant::now(), Duration::ZERO));
            }
            self.starting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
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
            // Started by someone else meanwhile (a join, a split): nothing
            // is down.
            if self.stopped.load(Ordering::SeqCst)
                || self.is_dropped(id)
                || self.groups.get(id).is_some()
            {
                self.down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                self.health.forget(id);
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
            // Only a directory that holds a replica is opened: a restart
            // never seeds, clears or joins.
            let done = if dir.join("identity").exists() {
                self.start_in(&dir, id, &[], None, false)
            } else {
                Err(std::io::Error::other("the replica's identity is gone"))
            };
            self.starting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            let mut down = self.down.lock().unwrap_or_else(PoisonError::into_inner);
            if done.is_ok() {
                down.remove(&id);
                self.health.restarted(id);
                started = started.saturating_add(1);
            } else {
                let next = pause.saturating_mul(2).clamp(FIRST_PAUSE, MAX_PAUSE);
                let at = Instant::now()
                    .checked_add(next)
                    .unwrap_or_else(Instant::now);
                down.insert(id, (dir, at, next));
            }
        }
        started
    }
}
