//! The stripe watcher: one held call at a time on the change stripes'
//! feed, so the index cache confirms a stripe it read without reading it
//! again, and sees a change as soon as the feed names it.
//!
//! It runs only while lookups use it: the first lookup starts it, and it
//! stops after one window with none, so an idle node makes no call. It
//! keeps:
//!
//! - `chain_start`: when the answer to the head call arrived. A stripe read
//!   that began after it saw every change up to the head token. (The head
//!   call's send time would not do: a change committed between the send and
//!   the head's arrival is in no answer.)
//! - `confirmed`: when the last answered call of the chain whose page was
//!   whole was **sent**. Its token covers the store's committed state when
//!   it arrived, so every change committed before `confirmed` is in an
//!   answer already received.
//! - per stripe, when an answer naming it last arrived.
//!
//! A stripe view read at `r` is still the stripe's value at `confirmed`
//! when `chain_start <= r` and no answer named the stripe after `r`: a
//! change named before `r` committed before `r`, so the view holds it. The
//! proof needs the stripes and the feed on one linearizable store.
//! `TooOld`, an error, or a stop ends the chain; the next call starts again
//! from the head after a backoff of 1 s, doubling to 30 s. A store with no
//! feed stops the watcher for good: the cache reads stripes as before.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oss_blob::StateStore;
use oss_blob::state::Watched;
use oss_meta::STRIPES;

/// The longest a call is held.
pub const MAX_HOLD: Duration = Duration::from_secs(20);

/// The most changes one answer carries.
const PAGE: usize = 1_024;

/// Nanoseconds since the watcher's base; 0 is never.
type Stamp = u64;

/// Watches the change stripes' keys on a store with a feed.
pub struct StripeWatch {
    shared: Arc<Shared>,
}

struct Shared {
    store: Arc<dyn StateStore>,
    prefix: String,
    hold: Duration,
    idle: Duration,
    base: Instant,
    last_use: AtomicU64,
    running: AtomicBool,
    no_feed: AtomicBool,
    stopping: AtomicBool,
    // The chain's start and confirmation, read and written together so a
    // confirmation is never taken from one chain and its start from another.
    chain: Mutex<Chain>,
    page: usize,
    named: [AtomicU64; STRIPES],
    calls: AtomicU64,
    // Wakes a backoff sleep at stop.
    sleep: (Mutex<()>, Condvar),
}

impl StripeWatch {
    /// Watches `<base>index-changes/` on `store`, for a cache that trusts
    /// a confirmation for `window`: calls are held `window / 3` (at most
    /// [`MAX_HOLD`]), so a confirmation is never a window old while the
    /// watcher answers.
    #[must_use]
    pub fn new(store: Arc<dyn StateStore>, base: &str, window: Duration) -> Self {
        Self::build(store, base, window, PAGE)
    }

    fn build(store: Arc<dyn StateStore>, base: &str, window: Duration, page: usize) -> Self {
        let hold = window.checked_div(3).unwrap_or_default().min(MAX_HOLD);
        Self {
            shared: Arc::new(Shared {
                store,
                // ALLOC: once a node, the prefix.
                prefix: format!("{base}{}", oss_format::CHANGES_PREFIX),
                hold,
                idle: window,
                base: Instant::now(),
                last_use: AtomicU64::new(0),
                running: AtomicBool::new(false),
                no_feed: AtomicBool::new(false),
                stopping: AtomicBool::new(false),
                chain: Mutex::new(Chain::default()),
                page,
                named: std::array::from_fn(|_| AtomicU64::new(0)),
                calls: AtomicU64::new(0),
                sleep: (Mutex::new(()), Condvar::new()),
            }),
        }
    }

    /// A watcher asking for at most `page` changes a call, so a test can
    /// cut pages.
    #[cfg(test)]
    pub(super) fn with_page(
        store: Arc<dyn StateStore>,
        base: &str,
        window: Duration,
        page: usize,
    ) -> Self {
        Self::build(store, base, window, page)
    }

