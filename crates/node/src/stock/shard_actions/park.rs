//! Hops parked while they wait for a settled state (spec AC-2d): a hop
//! that would wait for this node's state takes its answer to send later
//! and a copy of its message, and holds no thread while it waits.
//!
//! One thread, started with the first parked hop and gone once none is
//! left, wakes on each settled state, each deadline and every 100 ms for a
//! stop, and hands the parked hops that are due, in the order they were
//! parked, to resume threads (at most [`RESUMERS`], each serving due hops
//! until none is left). Resumed hops run beside the lane's threads, not in
//! its queue: at most [`RESUMERS`] more shard requests at once. Their
//! messages are copies the hop holds, bounded here, not in the transport's
//! budget, whose reservation for the frame ends when the handler returns. A resumed hop is served as one
//! arriving then: its primary is held by now, or it is refused with
//! `NodeClosedException`; past its deadline it is
//! `UnavailableShardsException`, at a stop `NodeClosedException`.
//! Parked hops are bounded by count and by the bytes of their messages;
//! past either a hop waits on its lane thread as before.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oss_stock_wire::shard::ShardId;
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Defer, Handler, Later, Request};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

use super::hop::{self, closed};
use super::mapping_put::Stopping;
use super::refuse;
use super::settled_wait::Seen;

/// The most hops parked at once.
pub(super) const MAX_PARKED: usize = 1_024;
/// The most bytes of parked hops' messages held at once.
pub(super) const MAX_PARKED_BYTES: usize = 32 << 20;
/// The most parked hops served at once, each on a thread of its own.
pub(super) const RESUMERS: usize = 32;
/// How often the parking thread looks at whether the node is stopping.
const STOP_POLL: Duration = Duration::from_millis(100);
/// The bound of a resumed hop's answer: a shard bulk's answer is a few
/// hundred bytes an item. Resume threads hold at most [`RESUMERS`] of them.
const ANSWER_BOUND: usize = 4 << 20;

/// How many hops, and how many bytes of their messages, may be parked.
#[derive(Debug, Clone, Copy)]
pub(super) struct Bounds {
    pub(super) count: usize,
    pub(super) bytes: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            count: MAX_PARKED,
            bytes: MAX_PARKED_BYTES,
        }
    }
}

/// A request's own copy, served again once the hop is due.
struct Owned {
    action: String,
    variable: VariableHeader,
    message: Vec<u8>,
    version: WireVersion,
}

/// A parked hop.
struct Parked {
    shard: ShardId,
    routed: i64,
    until: Instant,
    started: Instant,
    request: Owned,
    later: Later,
    handler: Arc<dyn Handler>,
}

/// Why a parked hop is due.
enum Due {
    Settled,
    Expired(i64),
    Stopping,
}

#[derive(Default)]
struct State {
    parked: Vec<Parked>,
    due: VecDeque<(Parked, Due)>,
    running: usize,
    bytes: usize,
    thread: bool,
}

impl State {
    fn held(&self) -> usize {
        self.parked
            .len()
            .saturating_add(self.due.len())
            .saturating_add(self.running)
    }
}

/// The parked hops of one node.
pub(super) struct Park {
    state: Mutex<State>,
    wake: Condvar,
    bounds: Bounds,
    seen: Arc<Seen>,
    stopping: Stopping,
}

/// What a hop parks with: the shard, the version it was routed with and
/// its deadline.
pub(super) struct Wait<'a> {
    pub(super) shard: &'a ShardId,
    pub(super) routed: i64,
    pub(super) until: Instant,
}

