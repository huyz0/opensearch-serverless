//! Running the groups of one bulk slice together, on threads the node bounds.

use std::sync::PoisonError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

/// The most threads one slice adds to the one it runs on.
pub(super) const SLICE_THREADS: usize = 32;
/// The most threads all slices of a node add at once; a slice that finds
/// them taken runs on fewer, down to its own thread alone.
pub(super) const NODE_THREADS: usize = 128;

/// How many groups a slice runs at once: the most it may, and no more than
/// the limiter has room to admit (`room` is its limit less what is in
/// flight, `None` with no limiter), so a bulk over many shards is not
/// refused by its own groups.
pub(super) fn width(jobs: usize, room: Option<usize>) -> usize {
    jobs.min(SLICE_THREADS.saturating_add(1))
        .min(room.unwrap_or(usize::MAX))
        .max(1)
}

/// Holds the groups applied here to the limiter's room, while groups bound
/// for other nodes (which take none of it) run beside them: a thread past
/// the room waits for one to finish rather than being refused for it.
pub(super) struct Gate {
    open: Mutex<usize>,
    freed: Condvar,
}

/// A place taken in a [`Gate`], given back when dropped.
pub(super) struct Pass<'a>(&'a Gate);

impl Gate {
    /// A gate letting `limit` through at once, at least one.
    pub(super) fn new(limit: usize) -> Self {
        Self {
            open: Mutex::new(limit.max(1)),
            freed: Condvar::new(),
        }
    }

    /// Waits for a place.
    pub(super) fn enter(&self) -> Pass<'_> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while *open == 0 {
            open = self
                .freed
                .wait(open)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *open = open.saturating_sub(1);
        Pass(self)
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let mut open = self.0.open.lock().unwrap_or_else(PoisonError::into_inner);
        *open = open.saturating_add(1);
        self.0.freed.notify_one();
    }
}

/// Threads taken from the node's count, given back when dropped.
struct Taken<'a> {
    count: &'a AtomicUsize,
    n: usize,
}

impl<'a> Taken<'a> {
    /// Up to `want` threads of the `cap`, as many as are free.
    fn up_to(count: &'a AtomicUsize, cap: usize, want: usize) -> Self {
        let mut n = 0;
        // The closure always answers, so the update cannot fail.
        let _ = count.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            n = want.min(cap.saturating_sub(used));
            Some(used.saturating_add(n))
        });
        Self { count, n }
    }

    /// One thread could not be started: give it back.
    fn give_back(&mut self) {
        if self.n > 0 {
            self.n = self.n.saturating_sub(1);
            self.count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.count.fetch_sub(self.n, Ordering::AcqRel);
    }
}

/// Runs `run` over every job, `width` at a time (this thread is one), and
/// answers in the order of the jobs. A job that panics fails the call after
/// the others have finished, as a serial loop would stop at it.
pub(super) fn fan_out<T: Sync, R: Send>(
    jobs: &[T],
    width: usize,
    node_threads: &AtomicUsize,
    node_cap: usize,
    run: &(dyn Fn(&T) -> R + Sync),
) -> Vec<R> {
    // ALLOC: one answer a group of the slice.
    let answers: Vec<Mutex<Option<R>>> = jobs.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let (Some(job), Some(answer)) = (jobs.get(at), answers.get(at)) else {
                break;
            };
            let done = run(job);
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(done);
        }
    };
    let mut taken = Taken::up_to(node_threads, node_cap, width.saturating_sub(1));
    std::thread::scope(|scope| {
        for _ in 0..taken.n {
            // A thread that cannot start leaves its share to the others.
            if std::thread::Builder::new()
                .spawn_scoped(scope, work)
                .is_err()
            {
                taken.give_back();
                break;
            }
        }
        work();
    });
    answers
        .into_iter()
        .filter_map(|a| a.into_inner().unwrap_or_else(PoisonError::into_inner))
        // ALLOC: one answer a group of the slice.
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::*;

    /// Jobs finishing in reverse order still answer in the jobs' order, and
    /// no more than `width` run at once.
    #[test]
    fn answers_keep_job_order_and_width_bounds_the_peak() {
        let jobs: Vec<u64> = (0..40).collect();
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let node = AtomicUsize::new(0);
        let out = fan_out(&jobs, 8, &node, NODE_THREADS, &|j| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(2 + (40 - *j) / 4));
            running.fetch_sub(1, Ordering::SeqCst);
            *j * 10
        });
        assert_eq!(out, (0..40).map(|j| j * 10).collect::<Vec<_>>());
        assert!(peak.load(Ordering::SeqCst) <= 8, "{peak:?}");
        assert!(peak.load(Ordering::SeqCst) > 1, "{peak:?}");
        assert_eq!(node.load(Ordering::SeqCst), 0);
    }

    /// A node's count of added threads caps a slice that asks for more, and
    /// is whole again afterwards.
    #[test]
    fn the_node_cap_bounds_added_threads() {
        let jobs: Vec<u64> = (0..20).collect();
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let node = AtomicUsize::new(0);
        fan_out(&jobs, 20, &node, 2, &|_| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(3));
            running.fetch_sub(1, Ordering::SeqCst);
        });
        assert!(peak.load(Ordering::SeqCst) <= 3, "{peak:?}");
        assert_eq!(node.load(Ordering::SeqCst), 0);
        // A cap of none runs on the calling thread alone.
        let peak2 = AtomicUsize::new(0);
        fan_out(&jobs, 20, &node, 0, &|_| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak2.fetch_max(now, Ordering::SeqCst);
            running.fetch_sub(1, Ordering::SeqCst);
        });
        assert_eq!(peak2.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_panicking_job_fails_the_call_and_gives_the_threads_back() {
        let jobs: Vec<u64> = (0..6).collect();
        let node = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let result = std::panic::catch_unwind(|| {
            fan_out(&jobs, 4, &node, NODE_THREADS, &|j| {
                if *j == 3 {
                    panic!("a group failed");
                }
                done.fetch_add(1, Ordering::SeqCst);
            })
        });
        assert!(result.is_err());
        assert_eq!(done.load(Ordering::SeqCst), 5);
        assert_eq!(node.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_gate_lets_its_limit_through_at_once_and_no_more() {
        let gate = Gate::new(2);
        let inside = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let jobs: Vec<u64> = (0..8).collect();
        fan_out(&jobs, 8, &AtomicUsize::new(0), NODE_THREADS, &|_| {
            let _pass = gate.enter();
            let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(10));
            inside.fetch_sub(1, Ordering::SeqCst);
        });
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert_eq!(
            *gate.open.lock().expect("lock"),
            2,
            "every place is given back"
        );
        assert_eq!(*Gate::new(0).open.lock().expect("lock"), 1, "at least one");
    }

    #[test]
    fn width_is_bounded_by_the_slice_cap_and_the_limiters_room() {
        assert_eq!(width(0, None), 1);
        assert_eq!(width(1, None), 1);
        assert_eq!(width(5, None), 5);
        assert_eq!(width(500, None), SLICE_THREADS + 1);
        assert_eq!(width(500, Some(6)), 6);
        assert_eq!(width(500, Some(0)), 1);
        assert_eq!(width(3, Some(100)), 3);
    }
}
