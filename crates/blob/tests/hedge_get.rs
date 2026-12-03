//! docs/specs/blob-get-hedge: a ranged GET sent a second time when the first
//! is slow, answering with whichever lands first.

// ARITH: offsets and counts here are small test constants.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::emulator::hold::Release;
use oss_blob::hedge_get::{GetHedge, HedgedGets, MAX_HEDGE_BYTES};
use oss_blob::{BlobError, BlobStore, ByteRange, Emulator, S3Op, SliceSource, cost};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};

const KEY: &str = "shell/blob";
const WAIT: Duration = Duration::from_secs(5);

fn body() -> Vec<u8> {
    (0..4096u32).map(|i| (i % 251) as u8).collect()
}

fn settings(enabled: bool, after_millis: u64) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "serverless.store.get_hedge.enabled".to_owned(),
            enabled.to_string(),
        ),
        (
            "serverless.store.get_hedge.after_millis".to_owned(),
            after_millis.to_string(),
        ),
    ])
}

struct Rig {
    emulator: Arc<Emulator>,
    hedge: Arc<GetHedge>,
    store: HedgedGets<Emulator>,
    budget: MemoryBudget,
}

fn rig(enabled: bool, after_millis: u64, transport_bytes: usize) -> Rig {
    let emulator = Arc::new(Emulator::new(1 << 24, 5));
    let mut buf = [0u8; 512];
    emulator
        .put(KEY, &mut SliceSource::new(&body()), &mut buf)
        .expect("stored");
    let config = BudgetConfig::new(1 << 24)
        .with_pool(Pool::Transport, transport_bytes)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let hedge = Arc::new(GetHedge::new());
    hedge
        .apply(&settings(enabled, after_millis))
        .expect("valid");
    let store = HedgedGets::new(Arc::clone(&emulator), Arc::clone(&hedge), budget.clone());
    Rig {
        emulator,
        hedge,
        store,
        budget,
    }
}

fn read(store: &dyn BlobStore, range: ByteRange) -> Result<Vec<u8>, BlobError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    store.get(KEY, range, &mut buf, &mut |c: &[u8]| {
        out.extend_from_slice(c);
        Ok(())
    })?;
    Ok(out)
}

fn range(start: u64, len: u64) -> ByteRange {
    ByteRange::From { start, len }
}

fn expected(start: usize, len: usize) -> Vec<u8> {
    body()[start..start + len].to_vec()
}

fn gets(r: &Rig) -> u64 {
    r.emulator.meter().count(S3Op::GetRange) + r.emulator.meter().count(S3Op::Get)
}

#[test]
fn ac1_off_sends_the_inner_requests_and_starts_no_thread() {
    let r = rig(false, 20, 1 << 20);
    assert_eq!(
        read(&r.store, range(100, 1000)).unwrap(),
        expected(100, 1000)
    );
    assert_eq!(read(&r.store, ByteRange::Full).unwrap(), body());
    assert_eq!(r.emulator.meter().count(S3Op::GetRange), 1);
    assert_eq!(r.emulator.meter().count(S3Op::Get), 1);
    assert_eq!(r.hedge.stats().legs, 0, "no thread was started");
    assert_eq!(r.hedge.stats().hedged, 0);
    // Other calls forward.
    assert_eq!(r.store.head(KEY).unwrap().unwrap().len, 4096);
    assert_eq!(r.emulator.meter().count(S3Op::Head), 1);
}

#[test]
fn ac2_a_first_answer_inside_the_delay_sends_one_request() {
    let r = rig(true, 2_000, 1 << 20);
    assert_eq!(read(&r.store, range(10, 500)).unwrap(), expected(10, 500));
    assert_eq!(gets(&r), 1);
    let s = r.hedge.stats();
    assert_eq!((s.hedged, s.sent, s.won), (1, 0, 0));
}

