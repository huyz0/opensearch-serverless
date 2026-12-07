//! The state store conformance kit seen failing
//! (docs/specs/state-store/SPEC.md, AC-2).
//! One planted faulty backend for each kind of check, and a passing run
//! over `MemState`.

use oss_blob::register::{ABSENT_GENERATION, RegisterRead};
use oss_blob::state::conformance::{Violation, check};
use oss_blob::store::ListPage;
use oss_blob::{BlobResult, MemState, StateStore, SwapOutcome};

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    SwapIgnoresGeneration,
    CreateOverwrites,
    ListIgnoresCursor,
}

struct Faulty {
    inner: MemState,
    fault: Fault,
}

impl Faulty {
    fn held(&self, key: &str) -> u64 {
        let mut buf = [0u8; 64];
        self.inner
            .read(key, &mut buf)
            .unwrap()
            .map_or(ABSENT_GENERATION, |r| r.generation)
    }
}

impl StateStore for Faulty {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let expected = match self.fault {
            Fault::SwapIgnoresGeneration => self.held(key),
            _ => expected,
        };
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        match self.fault {
            Fault::CreateOverwrites => self.inner.swap(key, self.held(key), value),
            _ => self.inner.create(key, value),
        }
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete(key, expected)
    }

    // LIST: in memory.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        let after = match self.fault {
            Fault::ListIgnoresCursor => None,
            _ => start_after,
        };
        // LIST: in memory, forwarded.
        self.inner.list(prefix, after, max_keys, visit)
    }
}

fn violation(fault: Fault) -> Violation {
    let store = Faulty {
        inner: MemState::new(1 << 20),
        fault,
    };
    check(&store, "t/").expect_err("a planted fault passes the kit")
}

#[test]
fn mem_state_passes_and_cleans_up() {
    let state = MemState::new(1 << 20);
    check(&state, "t/").unwrap();
    assert_eq!(state.bytes(), 0, "the kit deletes what it wrote");
}

#[test]
fn a_swap_that_ignores_the_generation_is_caught() {
    assert_eq!(
        violation(Fault::SwapIgnoresGeneration).check,
        "swap_stale_conflicts"
    );
}

#[test]
fn a_create_that_overwrites_is_caught() {
    assert_eq!(
        violation(Fault::CreateOverwrites).check,
        "create_present_conflicts"
    );
}

#[test]
fn a_listing_that_ignores_the_cursor_is_caught() {
    assert_eq!(
        violation(Fault::ListIgnoresCursor).check,
        "list_after_cursor"
    );
}

#[test]
fn a_used_prefix_is_refused() {
    let state = MemState::new(1 << 20);
    state.create("t/reg", b"").unwrap();
    assert_eq!(check(&state, "t/").unwrap_err().check, "read_absent");
}

#[test]
fn a_violation_prints_its_check_and_detail() {
    let v = Violation {
        check: "race_one_applies",
        detail: "[1, 2]".into(),
    };
    assert_eq!(v.to_string(), "race_one_applies: [1, 2]");
}
