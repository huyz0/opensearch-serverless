//! A hedged ranged GET: the same request sent a second time when the first is
//! slow, answering with whichever lands first (docs/specs/blob-get-hedge).
//!
//! Only a ranged GET of at most [`MAX_HEDGE_BYTES`] is hedged: a page-cache
//! miss, which is the read a slow object-store tail hurts. The range is
//! staged in memory, reserved from the node's `Transport` pool before it is
//! allocated, so the caller's sink is fed by one leg, whole, after it
//! landed: a sink never sees a byte twice, and a leg that fails midway is
//! never seen. Each leg runs on a worker thread, kept for 30 s after
//! its last leg so a miss does not pay to start one; the caller waits on a
//! channel and a leg that loses is left to finish. A GET that cannot be
//! hedged within the bounds goes through as it would have.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_types::settings::Source;

use crate::chunk::{ChunkSink, ChunkSource};
use crate::cost;
use crate::error::{BlobError, BlobResult};
use crate::hedge_delay::HedgeDelay;
use crate::hedge_workers::{Job, Workers};
use crate::meter::Meter;
use crate::register::{RegisterRead, SwapOutcome};
use crate::settings::{GET_HEDGE_AFTER_MILLIS, GET_HEDGE_ENABLED};
use crate::store::{BlobStore, ByteRange, CreateOutcome, GetOutcome, ListPage, ObjectMeta};

/// The longest range a hedged GET stages, and so the most it holds twice.
pub const MAX_HEDGE_BYTES: u64 = 1 << 20;

/// The most legs, across all hedged GETs, in flight at once.
pub const MAX_IN_FLIGHT: usize = 256;

/// The chunk buffer a leg reads through; on its thread's stack.
const LEG_BUFFER: usize = 32 * 1024;

/// What hedging has done since the node started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HedgeStats {
    /// GETs that took the hedged path.
    pub hedged: u64,
    /// Second requests sent.
    pub sent: u64,
    /// Second requests that answered first.
    pub won: u64,
    /// Legs run, the first requests included.
    pub legs: u64,
}

/// The switch, the delay and the counters of a node's hedged GETs, shared by
/// the store and the settings that steer it.
#[derive(Debug, Default)]
pub struct GetHedge {
    enabled: AtomicBool,
    delay: HedgeDelay,
    hedged: AtomicU64,
    sent: AtomicU64,
    won: AtomicU64,
    legs: AtomicU64,
}

impl GetHedge {
    /// A hedge that is off.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the switch and the delay from `source`; a snapshot with a value
    /// out of bounds changes nothing.
    ///
    /// # Errors
    ///
    /// The setting's message when a value is refused.
    pub fn apply(&self, source: &dyn Source) -> Result<(), String> {
        let enabled = GET_HEDGE_ENABLED.get(source).map_err(|e| e.message)?;
        let after = GET_HEDGE_AFTER_MILLIS.get(source).map_err(|e| e.message)?;
        let after = Duration::from_millis(u64::try_from(after).unwrap_or(0));
        self.delay
            .configure(if enabled { after } else { Duration::ZERO });
        self.enabled.store(enabled, Ordering::Release);
        Ok(())
    }

    /// Whether GETs are hedged.
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// How long a GET of `bytes` waits before it is sent again.
    pub fn delay(&self, bytes: u64) -> Duration {
        self.delay.delay(bytes)
    }

    /// What hedging has done so far.
    pub fn stats(&self) -> HedgeStats {
        HedgeStats {
            hedged: self.hedged.load(Ordering::Relaxed),
            sent: self.sent.load(Ordering::Relaxed),
            won: self.won.load(Ordering::Relaxed),
            legs: self.legs.load(Ordering::Relaxed),
        }
    }
}

/// A claim on one of the legs [`HedgedGets`] allows in flight, given back
/// when dropped.
struct Permit(Arc<AtomicUsize>);