#[test]
fn ac3_a_held_first_is_hedged_and_the_second_answers() {
    let r = rig(true, 20, 1 << 20);
    let holds = r.emulator.hold_next(S3Op::GetRange, 1);
    let started = Instant::now();
    assert_eq!(read(&r.store, range(7, 300)).unwrap(), expected(7, 300));
    assert!(started.elapsed() < WAIT, "did not wait for the held leg");
    assert!(holds[0].wait_arrived(WAIT));
    assert_eq!(gets(&r), 2);
    let s = r.hedge.stats();
    assert_eq!((s.hedged, s.sent, s.won), (1, 1, 1));
    holds[0].release(Release::Land);
}

#[test]
fn ac4_a_first_that_answers_after_the_second_was_sent_wins_unhedged() {
    let r = rig(true, 20, 1 << 20);
    // Both legs are held; the first is released first.
    let holds = r.emulator.hold_next(S3Op::GetRange, 2);
    let first = Arc::clone(&holds[0]);
    let second = Arc::clone(&holds[1]);
    let releaser = std::thread::spawn(move || {
        assert!(second.wait_arrived(WAIT), "second leg was sent");
        first.release(Release::Land);
        std::thread::sleep(Duration::from_millis(50));
        second.release(Release::Land);
    });
    assert_eq!(read(&r.store, range(0, 64)).unwrap(), expected(0, 64));
    releaser.join().unwrap();
    assert_eq!(gets(&r), 2);
    let s = r.hedge.stats();
    assert_eq!((s.sent, s.won), (1, 0));
}

#[test]
fn ac5_a_failed_first_is_covered_by_the_second_and_both_failing_is_an_error() {
    let r = rig(true, 20, 1 << 20);
    let holds = r.emulator.hold_next(S3Op::GetRange, 1);
    let first = Arc::clone(&holds[0]);
    // The first fails once the second was sent; the second lands.
    let late = r.emulator.hold_next(S3Op::GetRange, 1);
    let second = Arc::clone(&late[0]);
    let releaser = std::thread::spawn(move || {
        assert!(second.wait_arrived(WAIT));
        first.release(Release::Fail);
        std::thread::sleep(Duration::from_millis(50));
        second.release(Release::Land);
    });
    assert_eq!(read(&r.store, range(5, 50)).unwrap(), expected(5, 50));
    releaser.join().unwrap();

    // Both fail.
    let holds = r.emulator.hold_next(S3Op::GetRange, 2);
    let (a, b) = (Arc::clone(&holds[0]), Arc::clone(&holds[1]));
    let releaser = std::thread::spawn(move || {
        assert!(b.wait_arrived(WAIT));
        a.release(Release::Fail);
        b.release(Release::Fail);
    });
    assert_eq!(
        read(&r.store, range(5, 50)).unwrap_err(),
        BlobError::Unavailable
    );
    releaser.join().unwrap();

    // No second was sent: the first's error comes back at once.
    let r = rig(true, 5_000, 1 << 20);
    r.emulator.fail_next(S3Op::GetRange, 1);
    let started = Instant::now();
    assert_eq!(
        read(&r.store, range(5, 50)).unwrap_err(),
        BlobError::Unavailable
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(gets(&r), 1);
}

#[test]
fn ac6_a_missing_key_or_range_returns_at_once_after_one_request() {
    let r = rig(true, 5_000, 1 << 20);
    let started = Instant::now();
    let mut buf = [0u8; 64];
    let missing = r
        .store
        .get("nope", range(0, 10), &mut buf, &mut |_: &[u8]| Ok(()))
        .unwrap_err();
    assert_eq!(missing, BlobError::NotFound);
    assert_eq!(
        read(&r.store, range(9_000, 10)).unwrap_err(),
        BlobError::InvalidRange
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(gets(&r), 2);
    assert_eq!(r.hedge.stats().sent, 0);
}

#[test]
fn ac7_unhedgeable_gets_send_one_request_and_start_no_thread() {
    // Whole object, and a range over the bound.
    let r = rig(true, 20, 1 << 20);
    assert_eq!(read(&r.store, ByteRange::Full).unwrap(), body());
    assert_eq!(gets(&r), 1);
    let big = MAX_HEDGE_BYTES + 1;
    let mut buf = [0u8; 64];
    let _ = r
        .store
        .get(KEY, range(0, big), &mut buf, &mut |_: &[u8]| Ok(()));
    assert_eq!(gets(&r), 2);
    assert_eq!(r.hedge.stats().legs, 0);
    assert_eq!(r.hedge.stats().hedged, 0);

    // A pool with no room for the range.
    let r = rig(true, 20, 100);
    assert_eq!(read(&r.store, range(0, 1000)).unwrap(), expected(0, 1000));
    assert_eq!(gets(&r), 1);
    assert_eq!((r.hedge.stats().hedged, r.hedge.stats().legs), (0, 0));

    // The in-flight bound: one hedged GET is held, the next goes plain.
    let r = rig(true, 5_000, 1 << 20);
    let store = Arc::new(r.store.with_max_in_flight(1));
    let holds = r.emulator.hold_next(S3Op::GetRange, 1);
    let held = {
        let store = Arc::clone(&store);
        std::thread::spawn(move || read(store.as_ref(), range(0, 100)))
    };
    assert!(holds[0].wait_arrived(WAIT));
    assert_eq!(
        read(store.as_ref(), range(100, 100)).unwrap(),
        expected(100, 100)
    );
    holds[0].release(Release::Land);
    assert_eq!(held.join().unwrap().unwrap(), expected(0, 100));
    assert_eq!(r.hedge.stats().hedged, 1);
}

#[test]
fn ac8_the_legs_requests_are_the_callers() {
    struct Nobody;
    impl oss_blob::usage::Classifier for Nobody {
        fn index_of<'a>(&self, _key: &'a str) -> Option<&'a str> {
            None
        }
    }
    let r = rig(true, 20, 1 << 20);
    // Tapping the emulator's meter is what charges a request to the scope
    // of the thread that sent it.
    let _tap = oss_blob::UsageStore::new(
        oss_blob::Shared::new(Arc::clone(&r.emulator) as Arc<dyn BlobStore>),
        Arc::new(oss_blob::usage::Ledger::new(4)),
        Arc::new(Nobody),
    );
    let holds = r.emulator.hold_next(S3Op::GetRange, 1);
    let mine = cost::RequestCost::new();
    {
        let _scope = cost::enter(Some(Arc::clone(&mine)));
        read(&r.store, range(0, 100)).unwrap();
    }
    assert!(holds[0].wait_arrived(WAIT));
    holds[0].release(Release::Land);
    // The held leg finishes on its own; wait for its request to count.
    let deadline = Instant::now() + WAIT;
    while mine.requests(S3Op::GetRange) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(mine.requests(S3Op::GetRange), 2);
}

