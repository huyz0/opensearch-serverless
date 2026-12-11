//! What one request's store requests cost: counters that live for a request
//! that asked to see them, and the thread scope the meter's tap adds to.
//!
//! A scope is set on the thread serving the request and, through
//! [`capture`] and [`enter`], on each thread that does store work for it. A
//! thread with no scope adds nothing anywhere.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::op::{PriceClass, S3Op};

#[path = "cost_peers.rs"]
mod legs;
use crate::usage::ONE_REQUEST;
pub use legs::{Leg, NAMED as PEER_NAMED, OTHERS as PEER_OTHERS, PeerTimer, peer_call};

/// A part of a request whose thread time is added up, whichever threads
/// spend it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// Inside a store call: the wait for the object store, or for the local
    /// disk store.
    Store,
    /// Inside one shard's query, rendering excluded. Behind a fan-out over
    /// shards it includes the shard's open; for an index of one shard the
    /// open comes before it.
    Shard,
    /// Opening a shard that was not held: its commit, its files, its
    /// prefetch.
    Open,
    /// Reading the descriptor again to see whether a held shard may still
    /// answer.
    Recheck,
}

impl Part {
    /// Every part, in slot order.
    pub const ALL: [Part; 4] = [Part::Store, Part::Shard, Part::Open, Part::Recheck];

    fn slot(self) -> usize {
        match self {
            Part::Store => 0,
            Part::Shard => 1,
            Part::Open => 2,
            Part::Recheck => 3,
        }
    }
}

/// The store requests and body bytes made for one request, and where its
/// time went.
#[derive(Debug)]
pub struct RequestCost {
    requests: [AtomicU64; S3Op::ALL.len()],
    bytes_read: AtomicU64,
    bytes_written: AtomicU64,
    began: Instant,
    /// Nanoseconds from `began` to the first fan-out, plus one; 0 until one
    /// started.
    first_fan_out: AtomicU64,
    /// Thread nanoseconds in store calls when the first fan-out started.
    store_before_fan_out: AtomicU64,
    /// Nanoseconds the fan-outs took, added up.
    fan_out_nanos: AtomicU64,
    part_nanos: [AtomicU64; Part::ALL.len()],
    part_calls: [AtomicU64; Part::ALL.len()],
    /// The calls made to other nodes.
    pub(crate) legs: legs::Legs,
}

impl Default for RequestCost {
    fn default() -> Self {
        Self {
            requests: std::array::from_fn(|_| AtomicU64::new(0)),
            bytes_read: AtomicU64::new(0),
            bytes_written: AtomicU64::new(0),
            began: Instant::now(),
            first_fan_out: AtomicU64::new(0),
            store_before_fan_out: AtomicU64::new(0),
            fan_out_nanos: AtomicU64::new(0),
            part_nanos: std::array::from_fn(|_| AtomicU64::new(0)),
            part_calls: std::array::from_fn(|_| AtomicU64::new(0)),
            legs: legs::Legs::default(),
        }
    }
}

impl RequestCost {
    /// Counters at zero, shared by every thread working for the request.
    #[must_use]
    pub fn new() -> Arc<Self> {
        // ALLOC: one counter set a request that asked, freed with it.
        Arc::new(Self::default())
    }

    /// Thousandths of a request of `op`.
    pub fn milli_requests(&self, op: S3Op) -> u64 {
        self.requests[op.index()].load(Ordering::Relaxed)
    }

    /// Whole requests of `op`, a share rounded to the nearest.
    pub fn requests(&self, op: S3Op) -> u64 {
        self.milli_requests(op)
            .saturating_add(ONE_REQUEST / 2)
            .checked_div(ONE_REQUEST)
            .unwrap_or(0)
    }

    /// Nanoseconds since the request began.
    pub fn elapsed_nanos(&self) -> u64 {
        nanos(self.began.elapsed())
    }

    /// Nanoseconds from the request's start to its first fan-out over
    /// shards; none if it made no fan-out.
    pub fn coordinate_nanos(&self) -> Option<u64> {
        self.first_fan_out.load(Ordering::Relaxed).checked_sub(1)
    }

