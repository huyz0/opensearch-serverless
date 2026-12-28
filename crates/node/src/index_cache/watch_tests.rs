//! The index cache with a stripe watcher (docs/specs/state-change-feed,
//! AC-3 to AC-6): no stripe read again while the feed names no change, a
//! change seen before the window ends, nothing confirmed across a broken
//! chain or a head call that raced a change, and no calls while idle.

// ARITH: test durations and counts are small constants; an overflow panics
// the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oss_blob::state::{MemState, MeteredState, StateCounts, StateOp, Watched};
use oss_blob::{BlobResult, BlobState, Emulator, RegisterRead, StateStore, SwapOutcome};
use oss_blob::{BlobStore, ListPage};
use oss_meta::{ChangeKind, ChangeStripes};

use super::{CachedIndex, IndexCache, Lookup, StripeWatch};

/// What the head call does while it is held: a delay, and a step run
/// after it arrived.
type HeadDelay = Option<(Duration, Box<dyn FnOnce() + Send>)>;

/// A store over `MemState` that can delay the head call, refuse watches,
/// or keep no feed.
struct Rig {
    inner: MemState,
    head_delay: Mutex<HeadDelay>,
    too_old: AtomicBool,
    broken: AtomicBool,
    cut: AtomicBool,
    no_feed: bool,
    watches: AtomicU64,
}

impl Rig {
    fn new() -> Self {
        Self {
            inner: MemState::new(1 << 20),
            head_delay: Mutex::new(None),
            too_old: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            no_feed: false,
            watches: AtomicU64::new(0),
        }
    }
}

impl StateStore for Rig {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.inner.read(key, buf)
    }
    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.swap(key, expected, value)
    }
    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.create(key, value)
    }
    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete(key, expected)
    }
    // LIST: passes a test page on.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: a test page.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
    fn watch(
        &self,
        prefix: &str,
        after: Option<u64>,
        max: usize,
        hold: Duration,
    ) -> BlobResult<Option<Watched>> {
        self.watches.fetch_add(1, Ordering::SeqCst);
        if self.no_feed {
            return Ok(None);
        }
        if self.broken.load(Ordering::SeqCst) {
            return Err(oss_blob::BlobError::Unavailable);
        }
        if self.cut.load(Ordering::SeqCst) && after.is_some() {
            // Every page says more follow: none covers committed state.
            return Ok(match self.inner.watch(prefix, after, max, hold)? {
                Some(Watched::Changes { events, token, .. }) => Some(Watched::Changes {
                    events,
                    token,
                    more: true,
                }),
                other => other,
            });
        }
        if self.too_old.load(Ordering::SeqCst) && after.is_some() {
            return Ok(Some(Watched::TooOld));
        }
        if after.is_none() {
            // Arrives at the store now, answers after `delay`, having run
            // `meanwhile` (a change) after it arrived.
            let delayed = self.head_delay.lock().unwrap().take();
            if let Some((delay, meanwhile)) = delayed {
                thread::sleep(delay);
                meanwhile();
                let answer = self.inner.watch(prefix, None, max, hold);
                thread::sleep(delay);
                return answer;
            }
        }
        self.inner.watch(prefix, after, max, hold)
    }
}

const WINDOW: Duration = Duration::from_millis(600);

fn stripes(state: Arc<dyn StateStore>) -> ChangeStripes {
    ChangeStripes::new(Arc::new(Emulator::new(1 << 20, 1)), "")
        .unwrap()
        .with_state(state)
}

/// A cache over `rig`'s stripes, counted, watched; and the counts.
fn cache(rig: &Arc<Rig>, window: Duration) -> (IndexCache, Arc<StateCounts>) {
    let counts = Arc::new(StateCounts::new("memory"));
    let metered: Arc<dyn StateStore> = Arc::new(MeteredState::new(
        Arc::clone(rig) as Arc<dyn StateStore>,
        Arc::clone(&counts),
    ));
    let watch = StripeWatch::new(Arc::clone(rig) as Arc<dyn StateStore>, "", window);
    let cache = IndexCache::new(stripes(metered), window, Box::new(Instant::now)).with_watch(watch);
    (cache, counts)
}

fn kept(index: &str) -> CachedIndex {
    CachedIndex::Effort {
        uuid: index.into(),
        effort: Some(7),
    }
}