#[test]
fn ac9_the_staging_reservation_comes_back() {
    let r = rig(true, 20, 1 << 20);
    let holds = r.emulator.hold_next(S3Op::GetRange, 1);
    read(&r.store, range(0, 1000)).unwrap();
    // The loser is still held, so its staging is still reserved.
    assert!(r.budget.in_use(Pool::Transport) > 0);
    holds[0].release(Release::Land);
    let deadline = Instant::now() + WAIT;
    while r.budget.in_use(Pool::Transport) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(r.budget.in_use(Pool::Transport), 0);
    // And after a failure.
    r.emulator.fail_next(S3Op::GetRange, 1);
    let _ = read(&r.store, range(0, 1000));
    assert_eq!(r.budget.in_use(Pool::Transport), 0);
}

#[test]
fn ac10_apply_reads_the_settings_and_keeps_the_old_value_out_of_bounds() {
    let hedge = GetHedge::new();
    assert!(!hedge.enabled(), "off until told");
    hedge.apply(&settings(true, 30)).unwrap();
    assert!(hedge.enabled());
    assert_eq!(hedge.delay(0), Duration::from_millis(30));
    hedge.apply(&settings(false, 30)).unwrap();
    assert!(!hedge.enabled());
    let mut bad = settings(true, 99_999_999);
    assert!(hedge.apply(&bad).is_err());
    assert!(!hedge.enabled(), "a refused snapshot changes nothing");
    bad = settings(true, 40);
    hedge.apply(&bad).unwrap();
    assert_eq!(hedge.delay(0), Duration::from_millis(40));
    // An empty snapshot is the defaults: off.
    hedge.apply(&BTreeMap::new()).unwrap();
    assert!(!hedge.enabled());
}
