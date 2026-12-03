//! The worker threads a hedged GET's legs run on: started when none is idle,
//! ended after [`WORKER_IDLE`] without a leg, so an idle node holds none.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use crate::hedge_get::MAX_IN_FLIGHT;

/// A worker's thread stack: a leg's buffer, and the store call's frames.
const STACK: usize = 256 * 1024;

/// How long a worker waits for another leg before its thread ends.
const WORKER_IDLE: Duration = Duration::from_secs(30);

pub(crate) type Job = Box<dyn FnOnce() + Send>;

/// The threads legs run on: started when no worker is idle, ended after
/// [`WORKER_IDLE`] without a leg.
pub(crate) struct Workers {
    jobs: Mutex<mpsc::Receiver<Job>>,
    send: mpsc::SyncSender<Job>,
    /// Workers waiting for a leg that no submit has claimed.
    idle: AtomicUsize,
}

impl Workers {
    pub(crate) fn new() -> Arc<Self> {
        let (send, jobs) = mpsc::sync_channel(MAX_IN_FLIGHT);
        Arc::new(Self {
            jobs: Mutex::new(jobs),
            send,
            idle: AtomicUsize::new(0),
        })
    }

    /// Runs `job` on an idle worker, or on a new one. `false` when no thread
    /// could start; the job was dropped unrun.
    pub(crate) fn submit(self: &Arc<Self>, job: Job) -> bool {
        if self
            .idle
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
        {
            return self.send.send(job).is_ok();
        }
        let pool = Arc::clone(self);
        // ALLOC: one worker thread, at most `MAX_IN_FLIGHT` of them.
        std::thread::Builder::new()
            .name("get-hedge".into())
            .stack_size(STACK)
            .spawn(move || pool.work(job))
            .is_ok()
    }

    fn work(&self, first: Job) {
        let mut job = first;
        loop {
            job();
            self.idle.fetch_add(1, Ordering::AcqRel);
            // The deadline is taken before the lock: idle workers queue on
            // it, and each must leave on time, not one after another.
            let deadline = Instant::now().checked_add(WORKER_IDLE);
            let next = {
                let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                jobs.recv_timeout(
                    deadline.map_or(WORKER_IDLE, |d| d.saturating_duration_since(Instant::now())),
                )
            };
            match next {
                Ok(next) => job = next,
                Err(_) => {
                    // Leave, unless a submit claimed this worker: its job
                    // is on its way.
                    if self
                        .idle
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                        .is_ok()
                    {
                        return;
                    }
                    let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                    match jobs.recv() {
                        Ok(next) => job = next,
                        Err(_) => return,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_leg_reuses_the_worker_the_first_left_idle() {
        let workers = Workers::new();
        let (tx, rx) = mpsc::sync_channel(4);
        let mut threads = Vec::new();
        for _ in 0..2 {
            let tx = tx.clone();
            assert!(workers.submit(Box::new(move || {
                let _ = tx.send(std::thread::current().id());
            })));
            threads.push(rx.recv_timeout(Duration::from_secs(5)).expect("ran"));
            // The worker counts itself idle again once its leg is done.
            while workers.idle.load(Ordering::Acquire) == 0 {
                std::thread::yield_now();
            }
        }
        assert_eq!(threads.first(), threads.get(1));
    }

    #[test]
    fn workers_run_one_leg_each_when_none_is_idle() {
        let workers = Workers::new();
        let (tx, rx) = mpsc::sync_channel(4);
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        for _ in 0..2 {
            let (tx, gate) = (tx.clone(), Arc::clone(&gate));
            assert!(workers.submit(Box::new(move || {
                let (open, cv) = &*gate;
                let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
                while !*open {
                    open = cv.wait(open).unwrap_or_else(PoisonError::into_inner);
                }
                let _ = tx.send(std::thread::current().id());
            })));
        }
        *gate.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        gate.1.notify_all();
        let a = rx.recv_timeout(Duration::from_secs(5)).expect("first");
        let b = rx.recv_timeout(Duration::from_secs(5)).expect("second");
        assert_ne!(a, b, "two legs at once ran on two threads");
    }
}