/// Looks `logs` up, filling it on a miss; whether it was a hit.
fn look(cache: &IndexCache) -> bool {
    match cache.lookup_knn_effort("logs", "u1") {
        Lookup::Hit(_) => true,
        Lookup::Miss(stamp) => {
            cache.keep("logs", &kept("u1"), stamp);
            false
        }
        Lookup::Uncached => false,
    }
}

fn eventually(mut cond: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if cond() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    cond()
}

fn watch_of(cache: &IndexCache) -> &StripeWatch {
    cache.watch.as_ref().unwrap()
}

#[test]
fn with_no_change_a_stripe_is_read_once_over_many_windows() {
    let rig = Arc::new(Rig::new());
    let (cache, counts) = cache(&rig, WINDOW);
    assert!(!look(&cache));
    // The first read began before the watcher's chain did, so it is read
    // once more after a window; from then on the feed confirms it.
    let began = Instant::now();
    let mut settled = None;
    while began.elapsed() < WINDOW * 6 {
        look(&cache);
        if settled.is_none() && began.elapsed() > WINDOW * 2 {
            settled = Some(counts.count(StateOp::Read));
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(look(&cache), "confirmed by the feed");
    let reads = counts.count(StateOp::Read);
    assert_eq!(Some(reads), settled, "no stripe read again");
    assert!(reads <= 2, "{reads} stripe reads");
    // One held call a hold (a third of the window), plus the head.
    let calls = watch_of(&cache).calls();
    assert!(calls <= 6 * 3 + 3, "{calls} calls");
}

#[test]
fn a_change_another_node_makes_is_seen_before_the_window_ends() {
    let rig = Arc::new(Rig::new());
    let (cache, counts) = cache(&rig, Duration::from_secs(30));
    assert!(!look(&cache));
    assert!(eventually(|| look(&cache)));
    // A change made before the head call is answered is in no answer: the
    // window alone (30 s) would show it.
    started(watch_of(&cache));
    let reads = counts.count(StateOp::Read);
    stripes(Arc::clone(&rig) as Arc<dyn StateStore>)
        .bump("logs", ChangeKind::Changed)
        .unwrap();
    let began = Instant::now();
    assert!(
        eventually(|| !look(&cache)),
        "the change is seen within the window"
    );
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(counts.count(StateOp::Read) > reads, "the stripe read again");
}

/// Keeps `watch` in use until its head call is answered: a change from
/// then on is named by an answer, and a stripe read from then on can be
/// confirmed. A fixed wait is not enough on a loaded runner, where the
/// watcher's thread may not run for longer than any wait a test can afford.
fn started(watch: &StripeWatch) {
    assert!(
        eventually(|| {
            watch.touch();
            watch.chain_started()
        }),
        "the watcher's head call was answered"
    );
}

/// Keeps `watch` in use for `long`.
fn keep_using(watch: &StripeWatch, long: Duration) {
    let began = Instant::now();
    while began.elapsed() < long {
        watch.touch();
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_broken_chain_confirms_nothing_read_before_it_broke() {
    for (name, break_it) in [
        (
            "an error",
            (|r: &Rig| r.broken.store(true, Ordering::SeqCst)) as fn(&Rig),
        ),
        ("too old", |r: &Rig| r.too_old.store(true, Ordering::SeqCst)),
    ] {
        let rig = Arc::new(Rig::new());
        let watch = StripeWatch::new(Arc::clone(&rig) as Arc<dyn StateStore>, "", WINDOW);
        let s = stripes(Arc::clone(&rig) as Arc<dyn StateStore>);
        let stripe = ChangeStripes::stripe_of("logs");
        started(&watch);
        let r = s.read(stripe).unwrap().read_started;
        assert!(
            eventually(|| {
                watch.touch();
                watch.confirm(stripe, r).is_some()
            }),
            "{name}: confirmed while whole"
        );
        break_it(&rig);
        assert!(
            eventually(|| {
                watch.touch();
                watch.confirm(stripe, r).is_none()
            }),
            "{name}: the broken chain's confirmation is gone"
        );
        keep_using(&watch, WINDOW * 2);
        assert_eq!(watch.confirm(stripe, r), None, "{name}: and stays gone");
    }
}

#[test]
fn a_cut_page_confirms_nothing() {
    let rig = Arc::new(Rig::new());
    rig.cut.store(true, Ordering::SeqCst);
    let watch = StripeWatch::with_page(Arc::clone(&rig) as Arc<dyn StateStore>, "", WINDOW, 1);
    let s = stripes(Arc::clone(&rig) as Arc<dyn StateStore>);
    let stripe = ChangeStripes::stripe_of("logs");
    started(&watch);
    let r = s.read(stripe).unwrap().read_started;
    keep_using(&watch, WINDOW * 2);
    assert!(
        rig.watches.load(Ordering::SeqCst) > 2,
        "calls were answered"
    );
    assert_eq!(watch.confirm(stripe, r), None);
}

#[test]
fn a_dropped_watcher_stops_calling() {
    let rig = Arc::new(Rig::new());
    // A long window: only the drop can stop it soon. Holds are 1 s.
    let watch = StripeWatch::new(
        Arc::clone(&rig) as Arc<dyn StateStore>,
        "",
        Duration::from_secs(3),
    );
    keep_using(&watch, Duration::from_millis(100));
    drop(watch);
    // At most the held call in flight finishes.
    thread::sleep(Duration::from_millis(1_500));
    let calls = rig.watches.load(Ordering::SeqCst);
    thread::sleep(Duration::from_millis(1_500));
    assert_eq!(rig.watches.load(Ordering::SeqCst), calls);
}

#[test]
fn a_change_racing_the_head_call_is_never_confirmed_away() {
    let rig = Arc::new(Rig::new());
    let watch = StripeWatch::new(Arc::clone(&rig) as Arc<dyn StateStore>, "", WINDOW);
    let s = stripes(Arc::clone(&rig) as Arc<dyn StateStore>);
    let stripe = ChangeStripes::stripe_of("logs");
    let read_started = Arc::new(Mutex::new(None));
    {
        // While the head call is held at the store: a stripe read starts,
        // then a change lands, then the head answers past the change.
        let read_started = Arc::clone(&read_started);
        let s = stripes(Arc::clone(&rig) as Arc<dyn StateStore>);
        *rig.head_delay.lock().unwrap() = Some((
            Duration::from_millis(50),
            Box::new(move || {
                *read_started.lock().unwrap() = Some(s.read(stripe).unwrap().read_started);
                s.bump("logs", ChangeKind::Changed).unwrap();
            }),
        ));
    }
    watch.touch();
    assert!(eventually(|| read_started.lock().unwrap().is_some()));
    let r = read_started.lock().unwrap().unwrap();
    // Let several answers arrive: none names the change, which the head's
    // token already covered.
    let began = Instant::now();
    while began.elapsed() < WINDOW {
        watch.touch();
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(watch.confirm(stripe, r), None, "the stale view stays stale");
    // A read after the chain began is confirmed.
    let fresh = s.read(stripe).unwrap().read_started;
    assert!(eventually(|| {
        watch.touch();
        watch.confirm(stripe, fresh).is_some()
    }));
}

#[test]
fn an_idle_node_stops_its_watcher_and_a_store_with_no_feed_stops_it_for_good() {
    let rig = Arc::new(Rig::new());
    let (cache, _) = cache(&rig, Duration::from_millis(300));
    look(&cache);
    assert!(watch_of(&cache).running());
    assert!(eventually(|| !watch_of(&cache).running()), "idle: stopped");
    let calls = rig.watches.load(Ordering::SeqCst);
    thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.watches.load(Ordering::SeqCst), calls, "no calls idle");
    look(&cache);
    assert!(
        eventually(|| rig.watches.load(Ordering::SeqCst) > calls),
        "restarted"
    );

    let none = Arc::new(Rig {
        no_feed: true,
        ..Rig::new()
    });
    let watch = StripeWatch::new(Arc::clone(&none) as Arc<dyn StateStore>, "", WINDOW);
    watch.touch();
    assert!(eventually(|| !watch.running()));
    watch.touch();
    thread::sleep(Duration::from_millis(100));
    assert_eq!(none.watches.load(Ordering::SeqCst), 1, "never asked again");
}

#[test]
fn over_an_object_store_the_watcher_asks_nothing_of_the_bucket() {
    let bucket = Arc::new(Emulator::new(1 << 20, 1));
    let watch = StripeWatch::new(Arc::new(BlobState::new(bucket.clone())), "", WINDOW);
    watch.touch();
    assert!(eventually(|| !watch.running()));
    assert_eq!(bucket.meter().total(), 0);
}