    /// A lookup is using the watcher: starts it when it is not running.
    pub fn touch(&self) {
        let s = &self.shared;
        if s.no_feed.load(Ordering::Acquire) || s.stopping.load(Ordering::Acquire) {
            return;
        }
        s.last_use.store(s.stamp(Instant::now()), Ordering::Release);
        if s.running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let shared = Arc::clone(s);
            let spawned = thread::Builder::new()
                .name("stripe-watch".into())
                .spawn(move || shared.run());
            if spawned.is_err() {
                s.running.store(false, Ordering::Release);
            }
        }
    }

    /// When the stripe a view read at `read_started` holds is confirmed
    /// unchanged to, if later than the read; `None` when the watcher cannot
    /// say.
    #[must_use]
    pub fn confirm(&self, stripe: usize, read_started: Instant) -> Option<Instant> {
        let s = &self.shared;
        let r = s.stamp_floor(read_started)?;
        let chain = s.lock_chain();
        // Loaded under the chain's lock: an answer stores its namings
        // before it takes the lock to confirm. The read began after the
        // chain started and after the stripe was last named, and the
        // confirmation is newer than the read.
        let named = s.named.get(stripe)?.load(Ordering::Acquire);
        if chain.start == 0 || chain.start > r || named > r || chain.confirmed <= r {
            return None;
        }
        s.base.checked_add(Duration::from_nanos(chain.confirmed))
    }

    /// Whether an answer named `stripe` after `at`: what was read before
    /// may be stale.
    #[must_use]
    pub fn named_after(&self, stripe: usize, at: Instant) -> bool {
        let s = &self.shared;
        let named = s.named.get(stripe).map_or(0, |n| n.load(Ordering::Acquire));
        named != 0 && s.stamp_floor(at).is_none_or(|at| named > at)
    }

    /// Calls made so far.
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.shared.calls.load(Ordering::Acquire)
    }

    /// Whether the watcher's thread is running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    /// Whether a chain has started: the head call was answered, so a change
    /// committed from now on is named by a later answer.
    #[cfg(test)]
    pub(super) fn chain_started(&self) -> bool {
        self.shared.lock_chain().start != 0
    }
}

impl Drop for StripeWatch {
    fn drop(&mut self) {
        let _held = self
            .shared
            .sleep
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.shared.stopping.store(true, Ordering::Release);
        self.shared.sleep.1.notify_all();
    }
}

/// A chain of answered calls: when its head answer arrived, and the send
/// time of its last whole answer; 0 for none.
#[derive(Default, Clone, Copy)]
struct Chain {
    start: Stamp,
    confirmed: Stamp,
}

impl Shared {
    fn lock_chain(&self) -> std::sync::MutexGuard<'_, Chain> {
        self.chain.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `at` in nanoseconds since the base, rounded up: at least 1.
    fn stamp(&self, at: Instant) -> Stamp {
        let n = at.saturating_duration_since(self.base).as_nanos();
        u64::try_from(n).unwrap_or(u64::MAX).saturating_add(1)
    }

    /// `at` as a stamp for a read's start: `None` before the base, when no
    /// answer the watcher holds can be ordered after it.
    fn stamp_floor(&self, at: Instant) -> Option<Stamp> {
        let n = at.checked_duration_since(self.base)?.as_nanos();
        Some(u64::try_from(n).unwrap_or(u64::MAX))
    }

    fn end_chain(&self) {
        *self.lock_chain() = Chain::default();
    }

    fn idle(&self) -> bool {
        let last = self.last_use.load(Ordering::Acquire);
        let now = self.stamp(Instant::now());
        let idle = u64::try_from(self.idle.as_nanos()).unwrap_or(u64::MAX);
        now.saturating_sub(last) > idle
    }

    fn run(self: Arc<Self>) {
        let mut token: Option<u64> = None;
        let mut backoff = Duration::from_secs(1);
        while !self.stopping.load(Ordering::Acquire) && !self.idle() {
            let sent = Instant::now();
            self.calls.fetch_add(1, Ordering::AcqRel);
            let hold = if token.is_some() {
                self.hold
            } else {
                Duration::ZERO
            };
            match self.store.watch(&self.prefix, token, self.page, hold) {
                Ok(Some(Watched::Changes {
                    events,
                    token: next,
                    more,
                })) => {
                    let arrived = self.stamp(Instant::now());
                    for event in &events {
                        if let Some(n) = self.stripe_of(&event.key) {
                            n.fetch_max(arrived, Ordering::AcqRel);
                        }
                    }
                    let mut chain = self.lock_chain();
                    if token.is_none() {
                        *chain = Chain {
                            start: arrived,
                            confirmed: 0,
                        };
                    } else if !more {
                        let sent = self.stamp_floor(sent).unwrap_or(0);
                        chain.confirmed = chain.confirmed.max(sent);
                    }
                    drop(chain);
                    token = Some(next);
                    backoff = Duration::from_secs(1);
                }
                Ok(None) => {
                    self.no_feed.store(true, Ordering::Release);
                    break;
                }
                Ok(Some(Watched::TooOld)) | Err(_) => {
                    token = None;
                    self.end_chain();
                    let wait = self.sleep.0.lock().unwrap_or_else(PoisonError::into_inner);
                    let _ = self.sleep.1.wait_timeout_while(wait, backoff, |()| {
                        !self.stopping.load(Ordering::Acquire)
                    });
                    backoff = backoff.saturating_mul(2).min(Duration::from_secs(30));
                }
            }
        }
        self.end_chain();
        self.running.store(false, Ordering::Release);
        // A lookup between the last idle check and the flag above started
        // nothing; it starts the watcher at its next touch.
    }

    fn stripe_of(&self, key: &str) -> Option<&AtomicU64> {
        let n: usize = key
            .strip_prefix(self.prefix.as_str())?
            .strip_prefix("stripe-")?
            .parse()
            .ok()?;
        self.named.get(n)
    }
}