    /// Thread nanoseconds in store calls before the first fan-out: the part
    /// of the coordination spent waiting for the store.
    pub fn coordinate_store_nanos(&self) -> u64 {
        self.store_before_fan_out.load(Ordering::Relaxed)
    }

    /// Nanoseconds the request's fan-outs took, added up: the wait for the
    /// slowest shard of each.
    pub fn fan_out_nanos(&self) -> u64 {
        self.fan_out_nanos.load(Ordering::Relaxed)
    }

    /// Thread nanoseconds spent in `part`, over every thread that worked
    /// for the request.
    pub fn part_nanos(&self, part: Part) -> u64 {
        self.part_nanos[part.slot()].load(Ordering::Relaxed)
    }

    /// How many times `part` was entered.
    pub fn part_calls(&self, part: Part) -> u64 {
        self.part_calls[part.slot()].load(Ordering::Relaxed)
    }

    /// Whether the request read from the store: a read that reached it
    /// rather than a cache.
    pub fn read_store(&self) -> bool {
        [S3Op::Get, S3Op::GetRange, S3Op::Head]
            .iter()
            .any(|op| self.milli_requests(*op) > 0)
    }

    /// Where the request's data came from, by the furthest it went:
    /// `cold_open` if it opened a shard, `store` if it read the store, else
    /// `memory`.
    pub fn source_label(&self) -> &'static str {
        if self.part_calls(Part::Open) > 0 {
            "cold_open"
        } else if self.read_store() {
            "store"
        } else {
            "memory"
        }
    }

    /// Body bytes read.
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }

    /// Body bytes written.
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Relaxed)
    }

    /// The price of everything counted, in thousandths of a PUT, as the
    /// ledger prices it: PUT, COPY and LIST one, GET and HEAD 0.08, DELETE
    /// nothing.
    pub fn cost_milli_units(&self) -> u64 {
        let mut puts = 0u64;
        let mut gets = 0u64;
        for op in S3Op::ALL {
            match op.price_class() {
                PriceClass::PutClass => puts = puts.saturating_add(self.milli_requests(op)),
                PriceClass::GetClass => gets = gets.saturating_add(self.milli_requests(op)),
                PriceClass::Free => {}
            }
        }
        puts.saturating_add(gets.saturating_mul(8) / 100)
    }
}

/// What a thread's store requests are counted for.
#[derive(Clone, Debug)]
pub enum Scope {
    /// One request's counters.
    One(Arc<RequestCost>),
    /// Work that serves several requests, such as a commit window's append:
    /// each member gets its weight's share of every request and byte.
    Split(Arc<Split>),
}

/// The members of a splitting scope and the total their weights are shares of.
#[derive(Debug)]
pub struct Split {
    members: Vec<(Arc<RequestCost>, u64)>,
    total: u64,
}

impl Scope {
    /// A scope that gives each of `members` its weight over `total`. A
    /// total past the members' weights is the part of the work that no
    /// asking request owns, and is counted nowhere.
    #[must_use]
    pub fn split(members: Vec<(Arc<RequestCost>, u64)>, total: u64) -> Self {
        // ALLOC: one split a commit window that has an asking writer.
        Self::Split(Arc::new(Split {
            members,
            total: total.max(1),
        }))
    }
}

thread_local! {
    /// What this thread is doing store work for, if a request asked.
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

/// The request scope of this thread, to be [`enter`]ed on a thread it hands
/// store work to. A thread in a splitting scope has none: carry it with
/// [`capture_scope`].
#[must_use]
pub fn capture() -> Option<Arc<RequestCost>> {
    SCOPE.with(|s| match s.borrow().as_ref() {
        Some(Scope::One(cost)) => Some(Arc::clone(cost)),
        _ => None,
    })
}

/// The scope of this thread, of either kind, to be [`enter_scope`]d on a
/// thread it hands store work to.
#[must_use]
pub fn capture_scope() -> Option<Scope> {
    SCOPE.with(|s| s.borrow().clone())
}

/// Restores the scope a call replaced when it ends, also on unwind.
#[must_use = "the scope ends when the guard drops"]
pub struct ScopeGuard(Option<Scope>);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        SCOPE.with(|s| *s.borrow_mut() = previous);
    }
}

