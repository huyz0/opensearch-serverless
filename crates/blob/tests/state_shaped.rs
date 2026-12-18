//! docs/specs/metadata-on-state/SPEC.md AC-1 and AC-2: the seam's
//! object-store shaped writes, [`StateStore::put`] and
//! [`StateStore::remove`], on a register backend and on the bucket.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::register::{ABSENT_GENERATION, RegisterRead};
use oss_blob::state::{MeteredState, StateCounts, StateOp};
use oss_blob::store::ListPage;
use oss_blob::{
    BlobError, BlobResult, BlobState, BlobStore, Emulator, MemState, Meter, S3Op, StateStore,
    SwapOutcome,
};

fn value_of(state: &dyn StateStore, key: &str) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 64 << 10];
    state
        .read(key, &mut buf)
        .unwrap()
        .map(|r| buf[..r.len].to_vec())
}

#[test]
fn put_creates_then_replaces_and_remove_takes_any_generation() {
    let state = MemState::new(1 << 20);
    state.put("m/a", b"").unwrap();
    assert_eq!(value_of(&state, "m/a"), Some(Vec::new()));
    state.put("m/a", b"second").unwrap();
    assert_eq!(value_of(&state, "m/a").as_deref(), Some(&b"second"[..]));
    state.remove("m/a").unwrap();
    assert_eq!(value_of(&state, "m/a"), None);
    // Removing none succeeds, as an object-store DELETE.
    state.remove("m/a").unwrap();
}

#[test]
fn a_value_over_the_small_read_buffer_is_still_replaced_and_removed() {
    let state = MemState::new(1 << 20);
    let big = vec![7u8; 10_000];
    state.put("m/big", &big).unwrap();
    state.put("m/big", &big[..5_000]).unwrap();
    assert_eq!(value_of(&state, "m/big").map(|v| v.len()), Some(5_000));
    state.remove("m/big").unwrap();
    assert_eq!(value_of(&state, "m/big"), None);
}

fn counted<T>(meter: &Meter, work: impl FnOnce() -> T) -> (T, Vec<(S3Op, u64)>) {
    let before = S3Op::ALL.map(|op| meter.count(op));
    let out = work();
    let added = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, b)| (*op, meter.count(*op).saturating_sub(b)))
        .filter(|(_, n)| *n > 0)
        .collect();
    (out, added)
}

#[test]
fn on_the_bucket_each_is_the_one_request_the_direct_call_makes() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let state = BlobState::new(Arc::clone(&store));
    let meter = store.meter();
    let ((), sent) = counted(meter, || state.put("m/a", b"").unwrap());
    assert_eq!(sent, [(S3Op::Put, 1)]);
    let ((), sent) = counted(meter, || state.put("m/a", b"again").unwrap());
    assert_eq!(sent, [(S3Op::Put, 1)]);
    let ((), sent) = counted(meter, || state.remove("m/a").unwrap());
    assert_eq!(sent, [(S3Op::Delete, 1)]);
    let ((), sent) = counted(meter, || state.remove("m/a").unwrap());
    assert_eq!(sent, [(S3Op::Delete, 1)]);
}

#[test]
fn metered_counts_put_as_a_swap_and_remove_as_a_delete_and_passes_them_on() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let counts = Arc::new(StateCounts::new("blob"));
    let state = MeteredState::new(
        Arc::new(BlobState::new(Arc::clone(&store))),
        Arc::clone(&counts),
    );
    let ((), sent) = counted(store.meter(), || {
        state.put("m/a", b"").unwrap();
        state.remove("m/a").unwrap();
    });
    // The bucket's own PUT and DELETE, not a register create and read.
    assert_eq!(sent, [(S3Op::Put, 1), (S3Op::Delete, 1)]);
    assert_eq!(counts.count(StateOp::Swap), 1);
    assert_eq!(counts.count(StateOp::Delete), 1);
    assert_eq!(counts.total(), 2);
}

/// A backend whose register moves under every write.
struct Moving(AtomicU64);

