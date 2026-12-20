//! Snapshots written away from the driver: a node-wide pool of a few
//! threads writes each group's snapshot from a copy of its registers (which
//! shares their values), and the driver cuts the group's log once the file
//! is reported written. The group goes on applying, answering and sending
//! heartbeats meanwhile.

use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use oss_state::host::Host;

use super::Shared;

type Task = Box<dyn FnOnce() + Send>;

/// Snapshots waiting for a writer, at most; one more is written by its
/// group's driver itself. Each group has at most one handed off at a time.
const QUEUED: usize = 1_024;

/// The threads that write the node's state snapshots.
pub struct SnapshotPool {
    tasks: Mutex<SyncSender<Task>>,
}

impl std::fmt::Debug for SnapshotPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotPool").finish_non_exhaustive()
    }
}

impl SnapshotPool {
    /// Starts `threads` writers (at least one). They stop once the pool and
    /// every clone of it are gone and the queue is empty.
    ///
    /// # Errors
    /// A thread could not be spawned.
    pub fn start(threads: usize) -> std::io::Result<Arc<Self>> {
        let (tx, rx) = mpsc::sync_channel::<Task>(QUEUED);
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..threads.max(1) {
            let rx = Arc::clone(&rx);
            thread::Builder::new()
                .name(format!("state-snapshots-{i}"))
                .spawn(move || work(&rx))?;
        }
        Ok(Arc::new(Self {
            tasks: Mutex::new(tx),
        }))
    }

    // Queues `task`, or gives it back when the queue is full or the
    // writers are gone.
    /// Occupies one writer until the returned sender is dropped: for tests
    /// that need a snapshot to stay unwritten.
    #[cfg(test)]
    pub(crate) fn hold(&self) -> SyncSender<()> {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let held = self.submit(Box::new(move || {
            let _ = rx.recv();
        }));
        assert!(held.is_none(), "a writer to hold");
        tx
    }

    fn submit(&self, task: Task) -> Option<Task> {
        let tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        match tasks.try_send(task) {
            Ok(()) => None,
            Err(TrySendError::Full(task) | TrySendError::Disconnected(task)) => Some(task),
        }
    }
}

fn work(rx: &Mutex<Receiver<Task>>) {
    loop {
        let task = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
        match task {
            Ok(task) => task(),
            Err(_) => return,
        }
    }
}

/// Reports a snapshot the pool finished, then hands off one that fell due.
/// False when the host failed (a write or a cut went wrong).
pub(super) fn turn(shared: &Arc<Shared>, host: &mut Host) -> bool {
    let written = lock(shared).written.take();
    if let Some((index, written)) = written
        && host.snapshot_written(index, written).is_err()
    {
        return false;
    }
    let Some(job) = host.take_snapshot_job() else {
        return true;
    };
    let index = job.index();
    let Some(pool) = &shared.settings.snapshots else {
        // A host hands off only when the service has a pool.
        return host.snapshot_written(index, job.run()).is_ok();
    };
    let back = Arc::clone(shared);
    // The watchdog's clock starts when a writer starts, not while queued.
    let task: Task = Box::new(move || {
        back.phase.writing(true);
        let written = job.run();
        back.phase.writing(false);
        lock(&back).written = Some((index, written));
        back.wake.notify_one();
    });
    // With no writer to take it, the driver writes it itself, as without
    // a pool; the result arrives as from a writer.
    if let Some(task) = pool.submit(task) {
        task();
    }
    true
}

/// Waits for the snapshot the pool is writing, if any, and reports it:
/// before an export, and before the driver lets go of the replica's
/// directory. False when the host failed.
pub(super) fn settle(shared: &Shared, host: &mut Host) -> bool {
    // One that fell due in the last batch and was never handed off is
    // written here: nothing else would ever write it.
    if let Some(job) = host.take_snapshot_job() {
        let index = job.index();
        return host.snapshot_written(index, job.run()).is_ok();
    }
    while host.snapshot_in_flight().is_some() {
        let mut q = lock(shared);
        let (index, written) = loop {
            if let Some(w) = q.written.take() {
                break w;
            }
            q = shared.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
        };
        drop(q);
        if host.snapshot_written(index, written).is_err() {
            return false;
        }
    }
    true
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, super::Queues> {
    shared.queues.lock().unwrap_or_else(PoisonError::into_inner)
}