/// Makes `cost` the scope of this thread until the guard drops.
pub fn enter(cost: Option<Arc<RequestCost>>) -> ScopeGuard {
    enter_scope(cost.map(Scope::One))
}

/// Makes `scope` the scope of this thread until the guard drops.
pub fn enter_scope(scope: Option<Scope>) -> ScopeGuard {
    ScopeGuard(SCOPE.with(|s| s.replace(scope)))
}

/// No scope on this thread until the guard drops: work that serves many
/// requests, such as a commit window's append, is no one request's.
pub fn suspend() -> ScopeGuard {
    enter(None)
}

/// `n` of something, scaled by `weight` over `total`.
fn share(n: u64, weight: u64, total: u64) -> u64 {
    u64::try_from(
        u128::from(n)
            .saturating_mul(u128::from(weight))
            .checked_div(u128::from(total))
            .unwrap_or(0),
    )
    .unwrap_or(u64::MAX)
}

/// Adds `n` to this thread's scope through `add`: all of it to one
/// request, or each member's share to its own.
fn for_each(n: u64, add: impl Fn(&RequestCost, u64)) {
    SCOPE.with(|s| match s.borrow().as_ref() {
        Some(Scope::One(cost)) => add(cost, n),
        Some(Scope::Split(split)) => {
            for (cost, weight) in &split.members {
                add(cost, share(n, *weight, split.total));
            }
        }
        None => {}
    });
}

