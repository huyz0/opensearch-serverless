//! The state store conformance kit seen failing
//! (docs/specs/state-store/SPEC.md, AC-2): a small store that is correct
//! with no fault, and one planted fault for each check.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Mutex;
use std::time::Duration;

use oss_blob::register::{ABSENT_GENERATION, RegisterRead, initial_generation};
use oss_blob::state::conformance::{Violation, check, check_shared};
use oss_blob::store::ListPage;
use oss_blob::{BlobError, BlobResult, MemState, StateStore, SwapOutcome};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    SwapIgnoresGeneration,
    CreateOverwrites,
    ListIgnoresCursor,
    ListNeverTruncates,
    DeleteIgnoresGeneration,
    DeleteAbsentIsTrue,
    ConstantFirstGeneration,
    GenerationDecreases,
    SwapFromAbsentRefused,
    NonAtomicSwap,
    ConflictStillWrites,
}

struct Toy {
    map: Mutex<BTreeMap<String, (u64, Vec<u8>)>>,
    fault: Fault,
}

impl Toy {
    fn new(fault: Fault) -> Self {
        Self {
            map: Mutex::new(BTreeMap::new()),
            fault,
        }
    }

    fn first(&self) -> BlobResult<u64> {
        match self.fault {
            Fault::ConstantFirstGeneration => Ok(1 << 32),
            _ => initial_generation(),
        }
    }

    fn held(&self, key: &str) -> u64 {
        self.map
            .lock()
            .unwrap()
            .get(key)
            .map_or(ABSENT_GENERATION, |e| e.0)
    }
}

impl StateStore for Toy {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        let map = self.map.lock().unwrap();
        Ok(map.get(key).map(|(g, v)| {
            buf[..v.len()].copy_from_slice(v);
            RegisterRead {
                generation: *g,
                len: v.len(),
            }
        }))
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        if self.fault == Fault::NonAtomicSwap {
            if self.held(key) != expected {
                return Ok(SwapOutcome::Conflict(None));
            }
            std::thread::sleep(Duration::from_millis(50));
            let next = match expected {
                ABSENT_GENERATION => self.first()?,
                g => g.saturating_add(1),
            };
            self.map
                .lock()
                .unwrap()
                .insert(key.into(), (next, value.into()));
            return Ok(SwapOutcome::Applied(next));
        }
        let mut map = self.map.lock().unwrap();
        let held = map.get(key).map_or(ABSENT_GENERATION, |e| e.0);
        let expected = match self.fault {
            Fault::SwapIgnoresGeneration => held,
            _ => expected,
        };
        if held != expected {
            if self.fault == Fault::ConflictStillWrites && held != ABSENT_GENERATION {
                map.insert(key.into(), (held, value.into()));
            }
            return Ok(SwapOutcome::Conflict(Some(held)));
        }
        let next = match (held, self.fault) {
            (ABSENT_GENERATION, Fault::SwapFromAbsentRefused) => {
                return Ok(SwapOutcome::Conflict(Some(held)));
            }
            (ABSENT_GENERATION, _) => self.first()?,
            (g, Fault::GenerationDecreases) => g.saturating_sub(1),
            (g, _) => g.saturating_add(1),
        };
        map.insert(key.into(), (next, value.into()));
        Ok(SwapOutcome::Applied(next))
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        let mut map = self.map.lock().unwrap();
        if let Some((held, _)) = map.get(key)
            && self.fault != Fault::CreateOverwrites
        {
            return Ok(SwapOutcome::Conflict(Some(*held)));
        }
        let g = self.first()?;
        map.insert(key.into(), (g, value.into()));
        Ok(SwapOutcome::Applied(g))
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        let mut map = self.map.lock().unwrap();
        let held = map.get(key).map(|e| e.0);
        let ok = match (held, self.fault) {
            (None, Fault::DeleteAbsentIsTrue) => true,
            (Some(_), Fault::DeleteIgnoresGeneration) => true,
            (Some(g), _) => g == expected,
            (None, _) => false,
        };
        if ok {
            map.remove(key);
        }
        Ok(ok)
    }

    // LIST: in memory.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        if max_keys == 0 {
            return Err(BlobError::InvalidArgument("empty page"));
        }
        let after = match self.fault {
            Fault::ListIgnoresCursor => None,
            _ => start_after,
        };
        let map = self.map.lock().unwrap();
        let from = after.map_or(Bound::Included(prefix), Bound::Excluded);
        let mut keys = map
            .range::<str, _>((from, Bound::Unbounded))
            .map(|(k, _)| k.as_str())
            .take_while(|k| k.starts_with(prefix));
        let n = keys.by_ref().take(max_keys).inspect(|k| visit(k)).count();
        let more = keys.next().is_some() && self.fault != Fault::ListNeverTruncates;
        Ok(ListPage {
            keys: n,
            truncated: more,
        })
    }
}

fn violation(fault: Fault) -> Violation {
    check(&Toy::new(fault), "t/").expect_err("a planted fault passes the kit")
}

#[test]
fn the_toy_store_without_a_fault_passes_both_kits() {
    let toy = Toy::new(Fault::None);
    check(&toy, "t/").unwrap();
    check_shared(&toy, &toy, "t/").unwrap();
}

#[test]
fn mem_state_passes_and_cleans_up() {
    let state = MemState::new(1 << 20);
    check(&state, "t/").unwrap();
    check_shared(&state, &state, "s/").unwrap();
    assert_eq!(state.bytes(), 0, "the kits delete what they wrote");
}

#[test]
fn each_planted_fault_is_caught_by_its_check() {
    let cases = [
        (Fault::SwapIgnoresGeneration, "swap_stale_conflicts"),
        (Fault::CreateOverwrites, "create_present_conflicts"),
        (Fault::ListIgnoresCursor, "list_after_cursor"),
        (Fault::ListNeverTruncates, "list_page_bound"),
        (Fault::DeleteIgnoresGeneration, "delete_wrong_generation"),
        (Fault::DeleteAbsentIsTrue, "delete_absent_is_false"),
        (
            Fault::ConstantFirstGeneration,
            "recreate_refuses_old_generation",
        ),
        (Fault::GenerationDecreases, "swap_generation_increases"),
        (Fault::SwapFromAbsentRefused, "swap_from_absent_creates"),
        (Fault::NonAtomicSwap, "race_one_applies"),
        (Fault::ConflictStillWrites, "swap_stale_conflicts"),
    ];
    for (fault, want) in cases {
        assert_eq!(violation(fault).check, want, "{fault:?}");
    }
}

// Two clients that do not share their view: a write through one is not
// seen by the other, as a stale follower read or a stale cache would.
struct Split<'a>(&'a Toy, &'a Toy);

#[test]
fn a_client_that_misses_another_clients_write_is_caught() {
    let (a, b) = (Toy::new(Fault::None), Toy::new(Fault::None));
    let split = Split(&a, &b);
    let v = check_shared(split.0, split.1, "t/").unwrap_err();
    assert_eq!(v.check, "shared_read_after_write");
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