impl StateStore for Moving {
    fn read(&self, _: &str, _: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let generation = self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Some(RegisterRead { generation, len: 0 }))
    }
    fn swap(&self, _: &str, _: u64, _: &[u8]) -> BlobResult<SwapOutcome> {
        Ok(SwapOutcome::Conflict(None))
    }
    fn create(&self, _: &str, _: &[u8]) -> BlobResult<SwapOutcome> {
        Ok(SwapOutcome::Conflict(None))
    }
    fn delete(&self, _: &str, _: u64) -> BlobResult<bool> {
        Ok(false)
    }
    fn list(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        Ok(ListPage {
            keys: 0,
            truncated: false,
        })
    }
}

#[test]
fn a_register_that_keeps_moving_ends_in_an_error_not_a_loop() {
    let state = Moving(AtomicU64::new(ABSENT_GENERATION + 1));
    assert!(matches!(state.put("k", b"v"), Err(BlobError::Protocol(_))));
    assert!(matches!(state.remove("k"), Err(BlobError::Protocol(_))));
    // Eight attempts each: one read an attempt.
    assert_eq!(state.0.load(Ordering::Relaxed), ABSENT_GENERATION + 17);
}

#[test]
fn a_failed_read_is_the_callers_error() {
    struct Failing;
    impl StateStore for Failing {
        fn read(&self, _: &str, _: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
            Err(BlobError::Unavailable)
        }
        fn swap(&self, _: &str, _: u64, _: &[u8]) -> BlobResult<SwapOutcome> {
            unreachable!()
        }
        fn create(&self, _: &str, _: &[u8]) -> BlobResult<SwapOutcome> {
            unreachable!()
        }
        fn delete(&self, _: &str, _: u64) -> BlobResult<bool> {
            unreachable!()
        }
        fn list(
            &self,
            _: &str,
            _: Option<&str>,
            _: usize,
            _: &mut dyn FnMut(&str, u64),
        ) -> BlobResult<ListPage> {
            unreachable!()
        }
    }
    assert!(matches!(
        Failing.put("k", b"v"),
        Err(BlobError::Unavailable)
    ));
    assert!(matches!(Failing.remove("k"), Err(BlobError::Unavailable)));
}

#[test]
fn metered_over_a_register_backend_counts_each_step_of_the_default() {
    let counts = Arc::new(StateCounts::new("memory"));
    let state = MeteredState::new(Arc::new(MemState::new(1 << 20)), Arc::clone(&counts));
    state.put("m/a", b"").unwrap();
    assert_eq!(
        (counts.count(StateOp::Read), counts.count(StateOp::Create)),
        (1, 1)
    );
    state.put("m/a", b"x").unwrap();
    assert_eq!(
        (counts.count(StateOp::Read), counts.count(StateOp::Swap)),
        (2, 1)
    );
    state.remove("m/a").unwrap();
    assert_eq!(
        (counts.count(StateOp::Read), counts.count(StateOp::Delete)),
        (3, 1)
    );
    assert_eq!(counts.total(), 6);
}

/// A backend that answers the first write with the generation it holds,
/// recording every call.
struct Named {
    calls: std::sync::Mutex<Vec<String>>,
}

impl Named {
    fn log(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

impl StateStore for Named {
    fn read(&self, key: &str, _: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.log(format!("read {key}"));
        Ok(None)
    }
    fn swap(&self, key: &str, expected: u64, _: &[u8]) -> BlobResult<SwapOutcome> {
        self.log(format!("swap {key} {expected}"));
        Ok(SwapOutcome::Applied(expected.saturating_add(1)))
    }
    fn create(&self, key: &str, _: &[u8]) -> BlobResult<SwapOutcome> {
        self.log(format!("create {key}"));
        Ok(SwapOutcome::Conflict(Some(41)))
    }
    fn delete(&self, _: &str, _: u64) -> BlobResult<bool> {
        unreachable!()
    }
    fn list(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        unreachable!()
    }
}

#[test]
fn a_conflict_that_names_the_generation_is_swapped_from_without_a_read() {
    let state = Named {
        calls: std::sync::Mutex::new(Vec::new()),
    };
    state.put("k", b"v").unwrap();
    assert_eq!(
        *state.calls.lock().unwrap(),
        ["read k", "create k", "swap k 41"]
    );
}