fn nanos(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// Adds the time since its creation to a part of the request on drop.
#[must_use = "the time is added when the timer drops"]
pub struct Timer(Option<(Arc<RequestCost>, Part, Instant)>);

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some((cost, part, began)) = self.0.take() {
            cost.part_nanos[part.slot()].fetch_add(nanos(began.elapsed()), Ordering::Relaxed);
            cost.part_calls[part.slot()].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Times `part` on this thread until the timer drops; nothing when the
/// thread works for no single request.
pub fn timed(part: Part) -> Timer {
    Timer(capture().map(|cost| (cost, part, Instant::now())))
}

/// Marks a fan-out over shards until the guard drops: the time before the
/// first one is the request's coordination, the time inside each the wait
/// for its slowest shard.
#[must_use = "the fan-out ends when the guard drops"]
pub struct FanOut(Option<(Arc<RequestCost>, Instant)>);

impl Drop for FanOut {
    fn drop(&mut self) {
        if let Some((cost, began)) = self.0.take() {
            cost.fan_out_nanos
                .fetch_add(nanos(began.elapsed()), Ordering::Relaxed);
        }
    }
}

/// Starts a fan-out on this thread's request, if it has one.
pub fn fan_out() -> FanOut {
    FanOut(capture().map(|cost| {
        let at = cost.elapsed_nanos().saturating_add(1);
        // Only the first fan-out sets the coordination time.
        if cost
            .first_fan_out
            .compare_exchange(0, at, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            cost.store_before_fan_out
                .store(cost.part_nanos(Part::Store), Ordering::Relaxed);
        }
        (cost, Instant::now())
    }))
}

/// Adds one request of `op` to this thread's scope.
pub(crate) fn add_request(op: S3Op) {
    for_each(ONE_REQUEST, |c, n| {
        c.requests[op.index()].fetch_add(n, Ordering::Relaxed);
    });
}

/// Adds `n` body bytes read to this thread's scope.
pub(crate) fn add_bytes_read(n: u64) {
    for_each(n, |c, n| {
        c.bytes_read.fetch_add(n, Ordering::Relaxed);
    });
}

/// Adds `n` body bytes written to this thread's scope.
pub(crate) fn add_bytes_written(n: u64) {
    for_each(n, |c, n| {
        c.bytes_written.fetch_add(n, Ordering::Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reports_where_its_time_went() {
        let cost = RequestCost::new();
        let _g = enter(Some(Arc::clone(&cost)));
        assert_eq!(cost.coordinate_nanos(), None);
        std::thread::sleep(std::time::Duration::from_millis(3));
        drop(timed(Part::Store));
        {
            let _fan = fan_out();
            let request = capture();
            std::thread::spawn(move || {
                let _there = enter(request);
                let _t = timed(Part::Shard);
                std::thread::sleep(std::time::Duration::from_millis(2));
            })
            .join()
            .unwrap();
        }
        // The second fan-out does not move the coordination time.
        let first = cost.coordinate_nanos().unwrap();
        drop(fan_out());
        assert_eq!(cost.coordinate_nanos(), Some(first));
        assert!(first >= 3_000_000, "{first}");
        assert!(cost.fan_out_nanos() >= 2_000_000);
        assert!(cost.part_nanos(Part::Shard) >= 2_000_000);
        assert_eq!(cost.part_calls(Part::Shard), 1);
        assert_eq!(cost.part_calls(Part::Open), 0);
        // The sleep before the store call is coordination time, not store time:
        // whatever the store call itself took, the rest holds the whole sleep.
        assert!(
            first.saturating_sub(cost.coordinate_store_nanos()) >= 3_000_000,
            "{first}"
        );
        assert!(!cost.read_store());
        add_request(S3Op::GetRange);
        assert!(cost.read_store());
    }

    #[test]
    fn a_thread_with_no_request_times_nothing() {
        assert!(capture().is_none());
        drop(timed(Part::Store));
        drop(fan_out());
    }

    // docs/specs/request-cost-scope AC-6
    #[test]
    fn a_share_rounds_to_the_nearest_whole_request() {
        let cost = RequestCost::default();
        for (milli, whole) in [(0, 0), (499, 0), (500, 1), (1_499, 1), (1_500, 2)] {
            cost.requests[S3Op::Get.index()].store(milli, Ordering::Relaxed);
            assert_eq!(cost.requests(S3Op::Get), whole, "{milli}");
        }
    }

    // docs/specs/request-cost-window AC-1
    #[test]
    fn a_splitting_scope_gives_each_member_its_weights_share() {
        let (a, b) = (RequestCost::new(), RequestCost::new());
        {
            let _g = enter_scope(Some(Scope::split(
                vec![(Arc::clone(&a), 1), (Arc::clone(&b), 3)],
                4,
            )));
            add_request(S3Op::Put);
            add_bytes_written(400);
        }
        assert_eq!(
            (a.milli_requests(S3Op::Put), b.milli_requests(S3Op::Put)),
            (250, 750)
        );
        assert_eq!((a.bytes_written(), b.bytes_written()), (100, 300));
        // Outside a scope nothing is added anywhere.
        add_request(S3Op::Put);
        assert_eq!(a.milli_requests(S3Op::Put), 250);
        // A total past the members' weights leaves the rest unreported.
        let c = RequestCost::new();
        {
            let _g = enter_scope(Some(Scope::split(vec![(Arc::clone(&c), 1)], 3)));
            add_request(S3Op::Put);
        }
        assert_eq!(c.milli_requests(S3Op::Put), 333);
    }

    // docs/specs/request-cost-window AC-2
    #[test]
    fn a_splitting_scope_carries_to_another_thread_and_ends_with_its_guard() {
        let a = RequestCost::new();
        let scope = Scope::split(vec![(Arc::clone(&a), 1), (RequestCost::new(), 1)], 2);
        {
            let _g = enter_scope(Some(scope));
            let carried = capture_scope();
            std::thread::spawn(move || {
                let _g = enter_scope(carried);
                add_request(S3Op::Get);
            })
            .join()
            .unwrap();
            assert_eq!(a.milli_requests(S3Op::Get), 500);
            // The single-request capture does not see a split.
            assert!(capture().is_none());
        }
        // A panic inside a guarded scope leaves the thread with none.
        let caught = std::panic::catch_unwind(|| {
            let _g = enter_scope(Some(Scope::split(vec![(RequestCost::new(), 1)], 1)));
            panic!("inside");
        });
        assert!(caught.is_err());
        add_request(S3Op::Get);
        assert_eq!(a.milli_requests(S3Op::Get), 500);
    }
}