impl Permit {
    fn take(in_flight: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let mut now = in_flight.load(Ordering::Acquire);
        loop {
            if now >= max {
                return None;
            }
            match in_flight.compare_exchange_weak(
                now,
                now.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(Arc::clone(in_flight))),
                Err(actual) => now = actual,
            }
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a leg that landed holds: the bytes, and the memory reserved for them.
struct Staged {
    bytes: Vec<u8>,
    outcome: GetOutcome,
    _reservation: Reservation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    First,
    Second,
}

type Answer = (Which, BlobResult<Staged>);

/// A [`BlobStore`] that hedges the ranged GETs of the store it wraps, as
/// [`GetHedge`] says, and forwards every other call.
pub struct HedgedGets<S> {
    inner: Arc<S>,
    hedge: Arc<GetHedge>,
    budget: MemoryBudget,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: usize,
    workers: Arc<Workers>,
}

impl<S> std::fmt::Debug for HedgedGets<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HedgedGets")
    }
}

impl<S: BlobStore + 'static> HedgedGets<S> {
    /// Hedges `inner`'s ranged GETs as `hedge` says, staging each range in
    /// memory reserved from `budget`'s `Transport` pool.
    pub fn new(inner: Arc<S>, hedge: Arc<GetHedge>, budget: MemoryBudget) -> Self {
        Self {
            inner,
            hedge,
            budget,
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: MAX_IN_FLIGHT,
            workers: Workers::new(),
        }
    }

    /// At most `n` legs in flight at once instead of [`MAX_IN_FLIGHT`].
    #[must_use]
    pub fn with_max_in_flight(mut self, n: usize) -> Self {
        self.max_in_flight = n.min(MAX_IN_FLIGHT);
        self
    }

    /// The switch, delay and counters this store reads.
    pub fn hedge(&self) -> &Arc<GetHedge> {
        &self.hedge
    }

    /// Starts one leg: a GET of `range` of `key`, staged, answering on `tx`.
    /// `false` when no leg is allowed or none could start.
    fn leg(
        &self,
        which: Which,
        key: &Arc<str>,
        range: ByteRange,
        tx: &mpsc::SyncSender<Answer>,
    ) -> bool {
        let len = match range {
            ByteRange::From { len, .. } => len,
            ByteRange::Full => return false,
        };
        let Ok(size) = usize::try_from(len) else {
            return false;
        };
        let Some(permit) = Permit::take(&self.in_flight, self.max_in_flight) else {
            return false;
        };
        let Ok(reservation) = self.budget.try_reserve(Pool::Transport, size) else {
            return false;
        };
        let (inner, key, tx, scope) = (
            Arc::clone(&self.inner),
            Arc::clone(key),
            tx.clone(),
            cost::capture_scope(),
        );
        // ALLOC: one boxed job a leg, at most `max_in_flight` at once.
        let job: Job = Box::new(move || {
            let _scope = cost::enter_scope(scope);
            let _permit = permit;
            // ALLOC: the range, at most `MAX_HEDGE_BYTES`, reserved above.
            let mut bytes = Vec::with_capacity(size);
            let mut buf = [0u8; LEG_BUFFER];
            let answer = inner
                .get(&key, range, &mut buf, &mut |chunk: &[u8]| {
                    bytes.extend_from_slice(chunk);
                    Ok(())
                })
                .map(|outcome| Staged {
                    bytes,
                    outcome,
                    _reservation: reservation,
                });
            let _ = tx.send((which, answer));
        });
        let started = self.workers.submit(job);
        if started {
            self.hedge.legs.fetch_add(1, Ordering::Relaxed);
        }
        started
    }

    /// The hedged GET: the first leg now, a second when the delay passes.
    fn hedged(
        &self,
        key: &str,
        range: ByteRange,
        len: u64,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let delay = self.hedge.delay(len);
        if delay.is_zero() {
            // Switched off between the caller's check and here.
            return self.inner.get(key, range, buf, sink);
        }
        let started = Instant::now();
        // ALLOC: the key, shared by both legs.
        let key: Arc<str> = Arc::from(key);
        // Room for both answers, so a leg that loses never blocks sending.
        let (tx, rx) = mpsc::sync_channel::<Answer>(2);
        if !self.leg(Which::First, &key, range, &tx) {
            return self.inner.get(&key, range, buf, sink);
        }
        self.hedge.hedged.fetch_add(1, Ordering::Relaxed);
        let sent_second = match rx.recv_timeout(delay) {
            Ok((_, answer)) => {
                drop(tx);
                return self.finish(answer, len, started, buf, sink);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(BlobError::Unavailable),
            Err(mpsc::RecvTimeoutError::Timeout) => self.leg(Which::Second, &key, range, &tx),
        };
        drop(tx);
        if sent_second {
            self.hedge.sent.fetch_add(1, Ordering::Relaxed);
        }
        let (which, answer) = rx.recv().map_err(|_| BlobError::Unavailable)?;
        let answer = match answer {
            Err(e) if sent_second && !is_final(&e) => {
                // The other leg may still land.
                let (which, later) = rx.recv().map_err(|_| BlobError::Unavailable)?;
                self.won_by(which, &later);
                later
            }
            other => {
                self.won_by(which, &other);
                other
            }
        };
        self.finish(answer, len, started, buf, sink)
    }

    fn won_by(&self, which: Which, answer: &BlobResult<Staged>) {
        if which == Which::Second && answer.is_ok() {
            self.hedge.won.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Hands a landed leg's bytes to the sink, and notes how long it took.
    fn finish(
        &self,
        answer: BlobResult<Staged>,
        len: u64,
        started: Instant,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let staged = answer?;
        self.hedge.delay.note_took(started.elapsed(), len);
        for chunk in staged.bytes.chunks(buf.len().max(1)) {
            sink.accept(chunk)?;
        }
        Ok(staged.outcome)
    }
}

/// An answer another request cannot change.
fn is_final(e: &BlobError) -> bool {
    matches!(
        e,
        BlobError::NotFound
            | BlobError::InvalidRange
            | BlobError::InvalidArgument(_)
            | BlobError::Denied
    )
}

impl<S: BlobStore + 'static> BlobStore for HedgedGets<S> {
    fn meter(&self) -> &Meter {
        self.inner.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        match range {
            ByteRange::From { len, .. }
                if len > 0 && len <= MAX_HEDGE_BYTES && !buf.is_empty() && self.hedge.enabled() =>
            {
                self.validate_key(key)?;
                self.hedged(key, range, len, buf, sink)
            }
            _ => self.inner.get(key, range, buf, sink),
        }
    }

    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        self.inner.put(key, body, buf)
    }

    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        self.inner.create_if_absent(key, body, buf)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        self.inner.head(key)
    }

    fn age_millis(&self, key: &str) -> BlobResult<Option<u64>> {
        self.inner.age_millis(key)
    }

    fn delete(&self, key: &str) -> BlobResult<()> {
        self.inner.delete(key)
    }

    fn delete_many(&self, keys: &[&str]) -> BlobResult<()> {
        self.inner.delete_many(keys)
    }

    // LIST: forwards the trait's one listing; each caller carries its own
    // justification.
    fn list_prefix(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: the caller's one page, passed through.
        self.inner.list_prefix(prefix, start_after, max_keys, visit)
    }

    // LIST: forwards the children listing; each caller carries its own
    // justification.
    fn list_children(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_children: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        self.inner
            .list_children(prefix, start_after, max_children, visit)
    }

    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.inner.read_register(key, buf)
    }

    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.swap_register(key, expected, value)
    }

    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.create_register(key, value)
    }

    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete_register(key, expected)
    }

    fn validate_key(&self, key: &str) -> BlobResult<()> {
        self.inner.validate_key(key)
    }
}