impl Park {
    pub(super) fn new(seen: Arc<Seen>, stopping: Stopping, bounds: Bounds) -> Self {
        Self {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            bounds,
            seen,
            stopping,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the parking thread: a state settled.
    pub(super) fn notify(&self) {
        let _held = self.lock();
        self.wake.notify_all();
    }

    /// Hops parked, due or being served.
    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.lock().held()
    }

    /// Parks `request`, to be served by `handler` once `wait` is due, when
    /// it is not due yet and there is room; true when parked, its answer
    /// then sent later.
    pub(super) fn park(
        self: &Arc<Self>,
        wait: &Wait<'_>,
        request: &Request<'_>,
        defer: &mut Defer<'_>,
        handler: impl FnOnce() -> Arc<dyn Handler>,
    ) -> bool {
        if *self.seen.lock() >= wait.routed || (self.stopping)() {
            return false;
        }
        let mut state = self.lock();
        let bytes = state.bytes.saturating_add(request.message.len());
        if state.held() >= self.bounds.count || bytes > self.bounds.bytes {
            return false;
        }
        // The parking thread first: a hop parked with none to serve it
        // would wait for the next one.
        if !state.thread {
            let park = Arc::clone(self);
            let spawned = thread::Builder::new()
                .name("stock-hop-park".to_owned())
                .spawn(move || park.run());
            if spawned.is_err() {
                return false;
            }
            state.thread = true;
        }
        let Some(later) = defer.take() else {
            return false;
        };
        state.bytes = bytes;
        // ALLOC: one parked hop, at most MAX_PARKED and MAX_PARKED_BYTES of messages.
        state.parked.push(Parked {
            shard: wait.shard.clone(),
            routed: wait.routed,
            until: wait.until,
            started: Instant::now(),
            request: Owned {
                // ALLOC: as above.
                action: request.action.to_owned(),
                variable: request.variable.clone(),
                message: request.message.to_vec(),
                version: request.version,
            },
            later,
            handler: handler(),
        });
        self.wake.notify_all();
        true
    }

    /// The parking thread: moves due hops, in the order they were parked,
    /// to the resume threads until none is held.
    fn run(self: Arc<Self>) {
        loop {
            let mut state = self.lock();
            // Read under `state`: a state settled since is noted before its
            // wake, which waits for this thread's wait.
            let seen = *self.seen.lock();
            let stopping = (self.stopping)();
            let now = Instant::now();
            let parked = std::mem::take(&mut state.parked);
            for hop in parked {
                let due = if stopping {
                    Some(Due::Stopping)
                } else if hop.routed <= seen {
                    Some(Due::Settled)
                } else if now >= hop.until {
                    Some(Due::Expired(seen))
                } else {
                    None
                };
                match due {
                    Some(due) => state.due.push_back((hop, due)),
                    None => state.parked.push(hop),
                }
            }
            let wanted = state.due.len().min(RESUMERS.saturating_sub(state.running));
            state.running = state.running.saturating_add(wanted);
            if state.held() == 0 {
                state.thread = false;
                return;
            }
            let next = state.parked.iter().map(|p| p.until).min();
            drop(state);
            let mut failed = false;
            for _ in 0..wanted {
                let park = Arc::clone(&self);
                let spawned = thread::Builder::new()
                    .name("stock-hop-resume".to_owned())
                    .spawn(move || park.serve_due());
                if spawned.is_err() {
                    failed = true;
                    self.not_spawned();
                }
            }
            let left = next.map_or(STOP_POLL, |until| {
                until.saturating_duration_since(now).min(STOP_POLL)
            });
            let state = self.lock();
            // Due hops a new resume thread could take are handed on at
            // once, unless a thread just failed to start.
            if failed || state.due.is_empty() || state.running >= RESUMERS {
                drop(
                    self.wake
                        .wait_timeout(state, left)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
        }
    }

    /// A resume thread: serves due hops until none is left.
    fn serve_due(self: Arc<Self>) {
        let _done = Done(Arc::clone(&self));
        loop {
            let Some((hop, due)) = self.lock().due.pop_front() else {
                return;
            };
            let len = hop.request.message.len();
            let _freed = Freed(Arc::clone(&self), len);
            resume(hop, &due);
        }
    }

    /// A resume thread that did not start: its slot is given back, and
    /// with no resume thread left the due hops are refused as retryable.
    fn not_spawned(&self) {
        let mut state = self.lock();
        state.running = state.running.saturating_sub(1);
        if state.running > 0 {
            return;
        }
        let due = std::mem::take(&mut state.due);
        for (hop, _) in &due {
            state.bytes = state.bytes.saturating_sub(hop.request.message.len());
        }
        drop(state);
        for (hop, _) in due {
            hop.later.fail(closed(&hop.shard));
        }
    }
}

/// Gives a resume thread's slot back when it ends, a panic included.
struct Done(Arc<Park>);

impl Drop for Done {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.running = state.running.saturating_sub(1);
        self.0.wake.notify_all();
    }
}

/// Gives a served hop's bytes back once it is answered, a panic included.
struct Freed(Arc<Park>, usize);

impl Drop for Freed {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.bytes = state.bytes.saturating_sub(self.1);
    }
}

/// Serves a due hop and sends its answer.
fn resume(parked: Parked, due: &Due) {
    let Parked {
        shard,
        routed,
        until,
        started,
        request,
        later,
        handler,
    } = parked;
    match due {
        Due::Stopping => later.fail(closed(&shard)),
        Due::Expired(seen) => later.fail(refuse::unavailable(
            &shard,
            // ALLOC: one message a hop that timed out.
            &format!(
                "failed to find primary as current cluster state with version [{seen}] is stale (expected at least [{routed}] Timeout: [{}ms]",
                started.elapsed().as_millis()
            ),
        )),
        Due::Settled => {
            let asked = Request {
                action: &request.action,
                variable: &request.variable,
                message: &request.message,
                version: request.version,
            };
            // ALLOC: the answer, at most ANSWER_BOUND.
            let mut answer = Vec::new();
            let served = hop::resumed(until, || {
                handler.handle(&asked, &mut Output::new(&mut answer, ANSWER_BOUND))
            });
            match served {
                Ok(()) => later.answer(&answer),
                Err(e) => later.fail(e),
            }
        }
    }
}
